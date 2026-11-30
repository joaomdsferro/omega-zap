//! Signal, through the `omega-zap-signal` bridge process (see `signal-sidecar`).
//! The bridge owns the protocol and its keys; this side keeps the chat list.

pub mod commands;
mod release_notes;
mod stickers;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager as _};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

use base64::Engine as _;
use crate::account::{AccountState, AccountStatus, Me, OutgoingFile, OutgoingLink, lock, render_qr, secure_dir};
use crate::store::{
    ChatStore, ChatSummary, History, ContactDto, Content, Deletion, Delivery, Incoming, LinkPreview, ListDto, MediaRef, MessageDto, MsgKind,
    OWN_AVATAR, ReplyRef, StarredDto, StoredMessage, ViewOnce, avatar_file, now_ms,
};

const BRIDGE: &str = "omega-zap-signal";
const SESSION_FILE: &str = "signal.db";
const LINKED_MARKER: &str = "linked";
/// The most chats Signal lets you pin.
const MAX_PINNED: usize = 4;
const CACHE_FILE: &str = "chats.json";
const SAVE_INTERVAL: Duration = Duration::from_secs(3);
pub const MEDIA_DIR: &str = "media";
pub const AVATAR_DIR: &str = "avatars";
const SEND_TIMEOUT: Duration = Duration::from_secs(60);
/// How long after sending a message Signal lets it be edited.
const EDIT_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// How often disappearing messages are looked for when none is due sooner.
const EXPIRY_SWEEP_MS: i64 = 60 * 60 * 1000;
const MEDIA_TIMEOUT: Duration = Duration::from_secs(150);
/// Uploading a file of up to 100 MB, then sending the message.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const AVATAR_TIMEOUT: Duration = Duration::from_secs(45);
/// Pause between profile picture lookups, to stay clear of the rate limit.
const AVATAR_PACE: Duration = Duration::from_millis(150);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Quote {
    author: Option<String>,
    ts: Option<i64>,
    text: String,
}

/// A text's formatting as Signal sends it, worked out by the UI.
#[derive(Deserialize)]
pub struct Styled {
    /// The text with its markers taken out.
    pub body: String,
    /// `{ start, length, style }` or `{ start, length, mention }` over `body`,
    /// passed on to the bridge.
    pub ranges: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct ReadRef {
    sender: String,
    ts: i64,
}

/// One JSON line from the bridge.
#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", rename_all_fields = "camelCase")]
enum BridgeEvent {
    State { state: String, error: Option<String> },
    Qr { url: String, ttl_secs: u64 },
    Me { id: String, phone: String, name: Option<String> },
    Contact { id: String, name: String, saved: bool },
    Group {
        id: String,
        name: String,
        /// ACIs; older bridges leave them out.
        #[serde(default)]
        members: Vec<String>,
        /// The rest, except from the imported history.
        #[serde(default)]
        details: Option<GroupDetails>,
    },
    /// What someone changed in a group, each a line in the chat.
    GroupChange {
        chat: String,
        editor: Option<String>,
        ts: i64,
        changes: Vec<crate::store::GroupNote>,
        #[serde(default)]
        history: bool,
    },
    Message {
        chat: String,
        is_group: bool,
        sender: String,
        from_me: bool,
        ts: i64,
        kind: MsgKind,
        text: Option<String>,
        media_label: Option<String>,
        quote: Option<Quote>,
        #[serde(default)]
        attachments: Vec<MediaRef>,
        /// Imported from the phone's history instead of received live.
        #[serde(default)]
        history: bool,
        /// How far one of our own messages got, when the history says.
        #[serde(default)]
        delivery: Option<Delivery>,
        /// Seconds it lasts once seen, in a chat with disappearing messages.
        #[serde(default)]
        expires_in: Option<u32>,
        /// When its countdown started, when the history says.
        #[serde(default)]
        expire_start: Option<i64>,
        /// Its photo or video opens once.
        #[serde(default)]
        view_once: bool,
    },
    /// A chat's disappearing-message timer; `note` when someone changed it.
    Timer {
        chat: String,
        is_group: bool,
        sender: String,
        from_me: bool,
        ts: i64,
        secs: u32,
        note: bool,
        #[serde(default)]
        history: bool,
    },
    History { state: String, percent: Option<u32>, error: Option<String> },
    Receipt {
        ids: Vec<String>,
        delivery: Delivery,
        /// Who sent it; missing from bridges built before it was named.
        #[serde(default)]
        sender: Option<String>,
    },
    /// Messages that were read on another of our devices.
    Read { messages: Vec<ReadRef> },
    Delete {
        chat: String,
        sender: String,
        target_ts: i64,
        #[serde(default)]
        history: bool,
    },
    /// A message changed by its sender: `target_ts` names it as first sent,
    /// `ts` is when it was edited.
    Edit {
        chat: String,
        sender: String,
        target_ts: i64,
        ts: i64,
        text: Option<String>,
        #[serde(default)]
        history: bool,
    },
    Reaction {
        chat: String,
        sender: String,
        target_author: String,
        target_ts: i64,
        emoji: String,
        remove: bool,
        #[serde(default)]
        history: bool,
    },
    Typing { chat: String, is_group: bool, sender: String, active: bool },
    /// The phone's blocked list: people by ACI, groups by chat id.
    Blocked { ids: Vec<String>, groups: Vec<String> },
    /// A view-once message, named by who sent it and when, was opened on
    /// another of our devices.
    ViewOnceOpened { sender: String, ts: i64 },
    /// A message request answered on another device.
    Responded { chat: String, action: String },
    ProfileKey { id: String },
    Alias { pni: String, aci: String },
    Avatar { id: u64, picture: Option<String>, error: Option<String> },
    /// A file was uploaded and sent: where it now lives on Signal's CDN.
    Uploaded { id: u64, media: Option<serde_json::Value>, error: Option<String> },
    /// A pack of stickers is on Signal: its id and key, hex.
    Pack { id: u64, pack_id: Option<String>, pack_key: Option<String>, error: Option<String> },
    Done { id: u64, error: Option<String> },
}

struct Bridge {
    child: Child,
    stdin: ChildStdin,
    /// Reads the bridge's events until its output ends.
    reader: tauri::async_runtime::JoinHandle<()>,
}

pub struct SignalManager {
    app: AppHandle,
    dir: PathBuf,
    status: Mutex<AccountStatus>,
    store: Mutex<ChatStore>,
    /// Every message, and the store, on disk.
    history: History,
    bridge: tokio::sync::Mutex<Option<Bridge>>,
    /// Bumped whenever a bridge is started or torn down, so output from one we
    /// already abandoned is ignored.
    generation: AtomicU64,
    chats_dirty: AtomicBool,
    save_dirty: AtomicBool,
    /// Wakes the refresh / save loop, which otherwise sleeps.
    wake: tokio::sync::Notify,
    /// Wakes the disappearing-message loop when a countdown may have started.
    expiry: tokio::sync::Notify,
    avatars_running: AtomicBool,
    next_request: AtomicU64,
    /// Commands the bridge has yet to answer. Only some answers carry a value.
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Option<String>, String>>>>,
    /// Receipts for messages of ours not stored yet: a group send goes to
    /// each member in turn, and the first can answer before it is done.
    /// Each is kept with who sent it, so a group's are still counted per person.
    early_receipts: Mutex<HashMap<String, Vec<(Delivery, Option<String>)>>>,
    /// Read receipts for chats read while Signal was offline, as (messages,
    /// quiet). Sent once it connects, or the phone and the senders never learn.
    unsent_reads: Mutex<Vec<(Vec<serde_json::Value>, bool)>>,
    /// When Signal's release notes were last read, and whether they are being read.
    notes_checked_ms: AtomicI64,
    notes_running: AtomicBool,
    /// WhatsApp's stickers made into Signal packs.
    sticker_packs: Mutex<stickers::Packs>,
    /// The collections being made into Signal packs right now.
    stickers_uploading: Mutex<HashSet<String>>,
}

/// A file extension for an attachment, so it is served and opened as what it is.
pub(crate) fn extension(mime: &str, file_name: Option<&str>) -> String {
    // Without parameters: WhatsApp's voice messages are `audio/ogg; codecs=opus`.
    let mime = mime.split(';').next().unwrap_or_default().trim();
    let known = match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/aac" => "aac",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/opus" => "opus",
        _ => "",
    };
    if !known.is_empty() {
        return known.into();
    }
    file_name
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| (1..=8).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| if mime.starts_with("image/") { "jpg".into() } else { "bin".into() })
}

/// A sent file name that is safe to write: no folders, no hidden files.
pub(crate) fn safe_file_name(name: &str) -> Option<String> {
    let name: String = name
        .rsplit(['/', '\\'])
        .next()?
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    let name = name.trim().trim_start_matches('.').to_string();
    (!name.is_empty()).then_some(name)
}

/// Where a downloaded attachment is kept in the media directory.
fn media_file_name(media: &MediaRef) -> String {
    let safe: String = media
        .cdn_key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    match (media.kind(), media.file_name.as_deref().and_then(safe_file_name)) {
        ("file", Some(file_name)) => format!("{safe}/{file_name}"),
        _ => format!("{safe}.{}", extension(&media.mime, media.file_name.as_deref())),
    }
}

/// Refuses the "Signal" chat, which only Signal writes to.
/// A line saying someone set a chat's disappearing-message timer; `sender`
/// is `None` for us.
/// What a group is besides its name and members, as the bridge reports it.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct GroupDetails {
    admins: Vec<String>,
    description: Option<String>,
    invited: Vec<String>,
    requesting: Vec<String>,
    locked: bool,
    add_locked: bool,
    timer: u32,
}

fn timer_note(chat: &str, is_group: bool, sender: Option<String>, id: String, ts: i64, secs: u32) -> Incoming {
    let from_me = sender.is_none();
    Incoming {
        chat: chat.to_string(),
        is_group,
        sender,
        push_name: None,
        lid_pn_pairs: Vec::new(),
        message: StoredMessage {
            from_me,
            id,
            ts_ms: ts,
            author_jid: None,
            content: Content::timer(secs),
            status: None,
            reactions: Vec::new(),
            wire: None,
            read_by: Vec::new(),
            receipts: Vec::new(),
            starred: false,
            deleted: None,
            edited_ms: None,
            expires_in: None,
            expires_at_ms: None,
        },
    }
}

fn writable(chat_id: &str) -> Result<(), String> {
    if chat_id == release_notes::CHAT_ID {
        return Err("Only Signal can send messages here.".into());
    }
    Ok(())
}

fn bridge_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = exe.with_file_name(format!("{BRIDGE}{}", std::env::consts::EXE_SUFFIX));
    if path.exists() {
        Ok(path)
    } else {
        Err(format!("The Signal bridge is missing ({}).", path.display()))
    }
}

impl SignalManager {
    pub fn new(app: AppHandle, dir: PathBuf) -> std::io::Result<Arc<Self>> {
        secure_dir(&dir)?;
        let linked = dir.join(LINKED_MARKER).exists();
        let history = History::new(&dir, "signal history", CACHE_FILE);
        let store = linked.then(|| history.load()).flatten().unwrap_or_default();
        Ok(Arc::new(Self {
            app,
            status: Mutex::new(AccountStatus::idle(linked)),
            store: Mutex::new(store),
            history,
            bridge: tokio::sync::Mutex::new(None),
            generation: AtomicU64::new(0),
            chats_dirty: AtomicBool::new(false),
            save_dirty: AtomicBool::new(false),
            wake: tokio::sync::Notify::new(),
            expiry: tokio::sync::Notify::new(),
            avatars_running: AtomicBool::new(false),
            next_request: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            early_receipts: Mutex::new(HashMap::new()),
            unsent_reads: Mutex::new(Vec::new()),
            notes_checked_ms: AtomicI64::new(0),
            notes_running: AtomicBool::new(false),
            sticker_packs: Mutex::new(if linked { stickers::Packs::load(&dir) } else { stickers::Packs::default() }),
            stickers_uploading: Mutex::new(HashSet::new()),
            dir,
        }))
    }

    /// Starts the UI refresh / save loop and reconnects an existing session.
    pub fn start(self: &Arc<Self>) {
        let mgr = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut last_save = Instant::now();
            // Idle until something changes, so a quiet background costs no
            // wake-ups; then tick until the change is shown and saved.
            loop {
                mgr.wake.notified().await;
                loop {
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    if mgr.chats_dirty.swap(false, Ordering::AcqRel) {
                        let _ = mgr.app.emit("signal://chats", ());
                        crate::tray::refresh(&mgr.app);
                    }
                    if !mgr.save_dirty.load(Ordering::Acquire) {
                        break;
                    }
                    if last_save.elapsed() >= SAVE_INTERVAL && mgr.save_dirty.swap(false, Ordering::AcqRel) {
                        mgr.save_now();
                        last_save = Instant::now();
                    }
                }
            }
        });

        // Disappearing messages go when their time runs out, sleeping till
        // the next one is due; at least hourly, for those only on disk.
        let mgr = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let touched = lock(&mgr.store).sweep_expired(crate::store::now_ms());
                for (chat, sent) in touched {
                    let _ = mgr.app.emit("signal://cleared", &chat);
                    // Signal's own copy goes too, as Signal's apps delete theirs.
                    let command = serde_json::json!({ "cmd": "forget", "chat": chat, "timestamps": sent });
                    if let Err(e) = mgr.request(command, SEND_TIMEOUT).await {
                        log::info!("signal: disappeared messages left in the session store: {e}");
                    }
                }
                mgr.mark_dirty();
                loop {
                    let next = lock(&mgr.store).next_expiry();
                    let wait = next.map_or(EXPIRY_SWEEP_MS, |at| (at - crate::store::now_ms()).clamp(0, EXPIRY_SWEEP_MS));
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(wait as u64)) => break,
                        _ = mgr.expiry.notified() => {}
                    }
                }
            }
        });

        // Signal publishes release notes now and then; an app left open for
        // days still picks them up.
        let mgr = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60 * 60)).await;
                mgr.check_release_notes();
            }
        });

        if self.is_linked() {
            let mgr = self.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = mgr.start_bridge(false).await {
                    mgr.fail(e);
                }
            });
        }
    }

    pub fn unread_total(&self) -> u32 {
        lock(&self.store).unread_total()
    }

    fn is_linked(&self) -> bool {
        self.dir.join(LINKED_MARKER).exists()
    }

    pub fn status(&self) -> AccountStatus {
        lock(&self.status).clone()
    }

    fn set_status(&self, f: impl FnOnce(&mut AccountStatus)) {
        let snapshot = {
            let mut status = lock(&self.status);
            f(&mut status);
            status.seq += 1;
            status.clone()
        };
        let _ = self.app.emit("signal://status", snapshot);
    }

    fn fail(&self, error: String) {
        log::warn!("signal: {error}");
        self.set_status(|s| {
            s.state = AccountState::Error;
            s.error = Some(error);
            s.qr_svg = None;
        });
    }

    fn mark_dirty(&self) {
        self.chats_dirty.store(true, Ordering::Release);
        self.save_dirty.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    pub fn save_now(&self) {
        if !self.is_linked() {
            return;
        }
        self.history.save(&self.store);
    }

    /// Brings a message that only the history database has back into
    /// memory, before something is done with it.
    fn recall(&self, chat_id: &str, message_id: &str) {
        let chat = {
            let store = lock(&self.store);
            if store.has_message(chat_id, message_id) {
                return;
            }
            store.chat_key(chat_id)
        };
        if let Some(message) = self.history.message(&chat, message_id) {
            lock(&self.store).restore(&chat, message);
        }
    }

    /// Messages of a chat from before `before_ms`, for scrolling back past
    /// what memory keeps.
    pub fn older_messages(&self, chat_id: &str, before_ms: i64, limit: usize) -> Vec<MessageDto> {
        let older = self.history.older(chat_id, before_ms, limit);
        lock(&self.store).dtos(chat_id, &older)
    }

    fn wipe_files(&self) {
        lock(&self.unsent_reads).clear();
        let names = [
            SESSION_FILE.to_string(),
            format!("{SESSION_FILE}-wal"),
            format!("{SESSION_FILE}-shm"),
            format!("{SESSION_FILE}-journal"),
            LINKED_MARKER.to_string(),
            release_notes::SEEN_FILE.to_string(),
        ];
        self.history.close();
        for path in names.into_iter().map(|name| self.dir.join(name)).chain(self.history.files()) {
            if path.exists()
                && let Err(e) = fs::remove_file(&path)
            {
                log::warn!("signal: could not remove {}: {e}", path.display());
            }
        }
        for name in [MEDIA_DIR, AVATAR_DIR, stickers::MADE_DIR] {
            let dir = self.dir.join(name);
            if dir.exists()
                && let Err(e) = fs::remove_dir_all(&dir)
            {
                log::warn!("signal: could not remove {}: {e}", dir.display());
            }
        }
        stickers::Packs::remove_file(&self.dir);
        *lock(&self.sticker_packs) = stickers::Packs::default();
        *lock(&self.store) = ChatStore::default();
        self.notes_checked_ms.store(0, Ordering::Release);
        self.save_dirty.store(false, Ordering::Release);
        self.chats_dirty.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    async fn start_bridge(self: &Arc<Self>, link: bool) -> Result<(), String> {
        let mut slot = self.bridge.lock().await;
        if slot.is_some() {
            return Ok(());
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let linked = self.is_linked();
        self.set_status(|s| {
            s.state = if linked { AccountState::Connecting } else { AccountState::Starting };
            s.linked = linked;
            s.error = None;
            s.qr_svg = None;
        });

        let session = self.dir.join(SESSION_FILE);
        let key = crate::sqlcipher::key("signal session");
        {
            let (session, key) = (session.clone(), key.clone());
            tauri::async_runtime::spawn_blocking(move || crate::sqlcipher::encrypt_in_place(&session, &key))
                .await
                .map_err(|e| e.to_string())??;
        }
        let mut child = Command::new(bridge_path()?)
            .arg(&session)
            // Read once by the bridge to open its encrypted store.
            .env("OMEGA_ZAP_DB_KEY", key)
            // Only read while linking.
            .env("OMEGA_ZAP_DEVICE_NAME", self.app.state::<crate::device_name::DeviceName>().full())
            .env("OMEGA_ZAP_RUNTIME_DIR", crate::vault::runtime_dir().map_err(|e| e.to_string())?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Could not start the Signal bridge: {e}"))?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("Could not talk to the Signal bridge.".into());
        };
        if link {
            // Queued until the bridge has opened its store.
            stdin
                .write_all(b"{\"cmd\":\"link\"}\n")
                .await
                .map_err(|e| format!("Could not talk to the Signal bridge: {e}"))?;
        }
        let mgr = self.clone();
        let reader = tauri::async_runtime::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if mgr.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                match serde_json::from_str::<BridgeEvent>(&line) {
                    Ok(BridgeEvent::State { state, error }) if state == "logged_out" => {
                        return mgr.handle_unlinked(generation, error).await;
                    }
                    Ok(event) => mgr.handle_event(event),
                    Err(e) => log::warn!("signal: unreadable bridge output: {e}"),
                }
            }
            mgr.bridge_exited(generation).await;
        });
        *slot = Some(Bridge { child, stdin, reader });
        Ok(())
    }

    /// Lets the bridge stop before the app quits and reads what it still had
    /// to say, so nothing it took from Signal is missing from the last save.
    pub async fn stop_for_exit(&self) {
        let Some(Bridge { mut child, stdin, reader }) = self.bridge.lock().await.take() else { return };
        // The bridge stops at the end of its input.
        drop(stdin);
        let _ = child.wait().await;
        let _ = reader.await;
    }

    async fn stop_bridge(&self) {
        let bridge = self.bridge.lock().await.take();
        if let Some(mut bridge) = bridge {
            let _ = bridge.child.kill().await;
        }
        for (_, waiter) in lock(&self.pending).drain() {
            let _ = waiter.send(Err("Signal disconnected.".into()));
        }
    }

    /// The bridge stopped on its own.
    async fn bridge_exited(&self, generation: u64) {
        if self.generation.compare_exchange(generation, generation + 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return;
        }
        self.stop_bridge().await;
        if lock(&self.status).state != AccountState::Error {
            self.fail("The Signal bridge stopped.".into());
        }
    }

    pub async fn start_linking(self: &Arc<Self>) -> Result<(), String> {
        if self.is_linked() {
            return Err("This computer is already linked.".into());
        }
        if self.bridge.lock().await.is_some() {
            return Ok(());
        }
        // Leftovers from an abandoned attempt would otherwise be reused.
        self.wipe_files();
        self.start_bridge(true).await.inspect_err(|e| self.fail(e.clone()))
    }

    pub async fn cancel_linking(self: &Arc<Self>) {
        if self.is_linked() {
            return;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.stop_bridge().await;
        self.wipe_files();
        self.set_status(|s| *s = AccountStatus { seq: s.seq, ..AccountStatus::idle(false) });
    }

    pub async fn reconnect(self: &Arc<Self>) -> Result<(), String> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.stop_bridge().await;
        if self.is_linked() {
            self.start_bridge(false).await.inspect_err(|e| self.fail(e.clone()))
        } else {
            self.start_linking().await
        }
    }

    /// Forgets the session on this computer. A linked device cannot remove
    /// itself from the account: that is done on the phone.
    pub async fn logout(self: &Arc<Self>) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.stop_bridge().await;
        self.wipe_files();
        self.set_status(|s| *s = AccountStatus { seq: s.seq, ..AccountStatus::idle(false) });
    }

    /// The phone removed this device.
    async fn handle_unlinked(&self, generation: u64, error: Option<String>) {
        if self.generation.compare_exchange(generation, generation + 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return;
        }
        self.stop_bridge().await;
        self.wipe_files();
        self.set_status(|s| {
            *s = AccountStatus {
                seq: s.seq,
                state: AccountState::LoggedOut,
                error: error.or_else(|| Some("This computer was unlinked from Signal.".into())),
                ..AccountStatus::idle(false)
            }
        });
    }

    pub fn list_chats(&self) -> Vec<ChatSummary> {
        lock(&self.store).list_chats()
    }

    pub fn messages(&self, chat_id: &str) -> Vec<MessageDto> {
        lock(&self.store).messages(chat_id)
    }

    pub fn lists(&self) -> Vec<ListDto> {
        lock(&self.store).lists()
    }

    pub fn starred(&self) -> Vec<StarredDto> {
        lock(&self.store).starred()
    }

    pub fn search(&self, query: &str, chat: Option<&str>) -> Vec<StarredDto> {
        let limit = if chat.is_some() { crate::store::CHAT_SEARCH_LIMIT } else { crate::store::SEARCH_LIMIT };
        let terms = lock(&self.store).search_terms(query);
        let saved = self.history.search(&terms, chat, limit);
        lock(&self.store).search(query, chat, limit, saved)
    }

    pub fn contacts(&self) -> Vec<ContactDto> {
        lock(&self.store).contacts()
    }

    pub fn person(&self, id: &str) -> crate::store::PersonDto {
        lock(&self.store).person(id)
    }

    /// A group's info from what is known here: Signal's bridge names its members.
    pub fn group_info(&self, id: &str) -> crate::store::GroupInfoDto {
        lock(&self.store).group_info(id)
    }

    /// Who got and read a message of ours, and when.
    pub fn message_info(&self, chat_id: &str, message_id: &str) -> Option<crate::store::MessageInfoDto> {
        lock(&self.store).message_info(chat_id, message_id)
    }

    // Signal has no favorites, lists or stars of its own, so these stay on
    // this computer.

    pub fn set_favorite(&self, chat_id: &str, favorite: bool) {
        lock(&self.store).set_favorite(chat_id, favorite);
        self.mark_dirty();
    }

    /// Creates a list, or renames an existing one, and adds and removes
    /// chats. Returns its id.
    pub fn save_list(&self, id: Option<String>, name: &str, add: &[String], remove: &[String]) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("The list needs a name.".into());
        }
        let mut store = lock(&self.store);
        let (id, order) = match id {
            Some(id) => (id.clone(), store.list(&id).ok_or("That list is gone.")?.order),
            None => store.next_list(),
        };
        store.edit_list(&id, Some(name), true, Some(order), None);
        for chat in remove {
            store.set_list_chat(&id, chat, false);
        }
        for chat in add {
            store.set_list_chat(&id, chat, true);
        }
        drop(store);
        self.mark_dirty();
        Ok(id)
    }

    pub fn delete_list(&self, id: &str) {
        lock(&self.store).delete_list(id);
        self.mark_dirty();
    }

    pub fn set_starred(&self, chat_id: &str, message_id: &str, starred: bool) -> Result<MessageDto, String> {
        self.recall(chat_id, message_id);
        let dto = lock(&self.store)
            .set_starred(chat_id, message_id, starred)
            .ok_or("That message is gone.")?;
        self.mark_dirty();
        Ok(dto)
    }

    /// Clears the unread count and has the bridge pass the news on: to our
    /// other devices, and to the senders when the account sends read receipts.
    pub fn person_details(&self, id: &str) -> crate::store::PersonDetailsDto {
        crate::store::PersonDetailsDto { common_groups: lock(&self.store).common_groups(id), ..Default::default() }
    }

    /// Mutes a chat until a time, or for good without one, or unmutes it,
    /// on this computer.
    pub fn set_muted(&self, chat_id: &str, muted: bool, until_ms: Option<i64>) {
        lock(&self.store).set_muted(chat_id, muted.then(|| until_ms.unwrap_or(i64::MAX)));
        self.mark_dirty();
    }

    /// Archives a chat or brings it back, on this computer: Signal doesn't
    /// tell linked devices. Archiving unpins it.
    pub fn set_archived(&self, chat_id: &str, archived: bool) {
        let mut store = lock(&self.store);
        store.set_archived(chat_id, archived);
        if archived {
            store.set_pinned(chat_id, None);
        }
        drop(store);
        self.mark_dirty();
    }

    /// Deletes a chat and its messages, on this computer: Signal doesn't tell
    /// linked devices.
    pub fn delete_chat(&self, chat_id: &str) {
        let mut store = lock(&self.store);
        let before = store.clear_point(chat_id);
        store.delete_chat(chat_id, before);
        drop(store);
        self.chat_emptied(chat_id);
    }

    /// Empties a chat of its messages on this computer, keeping it in the
    /// list; starred messages stay when `keep_starred`.
    pub fn clear_chat(&self, chat_id: &str, keep_starred: bool) {
        let mut store = lock(&self.store);
        let before = store.clear_point(chat_id);
        store.clear_chat(chat_id, before, keep_starred);
        drop(store);
        self.chat_emptied(chat_id);
    }

    /// Tells the UI a chat lost its messages, so an open one shows it.
    fn chat_emptied(&self, chat_id: &str) {
        let chat = lock(&self.store).chat_key(chat_id);
        let _ = self.app.emit("signal://cleared", chat);
        self.mark_dirty();
    }

    /// Pins a chat to the top of the list or unpins it, on this computer.
    pub fn set_pinned(&self, chat_id: &str, pinned: bool) -> Result<(), String> {
        let mut store = lock(&self.store);
        if pinned && store.pinned_count() >= MAX_PINNED {
            return Err(format!("You can only pin up to {MAX_PINNED} chats."));
        }
        store.set_pinned(chat_id, pinned.then(crate::store::now_ms));
        drop(store);
        self.mark_dirty();
        Ok(())
    }

    /// Marks a chat unread, or read. Signal keeps no such mark for linked
    /// devices, so it stays on this computer.
    pub fn set_unread(&self, chat_id: &str, unread: bool) {
        lock(&self.store).set_marked_unread(chat_id, unread);
        self.mark_dirty();
    }

    pub fn mark_read(self: &Arc<Self>, chat_id: &str) {
        // Opening a chat asks for this every time; one with nothing unread
        // changes nothing, and marking it dirty would redraw the chat list.
        let (read, quiet) = {
            let mut store = lock(&self.store);
            if !store.has_unread(chat_id) {
                return;
            }
            let quiet = store.is_request(chat_id) || store.is_blocked(chat_id);
            (store.mark_read(chat_id), quiet)
        };
        // Reading starts the countdown of disappearing messages.
        self.expiry.notify_one();
        self.mark_dirty();
        let messages: Vec<serde_json::Value> = read
            .iter()
            .filter_map(|m| Some(serde_json::json!({ "sender": m.sender.as_ref()?, "ts": m.ts_ms })))
            .collect();
        if messages.is_empty() {
            return;
        }
        self.send_read_receipts(messages, quiet);
    }

    fn send_read_receipts(self: &Arc<Self>, messages: Vec<serde_json::Value>, quiet: bool) {
        let mgr = self.clone();
        tauri::async_runtime::spawn(async move {
            let command = serde_json::json!({ "cmd": "read", "messages": messages, "ts": now_ms(), "quiet": quiet });
            if let Err(e) = mgr.request(command, SEND_TIMEOUT).await {
                // The chat is already read here, so nothing would try again.
                if lock(&mgr.status).state != AccountState::Connected {
                    lock(&mgr.unsent_reads).push((messages, quiet));
                    log::info!("signal: read receipts kept until Signal connects");
                } else {
                    log::warn!("signal: read receipts not sent: {e}");
                }
            }
        });
    }

    /// Sends the read receipts kept while Signal was offline.
    fn flush_read_receipts(self: &Arc<Self>) {
        let unsent = std::mem::take(&mut *lock(&self.unsent_reads));
        for (messages, quiet) in unsent {
            self.send_read_receipts(messages, quiet);
        }
    }

    /// Sends a command to the bridge and waits for it to report back.
    async fn request(
        &self,
        mut command: serde_json::Value,
        timeout: Duration,
    ) -> Result<Option<String>, String> {
        if lock(&self.status).state != AccountState::Connected {
            return Err("Signal is not connected.".into());
        }
        let id = self.next_request.fetch_add(1, Ordering::Relaxed);
        command["id"] = id.into();
        let (done, answer) = oneshot::channel();
        lock(&self.pending).insert(id, done);

        let written = match self.bridge.lock().await.as_mut() {
            Some(bridge) => bridge
                .stdin
                .write_all(format!("{command}\n").as_bytes())
                .await
                .map_err(|e| e.to_string()),
            None => Err("Signal is not connected.".into()),
        };
        let outcome = match written {
            Ok(()) => match tokio::time::timeout(timeout, answer).await {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(_)) => Err("Signal disconnected.".into()),
                Err(_) => Err("Signal did not answer in time.".into()),
            },
            Err(e) => Err(e),
        };
        lock(&self.pending).remove(&id);
        outcome
    }

    /// The id a message has here: our own are keyed by timestamp alone, which
    /// is what receipts and reactions refer to.
    fn message_id(&self, author: &str, ts: i64) -> String {
        if lock(&self.store).own_id() == Some(author) {
            ts.to_string()
        } else {
            format!("{ts}-{}", author.get(..8).unwrap_or(author))
        }
    }

    /// Downloads one of a message's attachments if needed. Returns its path
    /// in the media directory: a plain file name, except for documents,
    /// which keep the name they were sent with in a folder of their own.
    pub async fn fetch_media(&self, chat_id: &str, message_id: &str, index: usize) -> Result<String, String> {
        self.recall(chat_id, message_id);
        let media = lock(&self.store)
            .media(chat_id, message_id, index)
            .ok_or("This attachment is no longer available.")?;
        let name = media_file_name(&media);
        let dir = self.dir.join(MEDIA_DIR);
        let path = dir.join(&name);
        if path.exists() {
            return Ok(name);
        }
        if let Some(parent) = path.parent() {
            secure_dir(parent).map_err(|e| e.to_string())?;
        }
        // The bridge writes it plain into memory, and it is sealed from there.
        let incoming = crate::vault::handoff_path("signal-media").map_err(|e| e.to_string())?;
        if release_notes::is_note_image(&media) {
            let bytes = tauri::async_runtime::spawn_blocking(move || release_notes::fetch_image(&media))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("The attachment was not downloaded: {e}"))?;
            let saved = fs::write(&incoming, bytes).and_then(|()| crate::vault::get().import(&incoming, &path));
            let _ = fs::remove_file(&incoming);
            saved.map_err(|e| format!("The attachment could not be saved: {e}"))?;
            return Ok(name);
        }
        let command = serde_json::json!({
            "cmd": "media",
            "path": incoming,
            "media": {
                "mime": media.mime,
                "cdn": media.cdn,
                "cdnKey": media.cdn_key,
                "key": media.key,
                "size": media.size,
            },
        });
        let fetched = self.request(command, MEDIA_TIMEOUT).await;
        if let Err(e) = fetched {
            let _ = fs::remove_file(&incoming);
            return Err(format!("The attachment was not downloaded: {e}"));
        }
        crate::vault::get()
            .import(&incoming, &path)
            .map_err(|e| format!("The attachment could not be saved: {e}"))?;
        Ok(name)
    }

    /// Downloads an attachment if needed and opens it with the system's app
    /// for its type.
    pub async fn open_media(&self, chat_id: &str, message_id: &str, index: usize) -> Result<(), String> {
        self.recall(chat_id, message_id);
        if lock(&self.store).is_view_once(chat_id, message_id) {
            return Err("A view-once photo or video only opens here.".into());
        }
        use tauri_plugin_opener::OpenerExt;
        let name = self.fetch_media(chat_id, message_id, index).await?;
        let file_name = Path::new(&name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let path = crate::vault::get()
            .export(&self.dir.join(MEDIA_DIR).join(&name), &file_name)
            .map_err(|e| format!("The attachment could not be opened: {e}"))?;
        self.app
            .opener()
            .open_path(path.to_string_lossy(), None::<&str>)
            .map_err(|e| format!("The attachment could not be opened: {e}"))
    }

    /// Downloads an attachment if needed and saves a copy in the Downloads
    /// folder, returning where it went.
    pub async fn save_media(&self, chat_id: &str, message_id: &str, index: usize, dir: Option<&str>) -> Result<String, String> {
        if lock(&self.store).is_view_once(chat_id, message_id) {
            return Err("A view-once photo or video can't be saved.".into());
        }
        let name = self.fetch_media(chat_id, message_id, index).await?;
        crate::account::save_to_downloads(&self.app, &self.dir.join(MEDIA_DIR).join(&name), dir)
    }

    /// Adds the release notes Signal published since the last look to the
    /// "Signal" chat, as Signal's own apps do. Read at most every few hours.
    fn check_release_notes(self: &Arc<Self>) {
        if lock(&self.status).state != AccountState::Connected
            || now_ms() - self.notes_checked_ms.load(Ordering::Acquire) < release_notes::CHECK_EVERY_MS
        {
            return;
        }
        let phone = lock(&self.status).me.as_ref().and_then(|me| me.phone.clone());
        let own_id = lock(&self.store).own_id().map(str::to_string);
        let (Some(phone), Some(own_id)) = (phone, own_id) else { return };
        if self.notes_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let mgr = self.clone();
        tauri::async_runtime::spawn(async move {
            let dir = mgr.dir.clone();
            let fetched = tauri::async_runtime::spawn_blocking(move || {
                let mut seen = release_notes::load_seen(&dir);
                let notes = release_notes::fetch_new(&seen, &own_id, &phone, &release_notes::locales())?;
                seen.extend(notes.iter().map(|n| n.id.clone()));
                Ok::<_, String>((notes, seen))
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            match fetched {
                Ok((notes, seen)) => {
                    mgr.notes_checked_ms.store(now_ms(), Ordering::Release);
                    if !notes.is_empty() {
                        mgr.add_release_notes(notes);
                        release_notes::save_seen(&mgr.dir, &seen);
                    }
                }
                Err(e) => log::warn!("signal: release notes not read: {e}"),
            }
            mgr.notes_running.store(false, Ordering::Release);
        });
    }

    fn add_release_notes(&self, notes: Vec<release_notes::ReleaseNote>) {
        let now = now_ms();
        let mut store = lock(&self.store);
        store.set_contact_name(release_notes::CHAT_ID, release_notes::CHAT_NAME);
        let mut added = Vec::new();
        for (i, note) in notes.into_iter().enumerate() {
            let incoming = Incoming {
                chat: release_notes::CHAT_ID.into(),
                is_group: false,
                // No sender: nobody to send read receipts to.
                sender: None,
                push_name: None,
                lid_pn_pairs: Vec::new(),
                message: StoredMessage {
                    id: note.id,
                    from_me: false,
                    // In the order Signal lists them.
                    ts_ms: now + i as i64,
                    author_jid: None,
                    content: note.content,
                    status: None,
                    reactions: Vec::new(),
                    wire: None,
                    read_by: Vec::new(),
                    receipts: Vec::new(),
                    starred: false,
                    deleted: None,
                    edited_ms: None,
                    expires_in: None,
                    expires_at_ms: None,
                },
            };
            added.extend(store.ingest(incoming, true));
        }
        drop(store);
        for dto in added {
            let _ = self.app.emit("signal://message", dto);
        }
        self.mark_dirty();
    }

    /// Downloads our own profile picture and those of the listed chats that
    /// are due a check.
    fn sync_avatars(self: &Arc<Self>) {
        if self.avatars_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let mgr = self.clone();
        let generation = self.generation.load(Ordering::SeqCst);
        tauri::async_runtime::spawn(async move {
            mgr.run_avatar_sync(generation).await;
            mgr.avatars_running.store(false, Ordering::Release);
        });
    }

    /// Has the bridge look a picture up and files it under `owner` when it
    /// changed. Returns the id of the picture now on disk, if there is one.
    /// `Err` means the lookups should stop for now.
    async fn fetch_avatar(
        &self,
        dir: &Path,
        owner: &str,
        target: &str,
        stored: Option<&str>,
    ) -> Result<Option<String>, String> {
        let have = stored.filter(|id| dir.join(avatar_file(owner, id)).exists());
        let incoming = crate::vault::handoff_path("signal-avatar").map_err(|e| e.to_string())?;
        let command = serde_json::json!({
            "cmd": "avatar",
            "target": target,
            "have": have,
            "path": incoming,
        });
        let picture = self.request(command, AVATAR_TIMEOUT).await;
        let picture = picture.inspect_err(|_| {
            let _ = fs::remove_file(&incoming);
        })?;
        match picture.as_deref().filter(|id| Some(*id) != have) {
            Some(id) => crate::vault::get().import(&incoming, &dir.join(avatar_file(owner, id))).map_err(|e| e.to_string())?,
            None => {
                let _ = fs::remove_file(&incoming);
            }
        }
        if let Some(old) = stored.filter(|old| Some(*old) != picture.as_deref()) {
            let _ = fs::remove_file(dir.join(avatar_file(owner, old)));
        }
        Ok(picture)
    }

    /// A dropped connection ends the lookups quietly: "connected" starts them again.
    fn avatars_stopped(&self, error: &str) {
        if lock(&self.status).state == AccountState::Connected {
            log::warn!("signal: profile picture lookups stopped: {error}");
        } else {
            log::debug!("signal: profile picture lookups paused while disconnected: {error}");
        }
    }

    async fn run_avatar_sync(&self, generation: u64) {
        let dir = self.dir.join(AVATAR_DIR);
        if let Err(e) = secure_dir(&dir) {
            return log::warn!("signal: could not create {}: {e}", dir.display());
        }
        let own = lock(&self.store).own_avatar_due();
        if let Some((id, stored)) = own {
            match self.fetch_avatar(&dir, OWN_AVATAR, &id, stored.as_deref()).await {
                Ok(picture) => {
                    let avatar = {
                        let mut store = lock(&self.store);
                        store.set_own_avatar(picture);
                        store.own_avatar()
                    };
                    self.set_status(|s| {
                        if let Some(me) = s.me.as_mut() {
                            me.avatar = avatar;
                        }
                    });
                    self.mark_dirty();
                }
                Err(e) => return self.avatars_stopped(&e),
            }
        }
        loop {
            let due = lock(&self.store).avatars_due(20);
            if due.is_empty() {
                return;
            }
            for (chat_id, stored) in due {
                if self.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                // Not an account: the UI draws Signal's logo.
                if chat_id == release_notes::CHAT_ID {
                    lock(&self.store).avatar_checked(&chat_id);
                    continue;
                }
                match self.fetch_avatar(&dir, &chat_id, &chat_id, stored.as_deref()).await {
                    Ok(picture) => lock(&self.store).set_avatar(&chat_id, picture),
                    Err(e) => return self.avatars_stopped(&e),
                }
                self.mark_dirty();
                tokio::time::sleep(AVATAR_PACE).await;
            }
        }
    }

    /// Reacts to a message, or takes the reaction back when it is already there.
    pub async fn react(&self, chat_id: &str, message_id: &str, emoji: &str) -> Result<MessageDto, String> {
        writable(chat_id)?;
        self.recall(chat_id, message_id);
        let (target, me) = {
            let store = lock(&self.store);
            (
                store.reaction_target(chat_id, message_id).ok_or("That message is gone.")?,
                store.own_id().ok_or("Signal is not connected.")?.to_string(),
            )
        };
        let remove = target.mine.as_deref() == Some(emoji);
        let author = if target.from_me { me.clone() } else { target.author.ok_or("That message has no sender.")? };
        let command = serde_json::json!({
            "cmd": "react",
            "chat": chat_id,
            "targetAuthor": author,
            "targetTs": target.ts_ms,
            "emoji": emoji,
            "remove": remove,
            "ts": now_ms(),
        });
        self.request(command, SEND_TIMEOUT)
            .await
            .map_err(|e| format!("The reaction was not sent: {e}"))?;
        let dto = lock(&self.store)
            .set_reaction(chat_id, message_id, &me, (!remove).then_some(emoji), Some(now_ms()))
            .ok_or("That message is gone.")?;
        self.mark_dirty();
        Ok(dto)
    }

    /// Tells the chat we are typing or stopped. Signal has no "recording"
    /// state, so that counts as typing, as in Signal's apps.
    pub async fn set_typing(&self, chat_id: &str, state: &str) -> Result<(), String> {
        writable(chat_id)?;
        {
            let store = lock(&self.store);
            if store.is_request(chat_id) || store.is_blocked(chat_id) {
                return Ok(());
            }
        }
        let command = serde_json::json!({
            "cmd": "typing",
            "chat": chat_id,
            "active": state != "paused",
            "ts": now_ms(),
        });
        self.request(command, SEND_TIMEOUT).await.map(|_| ()).map_err(|e| format!("Typing not sent: {e}"))
    }

    /// Sets a chat's disappearing-message timer, in seconds (0 turns it off),
    /// and returns the line saying so.
    pub async fn set_disappearing(&self, chat_id: &str, secs: u32) -> Result<MessageDto, String> {
        writable(chat_id)?;
        let ts = now_ms();
        let command = serde_json::json!({ "cmd": "timer", "chat": chat_id, "secs": secs, "ts": ts });
        self.request(command, SEND_TIMEOUT)
            .await
            .map_err(|e| format!("The timer was not changed: {e}"))?;
        let is_group = chat_id.starts_with("g.");
        let dto = lock(&self.store)
            .ingest(timer_note(chat_id, is_group, None, ts.to_string(), ts, secs), false)
            .ok_or("The timer was changed but could not be shown.")?;
        self.mark_dirty();
        Ok(dto)
    }

    /// Blocks or unblocks a person or a group, on the phone too.
    pub async fn set_blocked(&self, id: &str, blocked: bool) -> Result<(), String> {
        writable(id)?;
        let command = serde_json::json!({ "cmd": "block", "target": id, "blocked": blocked, "ts": now_ms() });
        self.request(command, SEND_TIMEOUT)
            .await
            .map_err(|e| format!("They were not {}: {e}", if blocked { "blocked" } else { "unblocked" }))?;
        let mut store = lock(&self.store);
        store.set_blocked(id, blocked);
        if blocked {
            store.set_request(id, false);
        }
        drop(store);
        self.mark_dirty();
        Ok(())
    }

    /// A view-once message was looked at here and closed: it goes, here and
    /// on our other devices, as on Signal's apps.
    pub async fn view_once_viewed(&self, chat_id: &str, message_id: &str) -> Result<MessageDto, String> {
        self.recall(chat_id, message_id);
        let (dto, files, source) = {
            let mut store = lock(&self.store);
            let source = store.quote_source(chat_id, message_id).ok_or("That message is gone.")?;
            let (dto, files) = store.view_once_opened(chat_id, message_id).ok_or("It was already opened.")?;
            (dto, files, source)
        };
        self.drop_view_once(chat_id, source.ts_ms, files).await;
        if let Some(sender) = source.sender {
            let command = serde_json::json!({ "cmd": "view_once_open", "sender": sender, "targetTs": source.ts_ms, "ts": now_ms() });
            if let Err(e) = self.request(command, SEND_TIMEOUT).await {
                log::warn!("signal: a view-once message opened here stays unopened on the phone: {e}");
            }
        }
        Ok(dto)
    }

    /// What is left of an opened view-once message: its files here, and
    /// presage's copy, so a replay doesn't bring it back.
    async fn drop_view_once(&self, chat_id: &str, ts: i64, files: Vec<MediaRef>) {
        for media in files {
            let _ = fs::remove_file(self.dir.join(MEDIA_DIR).join(media_file_name(&media)));
        }
        self.mark_dirty();
        let command = serde_json::json!({ "cmd": "forget", "chat": chat_id, "timestamps": [ts] });
        if let Err(e) = self.request(command, SEND_TIMEOUT).await {
            log::info!("signal: an opened view-once message left in the session store: {e}");
        }
    }

    /// Answers a message request: `accept` lets them see we read their
    /// messages and gives them our name and picture, `delete` removes the
    /// chat, `block` blocks them. Our other devices are told each.
    pub async fn respond_request(&self, chat_id: &str, action: &str) -> Result<(), String> {
        if action == "block" {
            self.set_blocked(chat_id, true).await?;
        }
        let command = serde_json::json!({ "cmd": "respond", "chat": chat_id, "action": action, "ts": now_ms() });
        let sent = self.request(command, SEND_TIMEOUT).await;
        match action {
            "accept" => {
                sent.map_err(|e| format!("The request was not accepted: {e}"))?;
                lock(&self.store).set_request(chat_id, false);
                self.mark_dirty();
            }
            // Gone here either way; the phone just isn't told.
            "delete" => {
                if let Err(e) = sent {
                    log::warn!("signal: message request deletion not synced: {e}");
                }
                self.delete_chat(chat_id);
            }
            _ => {
                if let Err(e) = sent {
                    log::warn!("signal: message request answer not synced: {e}");
                }
            }
        }
        Ok(())
    }

    /// Deletes a message here, or for everyone when `for_everyone` and it is
    /// ours. Returns what is left of it, if anything is shown.
    pub async fn delete_message(&self, chat_id: &str, message_id: &str, for_everyone: bool) -> Result<Option<MessageDto>, String> {
        self.recall(chat_id, message_id);
        if for_everyone {
            let target = lock(&self.store).quote_source(chat_id, message_id).ok_or("That message is gone.")?;
            if !target.from_me {
                return Err("Only your own messages can be deleted for everyone.".into());
            }
            let command = serde_json::json!({ "cmd": "delete", "chat": chat_id, "targetTs": target.ts_ms, "ts": now_ms() });
            self.request(command, SEND_TIMEOUT)
                .await
                .map_err(|e| format!("The message was not deleted: {e}"))?;
        }
        let how = if for_everyone { Deletion::ForEveryone } else { Deletion::ForMe };
        let dto = lock(&self.store).delete_message(chat_id, message_id, how);
        self.mark_dirty();
        Ok(dto.filter(|_| for_everyone))
    }

    /// Changes what one of our texts says, for everyone, within Signal's
    /// edit window. `styled` is the text as Signal formats it.
    pub async fn edit_message(&self, chat_id: &str, message_id: &str, text: &str, styled: Option<Styled>) -> Result<MessageDto, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("The message is empty.".into());
        }
        self.recall(chat_id, message_id);
        let (target, reply) = {
            let store = lock(&self.store);
            if !store.can_edit(chat_id, message_id, EDIT_WINDOW_MS) {
                return Err("Only your own texts can be edited, up to 24 hours after sending.".into());
            }
            let target = store.quote_source(chat_id, message_id).ok_or("That message is gone.")?;
            (target, store.reply_of(chat_id, message_id))
        };
        // An edit is the whole message again, so it repeats the quote; one
        // whose quoted message is unknown goes without it.
        let quote = reply.and_then(|reply| {
            let ts: i64 = reply.id?.split('-').next()?.parse().ok()?;
            Some(serde_json::json!({ "ts": ts, "author": reply.author_jid?, "text": reply.text }))
        });
        let (body, ranges) = match styled.filter(|s| !s.ranges.is_empty()) {
            Some(styled) => (styled.body, styled.ranges),
            None => (text.to_string(), Vec::new()),
        };
        let ts = now_ms();
        let command = serde_json::json!({
            "cmd": "edit",
            "chat": chat_id,
            "targetTs": target.ts_ms,
            "text": body,
            "ranges": ranges,
            "quote": quote,
            "ts": ts,
        });
        self.request(command, SEND_TIMEOUT)
            .await
            .map_err(|e| format!("The message was not edited: {e}"))?;
        let dto = lock(&self.store).edit_message(chat_id, message_id, None, Content::text(text, None), ts);
        self.mark_dirty();
        dto.ok_or_else(|| "The message is no longer here.".into())
    }

    /// Sends a text, quoting the message `reply_to` when there is one.
    /// The message `reply_to` names, as the bridge quotes it and as it is
    /// shown here.
    fn quote(&self, chat_id: &str, reply_to: Option<&str>) -> Result<Option<(serde_json::Value, ReplyRef)>, String> {
        let Some(id) = reply_to else {
            return Ok(None);
        };
        self.recall(chat_id, id);
        let store = lock(&self.store);
        let source = store.quote_source(chat_id, id).ok_or("That message is gone.")?;
        let author = match source.sender {
            Some(sender) if !source.from_me => sender,
            _ => store.own_id().ok_or("Signal is not connected.")?.to_string(),
        };
        // A quoted photo goes as what it is, so Signal shows it as one; its
        // text is then only the caption.
        let (text, files) = if source.files.is_empty() {
            (&source.text, Vec::new())
        } else {
            (&source.body, source.files.iter().map(|(mime, name)| serde_json::json!({ "mime": mime, "fileName": name })).collect())
        };
        let quote = serde_json::json!({ "ts": source.ts_ms, "author": author, "text": text, "attachments": files });
        Ok(Some((quote, ReplyRef { author_jid: Some(author), id: Some(id.to_string()), text: source.text })))
    }

    /// Files a message we just sent, keyed by its timestamp, and returns it
    /// as the UI shows it.
    fn store_sent(&self, chat_id: &str, ts: i64, content: Content) -> Result<MessageDto, String> {
        let (is_group, expire) = {
            let store = lock(&self.store);
            (store.list_chats().iter().any(|c| c.id == chat_id && c.is_group), store.expire_secs(chat_id))
        };
        let incoming = Incoming {
            chat: chat_id.to_string(),
            is_group,
            sender: None,
            push_name: None,
            lid_pn_pairs: Vec::new(),
            message: StoredMessage {
                id: ts.to_string(),
                from_me: true,
                ts_ms: ts,
                author_jid: None,
                content,
                status: Some(Delivery::Sent),
                reactions: Vec::new(),
                wire: None,
                read_by: Vec::new(),
                receipts: Vec::new(),
                starred: false,
                deleted: None,
                edited_ms: None,
                expires_in: (expire > 0).then_some(expire),
                expires_at_ms: None,
            },
        };
        let mut store = lock(&self.store);
        let mut dto = store
            .ingest(incoming, false)
            .ok_or("The message was sent but could not be shown.")?;
        let id = ts.to_string();
        for (delivery, reader) in lock(&self.early_receipts).remove(&id).unwrap_or_default() {
            if let Some(updated) = store.apply_receipt(chat_id, std::slice::from_ref(&id), delivery, reader.as_deref()).pop() {
                dto = updated;
            }
        }
        drop(store);
        self.expiry.notify_one();
        self.mark_dirty();
        Ok(dto)
    }

    pub async fn send_text(
        &self,
        chat_id: &str,
        text: &str,
        reply_to: Option<&str>,
        link: Option<OutgoingLink>,
        styled: Option<Styled>,
    ) -> Result<MessageDto, String> {
        writable(chat_id)?;
        let text = text.trim();
        if text.is_empty() {
            return Err("The message is empty.".into());
        }
        let (quote, reply) = self.quote(chat_id, reply_to)?.unzip();
        let ts = now_ms();
        let link = link.filter(|l| text.contains(&l.url));
        // The card's picture goes to the bridge as a file, like an attachment,
        // and is uploaded with the message.
        let picture = match link.as_ref().and_then(|l| OutgoingLink::decoded(&l.image)) {
            Some(bytes) => {
                let staged = crate::vault::handoff_path("signal-outbox").map_err(|e| e.to_string())?;
                fs::write(&staged, &bytes).map_err(|e| format!("could not hand the link picture over: {e}"))?;
                Some(staged)
            }
            None => None,
        };
        let preview = link.as_ref().map(|l| {
            serde_json::json!({
                "url": l.url,
                "title": l.title,
                "description": l.description,
                "path": picture,
                "width": l.width,
                "height": l.height,
            })
        });
        // Signal formats with ranges over the text without its markers; the
        // text kept here keeps them, as WhatsApp's does.
        let (body, ranges) = match styled.filter(|s| !s.ranges.is_empty()) {
            Some(styled) => (styled.body, styled.ranges),
            None => (text.to_string(), Vec::new()),
        };
        let command = serde_json::json!({
            "cmd": "send",
            "chat": chat_id,
            "text": body,
            "ts": ts,
            "quote": quote,
            "preview": preview,
            "ranges": ranges,
            "expire": lock(&self.store).expire_secs(chat_id),
        });
        let sent = self.request(command, UPLOAD_TIMEOUT).await;
        if let Some(path) = picture {
            let _ = fs::remove_file(path);
        }
        sent.map_err(|e| format!("The message was not sent: {e}"))?;
        let mut content = Content::text(text, reply);
        content.link = link.map(|l| LinkPreview {
            thumbnail: OutgoingLink::decoded(&l.thumbnail)
                .map(|bytes| format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))),
            url: l.url,
            title: l.title,
            description: l.description,
            large: None,
        });
        self.store_sent(chat_id, ts, content)
    }

    /// Hands a file to the bridge to upload and send, and keeps it as the
    /// downloaded copy of the attachment we show.
    pub async fn send_file(&self, file: OutgoingFile, bytes: Vec<u8>) -> Result<MessageDto, String> {
        let chat_id = file.chat_id.as_str();
        writable(chat_id)?;
        let (quote, reply) = self.quote(chat_id, file.reply_to.as_deref())?.unzip();
        let mime = match file.base_mime() {
            mime if mime.is_empty() => "application/octet-stream".to_string(),
            mime => mime,
        };
        let (kind, msg_kind, label) = match mime.split('/').next().unwrap_or_default() {
            // A drawing, not a picture Signal's apps show: it goes as a file.
            "image" if mime == "image/svg+xml" => ("file", MsgKind::Media, file.name.clone()),
            "image" => ("image", MsgKind::Image, "Photo".to_string()),
            "video" => ("video", MsgKind::Media, "Video".to_string()),
            "audio" => ("audio", MsgKind::Media, "Audio".to_string()),
            _ => ("file", MsgKind::Media, file.name.clone()),
        };

        // The bridge reads the file from here rather than through the pipe,
        // which carries one JSON line per command.
        // It has to be plain for the bridge, so it waits in memory, not on disk.
        let ts = now_ms();
        let staged = crate::vault::handoff_path("signal-outbox").map_err(|e| e.to_string())?;
        fs::write(&staged, &bytes).map_err(|e| format!("could not hand the file over: {e}"))?;
        let command = serde_json::json!({
            "cmd": "send_file",
            "chat": chat_id,
            "path": staged,
            "mime": mime,
            "fileName": file.name,
            "kind": kind,
            "width": file.width,
            "height": file.height,
            "caption": file.caption(),
            "quote": quote,
            "ts": ts,
            "expire": lock(&self.store).expire_secs(chat_id),
        });
        let answer = self.request(command, UPLOAD_TIMEOUT).await;
        let media = match answer {
            Ok(Some(media)) => serde_json::from_str::<MediaRef>(&media).ok(),
            Ok(None) => None,
            Err(e) => {
                let _ = fs::remove_file(&staged);
                return Err(format!("The file was not sent: {e}"));
            }
        };
        // Kept where a download of it would go, so it opens without one.
        match &media {
            Some(media) => {
                let path = self.dir.join(MEDIA_DIR).join(media_file_name(media));
                if let Some(parent) = path.parent() {
                    let _ = secure_dir(parent);
                }
                if let Err(e) = crate::vault::get().import(&staged, &path) {
                    log::warn!("signal: could not keep a copy of the sent file: {e}");
                }
            }
            None => {
                let _ = fs::remove_file(&staged);
            }
        }
        let mut content = Content::media(msg_kind, label, file.caption());
        content.reply_to = reply;
        content.attachments.extend(media);
        self.store_sent(chat_id, ts, content)
    }

    fn handle_event(self: &Arc<Self>, event: BridgeEvent) {
        match event {
            BridgeEvent::State { state, error } => match state.as_str() {
                // Waiting for the link command we already queued.
                "idle" => {}
                "qr_expired" => self.set_status(|s| {
                    s.state = AccountState::QrExpired;
                    s.qr_svg = None;
                }),
                "connecting" => self.set_status(|s| {
                    s.state = AccountState::Connecting;
                    s.qr_svg = None;
                    s.error = None;
                }),
                "connected" => {
                    self.set_status(|s| {
                        s.state = AccountState::Connected;
                        s.error = None;
                    });
                    self.flush_read_receipts();
                    self.sync_avatars();
                    self.check_release_notes();
                }
                _ => self.fail(error.unwrap_or_else(|| "Signal reported a problem.".into())),
            },
            BridgeEvent::Qr { url, ttl_secs } => {
                let svg = render_qr(&url);
                self.set_status(|s| {
                    s.state = AccountState::Qr;
                    s.qr_svg = svg;
                    s.qr_timeout_secs = Some(ttl_secs);
                    s.error = None;
                });
            }
            BridgeEvent::Me { id, phone, name } => {
                if let Err(e) = fs::write(self.dir.join(LINKED_MARKER), b"") {
                    log::warn!("signal: could not write link marker: {e}");
                }
                let avatar = {
                    let mut store = lock(&self.store);
                    store.set_own_ids([id]);
                    store.own_avatar()
                };
                self.set_status(|s| {
                    s.linked = true;
                    s.qr_svg = None;
                    let name = name.or_else(|| s.me.as_ref().and_then(|me| me.name.clone()));
                    s.me = Some(Me { phone: Some(phone), name, avatar });
                });
                self.mark_dirty();
            }
            BridgeEvent::Contact { id, name, saved } => {
                let mut store = lock(&self.store);
                if saved {
                    store.set_contact_name(&id, &name);
                    // Someone in the phone's contacts is no stranger.
                    store.set_request(&id, false);
                } else {
                    store.set_push_name(&id, &name);
                }
                drop(store);
                self.mark_dirty();
            }
            BridgeEvent::Group { id, name, members, details } => {
                let mut store = lock(&self.store);
                store.set_group_name(&id, &name);
                let admins = details.as_ref().map(|d| d.admins.as_slice()).unwrap_or_default();
                if !members.is_empty() {
                    let members: Vec<_> = members
                        .into_iter()
                        .map(|member| crate::store::GroupMember {
                            admin: admins.contains(&member),
                            id: member,
                            pn: None,
                            lid: None,
                            super_admin: false,
                        })
                        .collect();
                    store.set_group_participants(&id, &members);
                }
                if let Some(details) = details {
                    store.set_group_facts(
                        &id,
                        crate::store::GroupFacts { description: details.description, created_ms: None, creator: None, locked: details.locked },
                    );
                    store.set_group_waiting(&id, details.invited, details.requesting, details.add_locked);
                    // The group's own timer is the one that holds.
                    store.set_timer(&id, true, details.timer, now_ms());
                }
                drop(store);
                let _ = self.app.emit("signal://group", &id);
                self.mark_dirty();
            }
            BridgeEvent::GroupChange { chat, editor, ts, changes, history } => {
                let from_me = editor.as_deref().is_some_and(|e| lock(&self.store).own_id() == Some(e));
                let short = editor.as_deref().map_or("", |e| e.get(..8).unwrap_or(e)).to_string();
                for (index, note) in changes.into_iter().enumerate() {
                    if note.kind == "avatar" {
                        lock(&self.store).avatar_stale(&chat);
                    }
                    let mut incoming = timer_note(&chat, true, if from_me { None } else { editor.clone() }, format!("{ts}-{short}-g{index}"), ts, 0);
                    incoming.message.content = Content::group_note(note);
                    let dto = lock(&self.store).ingest(incoming, false);
                    if let Some(dto) = dto
                        && !history
                    {
                        let _ = self.app.emit("signal://message", dto);
                    }
                }
                self.mark_dirty();
            }
            BridgeEvent::Message { chat, is_group, sender, from_me, ts, kind, text, media_label, quote, attachments, history, delivery, expires_in, expire_start, view_once } => {
                // A view-once photo or video is never shown as one: it opens
                // once from its own bubble. Ours, sent from the phone, can't be opened.
                let (kind, media_label, attachments, view_once) = if view_once {
                    let what = match attachments.first().map(MediaRef::kind) {
                        Some("video") => "View-once video",
                        Some("image" | "gif") => "View-once photo",
                        _ => "View-once media",
                    };
                    let state = match () {
                        _ if from_me => ViewOnce::Sent,
                        _ if attachments.is_empty() => ViewOnce::Viewed,
                        _ => ViewOnce::Unopened,
                    };
                    let attachments = if state == ViewOnce::Unopened { attachments } else { Vec::new() };
                    (MsgKind::Media, Some(what.to_string()), attachments, Some(state))
                } else {
                    (kind, media_label, attachments, None)
                };
                let reply_to = quote.map(|q| ReplyRef {
                    id: q.author.as_deref().zip(q.ts).map(|(author, ts)| self.message_id(author, ts)),
                    author_jid: q.author,
                    text: q.text,
                });
                let content = Content {
                    kind,
                    text,
                    media_label,
                    voice_seconds: None,
                    waveform: Vec::new(),
                    reply_to,
                    attachments,
                    media: None,
                    wa_media: None,
                    link: None,
                    forwarded: 0,
                    place: None,
                    contacts: Vec::new(),
                    poll: None,
                    mentions_all: false,
                    timer: None,
                    sticker_pack: None,
                    hd: false,
                    text_links: Vec::new(),
                    view_once,
                    group_note: None,
                };
                let id = if from_me { ts.to_string() } else { self.message_id(&sender, ts) };
                let incoming = Incoming {
                    chat,
                    is_group,
                    sender: Some(sender),
                    push_name: None,
                    lid_pn_pairs: Vec::new(),
                    message: StoredMessage {
                        id,
                        from_me,
                        ts_ms: ts,
                        author_jid: None,
                        content,
                        status: from_me.then(|| delivery.unwrap_or(Delivery::Sent)),
                        reactions: Vec::new(),
                        wire: None,
                        read_by: Vec::new(),
                        receipts: Vec::new(),
                        starred: false,
                        deleted: None,
                        edited_ms: None,
                        expires_in,
                        expires_at_ms: expire_start.zip(expires_in).map(|(start, secs)| start + secs as i64 * 1000),
                    },
                };
                // History arrives in bulk and was already seen on the phone.
                let mut store = lock(&self.store);
                // Signal drops what blocked people and groups send.
                if !from_me
                    && let Some(sender) = incoming.sender.as_deref()
                    && (store.is_blocked(sender) || store.is_blocked(&incoming.chat))
                {
                    return;
                }
                // Someone we don't know writing first is a message request, as
                // in Signal. Only for chats that start now: older ones were
                // answered, or not, on the phone, which doesn't say.
                let request = !from_me
                    && !history
                    && !is_group
                    && incoming.chat != release_notes::CHAT_ID
                    && !store.has_chat(&incoming.chat)
                    && incoming.sender.as_deref().is_some_and(|s| !store.is_saved_contact(s));
                let chat = incoming.chat.clone();
                if incoming.message.expires_in.is_some() {
                    self.expiry.notify_one();
                }
                if let Some(dto) = store.ingest(incoming, !history)
                    && !history
                {
                    if request {
                        store.set_request(&chat, true);
                    }
                    // As on the phone, a new message brings an archived chat
                    // back, unless it is muted.
                    store.unarchive_unless_muted(&dto.chat_id);
                    let notice = store.message_notice(&dto.chat_id, &dto.id);
                    drop(store);
                    let _ = self.app.emit("signal://message", dto);
                    if let Some(notice) = notice {
                        crate::notify::deliver(&self.app, "signal", "signal://notice", notice);
                    }
                }
                self.mark_dirty();
            }
            BridgeEvent::Delete { chat, sender, target_ts, history } => {
                let id = self.message_id(&sender, target_ts);
                self.recall(&chat, &id);
                let deleted = lock(&self.store).delete_message(&chat, &id, Deletion::ForEveryone);
                if let Some(dto) = deleted {
                    if !history {
                        let _ = self.app.emit("signal://message", dto);
                    }
                    self.mark_dirty();
                }
            }
            BridgeEvent::Edit { chat, sender, target_ts, ts, text, history } => {
                let id = self.message_id(&sender, target_ts);
                self.recall(&chat, &id);
                let edited = lock(&self.store).edit_message(&chat, &id, Some(&sender), Content::text(text.unwrap_or_default(), None), ts);
                if let Some(dto) = edited {
                    if !history {
                        let _ = self.app.emit("signal://message", dto);
                    }
                    self.mark_dirty();
                }
            }
            BridgeEvent::Reaction { chat, sender, target_author, target_ts, emoji, remove, history } => {
                if lock(&self.store).is_blocked(&sender) {
                    return;
                }
                let id = self.message_id(&target_author, target_ts);
                self.recall(&chat, &id);
                let (changed, notice) = {
                    let mut store = lock(&self.store);
                    // The bridge doesn't say when a live reaction was made; it is now, near enough.
                    let changed = store.set_reaction(&chat, &id, &sender, (!remove).then_some(&emoji), (!history).then(now_ms));
                    let notice = (changed.is_some() && !remove && !history)
                        .then(|| store.reaction_notice(&chat, &id, &sender, &emoji))
                        .flatten();
                    (changed, notice)
                };
                if let Some(dto) = changed {
                    if !history {
                        let _ = self.app.emit("signal://message", dto);
                    }
                    self.mark_dirty();
                }
                if let Some(notice) = notice {
                    crate::notify::deliver(&self.app, "signal", "signal://notice", notice);
                }
            }
            BridgeEvent::History { state, percent, error } => self.set_status(|s| {
                s.sync_progress = matches!(state.as_str(), "waiting" | "importing")
                    .then_some(percent.unwrap_or(0));
                if error.is_some() {
                    s.notice = error;
                }
            }),
            BridgeEvent::Receipt { ids, delivery, sender } => {
                let changed = {
                    let store = lock(&self.store);
                    let unknown: Vec<&String> = ids.iter().filter(|id| store.chat_of(id).is_none()).collect();
                    if !unknown.is_empty() {
                        let mut early = lock(&self.early_receipts);
                        if early.len() > 500 {
                            early.clear();
                        }
                        for id in unknown {
                            early.entry(id.clone()).or_default().push((delivery, sender.clone()));
                        }
                    }
                    drop(store);
                    lock(&self.store).apply_receipt_anywhere(&ids, delivery, sender.as_deref())
                };
                for dto in changed {
                    let _ = self.app.emit("signal://message", dto);
                }
                // Who got or read it is kept even when no tick changed.
                self.mark_dirty();
            }
            BridgeEvent::Read { messages } => {
                let ids: Vec<String> = messages.iter().map(|m| self.message_id(&m.sender, m.ts)).collect();
                let mut store = lock(&self.store);
                for id in ids {
                    if let Some(chat) = store.chat_of(&id) {
                        store.mark_read(&chat);
                    }
                }
                drop(store);
                self.expiry.notify_one();
                self.mark_dirty();
            }
            BridgeEvent::Typing { chat, is_group, sender, active } => {
                let store = lock(&self.store);
                if store.is_blocked(&sender) || store.is_blocked(&chat) {
                    return;
                }
                let chat_id = store.canonical(&chat);
                let typing = crate::wa::TypingDto {
                    who: is_group.then(|| store.display_name(&sender)),
                    chat_id,
                    recording: false,
                    active,
                };
                drop(store);
                let _ = self.app.emit("signal://typing", typing);
            }
            BridgeEvent::Timer { chat, is_group, sender, from_me, ts, secs, note, history } => {
                if !from_me && lock(&self.store).is_blocked(&sender) {
                    return;
                }
                if !note {
                    if lock(&self.store).set_timer(&chat, is_group, secs, ts) {
                        self.mark_dirty();
                    }
                    return;
                }
                let id = if from_me { ts.to_string() } else { self.message_id(&sender, ts) };
                let dto = lock(&self.store).ingest(timer_note(&chat, is_group, (!from_me).then_some(sender), id, ts, secs), false);
                if let Some(dto) = dto
                    && !history
                {
                    let _ = self.app.emit("signal://message", dto);
                }
                self.mark_dirty();
            }
            BridgeEvent::ViewOnceOpened { sender, ts } => {
                let id = self.message_id(&sender, ts);
                // A 1:1 chat is the sender's; a group's is wherever it is kept.
                self.recall(&sender, &id);
                let chats = lock(&self.store).chats_with(&id);
                for chat in chats {
                    let opened = lock(&self.store).view_once_opened(&chat, &id);
                    if let Some((dto, files)) = opened {
                        let _ = self.app.emit("signal://message", dto);
                        let mgr = self.clone();
                        tauri::async_runtime::spawn(async move { mgr.drop_view_once(&chat, ts, files).await });
                    }
                }
            }
            BridgeEvent::Blocked { ids, groups } => {
                if lock(&self.store).set_blocklist(ids.into_iter().chain(groups)) {
                    self.mark_dirty();
                }
            }
            BridgeEvent::Responded { chat, action } => match action.as_str() {
                "accept" => {
                    if lock(&self.store).set_request(&chat, false) {
                        self.mark_dirty();
                    }
                }
                "block" => {
                    let mut store = lock(&self.store);
                    store.set_blocked(&chat, true);
                    store.set_request(&chat, false);
                    drop(store);
                    self.mark_dirty();
                }
                "block_and_delete" => {
                    lock(&self.store).set_blocked(&chat, true);
                    self.delete_chat(&chat);
                }
                "delete" | "spam" => self.delete_chat(&chat),
                _ => {}
            },
            BridgeEvent::ProfileKey { id } => {
                // Keys also arrive while the bridge replays history, before it
                // is connected: the sync that "connected" starts picks those up.
                let connected = lock(&self.status).state == AccountState::Connected;
                if lock(&self.store).retry_missing_avatar(&id) && connected {
                    self.sync_avatars();
                }
            }
            BridgeEvent::Alias { pni, aci } => {
                lock(&self.store).learn_alias(&pni, &aci);
                self.mark_dirty();
            }
            BridgeEvent::Avatar { id, picture, error } => {
                if let Some(waiter) = lock(&self.pending).remove(&id) {
                    let _ = waiter.send(error.map_or(Ok(picture), Err));
                }
            }
            BridgeEvent::Uploaded { id, media, error } => {
                if let Some(waiter) = lock(&self.pending).remove(&id) {
                    let _ = waiter.send(error.map_or(Ok(media.map(|m| m.to_string())), Err));
                }
            }
            BridgeEvent::Pack { id, pack_id, pack_key, error } => {
                if let Some(waiter) = lock(&self.pending).remove(&id) {
                    let made = serde_json::json!({ "packId": pack_id, "packKey": pack_key }).to_string();
                    let _ = waiter.send(error.map_or(Ok(Some(made)), Err));
                }
            }
            BridgeEvent::Done { id, error } => {
                if let Some(waiter) = lock(&self.pending).remove(&id) {
                    let _ = waiter.send(error.map_or(Ok(None), Err));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines as the bridge prints them.
    #[test]
    fn bridge_output_is_understood() {
        let lines = [
            r#"{"event":"state","state":"idle","error":null}"#,
            r#"{"event":"qr","url":"sgnl://linkdevice?uuid=a&pub_key=b","ttlSecs":90}"#,
            r#"{"event":"me","id":"9d0652a3-dcc3-4d11-975f-74d61598733f","phone":"+351900000000","name":null}"#,
            r#"{"event":"contact","id":"9d0652a3-dcc3-4d11-975f-74d61598733f","name":"Maya","saved":true}"#,
            r#"{"event":"group","id":"g.00ff","name":"Crew"}"#,
            r#"{"event":"message","chat":"g.00ff","isGroup":true,"sender":"9d0652a3-dcc3-4d11-975f-74d61598733f","fromMe":false,"ts":1790000000000,"kind":"image","text":null,"mediaLabel":"Photo","quote":{"author":null,"text":"hi"}}"#,
            r#"{"event":"message","chat":"x","isGroup":false,"sender":"x","fromMe":true,"ts":1,"kind":"text","text":"hi","mediaLabel":null,"quote":null,"history":true,"delivery":"read"}"#,
            r#"{"event":"history","state":"importing","percent":40,"error":null}"#,
            r#"{"event":"receipt","ids":["1790000000000"],"delivery":"read"}"#,
            r#"{"event":"read","messages":[{"sender":"9d0652a3-dcc3-4d11-975f-74d61598733f","ts":1790000000000}]}"#,
            r#"{"event":"done","id":3,"error":null}"#,
            r#"{"event":"pack","id":4,"packId":"ab","packKey":"cd","error":null}"#,
            r#"{"event":"profile_key","id":"9d0652a3-dcc3-4d11-975f-74d61598733f"}"#,
            r#"{"event":"typing","chat":"g.00ff","isGroup":true,"sender":"9d0652a3-dcc3-4d11-975f-74d61598733f","active":true}"#,
            r#"{"event":"blocked","ids":["9d0652a3-dcc3-4d11-975f-74d61598733f"],"groups":["g.00ff"]}"#,
            r#"{"event":"responded","chat":"9d0652a3-dcc3-4d11-975f-74d61598733f","action":"accept"}"#,
            r#"{"event":"avatar","id":4,"picture":"profiles/AbC_-d","error":null}"#,
            r#"{"event":"avatar","id":5,"picture":null,"error":"Signal answered 429"}"#,
            r#"{"event":"reaction","chat":"x","sender":"y","targetAuthor":"x","targetTs":1,"emoji":"👍","remove":false,"history":true}"#,
            r#"{"event":"message","chat":"x","isGroup":false,"sender":"x","fromMe":false,"ts":1,"kind":"image","text":"hi","mediaLabel":"2 photos","quote":null,"attachments":[{"mime":"image/png","cdn":3,"cdnKey":"abc","key":"00","size":10,"kind":"image","fileName":null,"width":2162,"height":414},{"mime":"image/png","cdn":3,"cdnKey":"def","key":"00","size":10,"kind":"image","fileName":null,"width":0,"height":0}],"history":false,"delivery":null}"#,
        ];
        for line in lines {
            serde_json::from_str::<BridgeEvent>(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        }
    }

    #[test]
    fn attachments_get_names_the_system_understands() {
        assert_eq!(extension("video/mp4", None), "mp4");
        assert_eq!(extension("application/pdf", Some("Report.PDF")), "pdf");
        assert_eq!(extension("application/octet-stream", Some("no extension")), "bin");
        assert_eq!(safe_file_name("../../etc/passwd").as_deref(), Some("passwd"));
        assert_eq!(safe_file_name(".hidden").as_deref(), Some("hidden"));
        assert_eq!(safe_file_name("..").as_deref(), None);
    }
}
