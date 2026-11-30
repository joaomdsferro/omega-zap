//! Signal bridge for Omega Zap.
//!
//! Usage: `omega-zap-signal <database path>`. Commands arrive as JSON lines on
//! stdin, events leave as JSON lines on stdout. Closing stdin stops the bridge.

mod avatars;
mod history;
mod linking;
mod stickers;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::{AsyncReadExt, StreamExt, pin_mut};
use presage::Manager;
use presage::libsignal_service::attachment_cipher::decrypt_in_place;
use presage::libsignal_service::configuration::SignalServers;
use presage::libsignal_service::content::{Content, ContentBody, DataMessage, GroupContextV2};
use presage::libsignal_service::proto::{AttachmentPointer, BodyRange, EditMessage, Preview, body_range};
use presage::libsignal_service::proto::attachment_pointer::AttachmentIdentifier;
use presage::libsignal_service::proto::data_message::quote::QuotedAttachment;
use presage::libsignal_service::proto::data_message::{Delete, Quote as QuoteProto, Reaction};
use presage::libsignal_service::push_service::PushService;
use presage::libsignal_service::sender::AttachmentSpec;
use presage::libsignal_service::utils::parse_service_id_with_fallback;
use presage::libsignal_service::prelude::{ProfileKey, Uuid};
use presage::libsignal_service::proto::sync_message::{Blocked, Content as SyncContent, MessageRequestResponse, Sent, message_request_response, request};
use presage::libsignal_service::proto::{ReceiptMessage, SyncMessage, TypingMessage, receipt_message, sync_message, typing_message};
use presage::libsignal_service::prelude::{GroupMasterKey, GroupSecretParams};
use presage::libsignal_service::protocol::ServiceId;
use presage::libsignal_service::push_service::ServiceError;
use presage::manager::Registered;
use presage::model::identity::OnNewIdentity;
use presage::model::messages::Received;
use presage::store::{ContentExt, ContentsStore, StateStore, Thread};
use presage_store_sqlite::SqliteStore;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

type Signal = Manager<SqliteStore, Registered>;

const USER_AGENT: &str = concat!("omega-zap-signal/", env!("CARGO_PKG_VERSION"));
const GROUP_PREFIX: &str = "g.";
const SEND_TIMEOUT: Duration = Duration::from_secs(45);
const MEDIA_TIMEOUT: Duration = Duration::from_secs(120);
/// Uploading a file of up to 100 MB.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(540);
/// Stickers are square, this many pixels a side.
const STICKER_SIDE: u32 = 512;
const PROFILE_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_DELAY: Duration = Duration::from_secs(5);
const KEY_SYNC_ATTEMPTS: u32 = 5;
/// How long Signal's servers keep one linking code alive.
const QR_TTL_SECS: u64 = 90;
/// How long linking keeps replacing expired codes before it gives up.
const LINK_WINDOW: Duration = Duration::from_secs(10 * 60);

/// What the phone lists this computer as, unless the app names it.
fn device_name() -> String {
    std::env::var("OMEGA_ZAP_DEVICE_NAME").ok().filter(|n| !n.is_empty()).unwrap_or_else(|| "Omega Zap".into())
}

/// DataMessage flags that mark protocol traffic instead of a chat message.
const FLAG_END_SESSION: u32 = 1;
const FLAG_EXPIRATION_TIMER_UPDATE: u32 = 2;
const FLAG_PROFILE_KEY_UPDATE: u32 = 4;
const ATTACHMENT_FLAG_VOICE: u32 = 1;
const ATTACHMENT_FLAG_GIF: u32 = 8;
/// How far back the stored messages are offered to the app again when the
/// bridge starts, for any it missed while it was not listening.
const REPLAY_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Whether the account sends read receipts. Off until the phone's setting is
/// known, so nobody is told by mistake.
pub(crate) static READ_RECEIPTS: AtomicBool = AtomicBool::new(false);
/// Whether the account shows and sends typing, as the phone's "Typing
/// indicators" setting says. On, as in Signal, until the phone says otherwise.
static TYPING_INDICATORS: AtomicBool = AtomicBool::new(true);

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
#[serde(rename_all_fields = "camelCase")]
enum Command {
    Link,
    Send {
        id: u64,
        chat: String,
        text: String,
        ts: u64,
        quote: Option<SendQuote>,
        #[serde(default)]
        preview: Option<SendPreview>,
        /// Formatting over `text`, which comes without markers.
        #[serde(default)]
        ranges: Vec<SendRange>,
        /// The chat's disappearing-message timer, in seconds; 0 is off.
        #[serde(default)]
        expire: u32,
    },
    /// Uploads the file at `path` and sends it. Answered with `uploaded`.
    SendFile {
        id: u64,
        chat: String,
        path: PathBuf,
        mime: String,
        file_name: Option<String>,
        /// `image`, `video`, `audio` or `file`.
        kind: String,
        width: Option<u32>,
        height: Option<u32>,
        caption: Option<String>,
        quote: Option<SendQuote>,
        ts: u64,
        #[serde(default)]
        expire: u32,
    },
    /// Takes back one of our messages for everyone.
    Delete { id: u64, chat: String, target_ts: u64, ts: u64 },
    /// Changes what one of our texts says, for everyone. `target_ts` is
    /// when the message was first sent, however often it was edited since.
    Edit {
        id: u64,
        chat: String,
        target_ts: u64,
        text: String,
        #[serde(default)]
        ranges: Vec<SendRange>,
        /// The quote the message was sent with, which an edit has to repeat.
        quote: Option<SendQuote>,
        ts: u64,
    },
    /// Sets or removes our reaction on a message.
    React {
        id: u64,
        chat: String,
        target_author: String,
        target_ts: u64,
        emoji: String,
        remove: bool,
        ts: u64,
    },
    /// Marks messages read on our other devices and, when the account sends
    /// read receipts, tells the people who wrote them.
    /// `quiet` tells only our other devices: a message request or a blocked
    /// person isn't told we read them.
    Read {
        id: u64,
        messages: Vec<ReadRef>,
        ts: u64,
        #[serde(default)]
        quiet: bool,
    },
    /// Downloads an attachment and writes it, decrypted, to `path`.
    Media { id: u64, media: Media, path: PathBuf },
    /// Writes the picture of a chat, or our own, to `path` unless it is still
    /// the one the app `have`s. Answered with an `avatar` event.
    Avatar { id: u64, target: String, have: Option<String>, path: PathBuf },
    /// Tells the chat we started or stopped typing.
    Typing { id: u64, chat: String, active: bool, ts: u64 },
    /// Blocks or unblocks a person (an ACI) or a group (a chat id), by
    /// sending the phone the whole list as it now is.
    Block { id: u64, target: String, blocked: bool, ts: u64 },
    /// Answers a message request: `accept`, `delete`, `block` or
    /// `block_and_delete`, as our other devices are told.
    Respond { id: u64, chat: String, action: String, ts: u64 },
    /// Tells our other devices a view-once message (who sent it, when) was
    /// opened here, so it goes there too.
    ViewOnceOpen { id: u64, sender: String, target_ts: u64, ts: u64 },
    /// Sets a chat's disappearing-message timer, in seconds (0 turns it off).
    Timer { id: u64, chat: String, secs: u32, ts: u64 },
    /// Deletes stored messages of a chat that disappeared, named by when
    /// they were sent.
    Forget { id: u64, chat: String, timestamps: Vec<u64> },
    /// Puts a pack of stickers on Signal's CDN and, with `install`, on our
    /// other devices. Answered with `pack`.
    UploadPack { id: u64, title: String, author: String, stickers: Vec<stickers::PackSticker>, install: bool, ts: u64 },
    /// Installs a pack already on Signal on our other devices, or removes it.
    InstallPack { id: u64, pack_id: String, pack_key: String, install: bool, ts: u64 },
    /// Sends a sticker from a pack on Signal. Answered with `uploaded`.
    SendSticker {
        id: u64,
        chat: String,
        pack_id: String,
        pack_key: String,
        sticker_id: u32,
        emoji: Option<String>,
        path: PathBuf,
        mime: String,
        quote: Option<SendQuote>,
        ts: u64,
        #[serde(default)]
        expire: u32,
    },
}

/// Where an attachment lives, the key that decrypts it, and what it is.
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Media {
    mime: String,
    cdn: u32,
    cdn_key: String,
    /// Hex.
    key: String,
    size: u32,
    /// `image`, `gif`, `video`, `voice`, `audio`, `sticker` or `file`.
    #[serde(default)]
    kind: String,
    #[serde(default)]
    file_name: Option<String>,
    /// Pixels, when the sender said.
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
}

/// The card for a link in a message we send. Its picture, a JPEG, waits at `path`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendPreview {
    url: String,
    title: Option<String>,
    description: Option<String>,
    path: Option<PathBuf>,
    width: Option<u32>,
    height: Option<u32>,
}

/// A link card as Signal's apps send it. A picture that fails to upload
/// leaves the card without one.
async fn link_preview(manager: &mut Signal, preview: SendPreview, ts: u64) -> Preview {
    let mut image = None;
    if let Some(bytes) = match &preview.path {
        Some(path) => tokio::fs::read(path).await.ok(),
        None => None,
    } {
        let spec = AttachmentSpec {
            content_type: "image/jpeg".into(),
            length: bytes.len(),
            width: preview.width,
            height: preview.height,
            ..Default::default()
        };
        match tokio::time::timeout(SEND_TIMEOUT, manager.upload_attachments(vec![(spec, bytes)])).await {
            Ok(Ok(mut uploaded)) => image = uploaded.pop().and_then(Result::ok),
            Ok(Err(e)) => eprintln!("the link picture was not uploaded: {e}"),
            Err(_) => eprintln!("the link picture took too long to upload"),
        }
    }
    Preview {
        url: Some(preview.url),
        title: preview.title,
        description: preview.description,
        image,
        date: Some(ts),
    }
}

/// The message a reply quotes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendQuote {
    ts: u64,
    author: String,
    /// The quoted message's text, or its caption when it has files.
    text: String,
    /// The quoted message's files, which Signal shows as "Photo", "Video"…
    /// beside the caption.
    #[serde(default)]
    attachments: Vec<QuotedFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotedFile {
    mime: String,
    file_name: Option<String>,
}

impl SendQuote {
    fn into_proto(self) -> QuoteProto {
        QuoteProto {
            id: Some(self.ts),
            author_aci: Some(self.author),
            text: Some(self.text).filter(|text| !text.is_empty()),
            attachments: self
                .attachments
                .into_iter()
                .map(|file| QuotedAttachment { content_type: Some(file.mime), file_name: file.file_name, thumbnail: None })
                .collect(),
            ..Default::default()
        }
    }
}

/// What a quote shows: the quoted text, or what the quoted message's files
/// are ("Photo", "Photo: caption"), from their types and names.
fn quote_text(text: Option<String>, files: &[(&str, Option<String>)]) -> String {
    let kinds: Vec<_> = files.iter().map(|(mime, name)| (attachment_kind(mime, false, false), name.clone())).collect();
    match summarize(text, &kinds) {
        Some(("voice", _, _)) => "Voice message".into(),
        Some((_, Some(text), Some(label))) => format!("{label}: {text}"),
        Some((_, None, Some(label))) => label,
        Some((_, Some(text), None)) => text,
        _ => "Message".into(),
    }
}

/// A message as read receipts name it: who wrote it and when.
#[derive(Serialize, Deserialize)]
struct ReadRef {
    sender: String,
    ts: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Quote {
    author: Option<String>,
    /// When the quoted message was sent, which names it with its author.
    ts: Option<u64>,
    text: String,
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case", rename_all_fields = "camelCase")]
enum Event {
    /// `idle` (not linked), `qr_expired`, `connecting`, `connected`, `logged_out`
    /// or `error`.
    State { state: &'static str, error: Option<String> },
    /// A linking code, and how long the phone has to finish linking with it.
    Qr { url: String, ttl_secs: u64 },
    Me { id: String, phone: String, name: Option<String> },
    /// `saved` names come from the phone's contact list, the others from profiles.
    Contact { id: String, name: String, saved: bool },
    /// `members` are ACIs.
    /// A group as it stands now, sent again whenever its revision moves.
    /// The imported history names groups only, without `details`.
    Group {
        id: String,
        name: String,
        members: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        details: Option<GroupDetails>,
    },
    /// What someone changed in a group, each change a line in the chat.
    GroupChange { chat: String, editor: Option<String>, ts: u64, changes: Vec<GroupNote>, history: bool },
    Message {
        chat: String,
        is_group: bool,
        sender: String,
        from_me: bool,
        ts: u64,
        kind: &'static str,
        text: Option<String>,
        media_label: Option<String>,
        quote: Option<Quote>,
        /// In the order the sender attached them.
        attachments: Vec<Media>,
        /// From the imported history or the stored messages, not the live
        /// stream.
        history: bool,
        /// How far one of our own messages got, when the history says.
        delivery: Option<&'static str>,
        /// Seconds it lasts once seen (sent, for ours), in a chat with
        /// disappearing messages.
        expires_in: Option<u32>,
        /// When its countdown started, when the history says.
        expire_start: Option<u64>,
        /// Its photo or video can be opened once, then it goes.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        view_once: bool,
    },
    /// The disappearing-message timer of a chat, in seconds (0 is off).
    /// `note` is a change someone made, shown in the conversation; without it,
    /// it only says what the timer is.
    Timer { chat: String, is_group: bool, sender: String, from_me: bool, ts: u64, secs: u32, note: bool, history: bool },
    /// Someone took back a message they sent.
    Delete { chat: String, sender: String, target_ts: u64, history: bool },
    /// Someone changed what a message they sent says. `target_ts` names the
    /// message as first sent, `ts` is when it was edited.
    Edit { chat: String, sender: String, target_ts: u64, ts: u64, text: Option<String>, history: bool },
    Reaction {
        chat: String,
        sender: String,
        target_author: String,
        target_ts: u64,
        emoji: String,
        remove: bool,
        history: bool,
    },
    /// Progress of the history import: `waiting` for the phone's upload,
    /// `importing`, `done` or `failed`.
    History { state: &'static str, percent: Option<u32>, error: Option<String> },
    /// `sender` is who got or read them, so a group's are counted per person.
    Receipt { ids: Vec<String>, delivery: &'static str, sender: String },
    /// Messages that were read on another of our devices.
    Read { messages: Vec<ReadRef> },
    /// Someone started or stopped typing. Signal's apps forget a start after
    /// 15 seconds unless it is said again.
    Typing { chat: String, is_group: bool, sender: String, active: bool },
    /// Who the account blocks, as the phone listed them: people by ACI and
    /// the groups this computer knows, by chat id.
    Blocked { ids: Vec<String>, groups: Vec<String> },
    /// A view-once message, named by who sent it and when, was opened on
    /// another of our devices.
    ViewOnceOpened { sender: String, ts: u64 },
    /// A message request was answered on another device: `accept`, `delete`,
    /// `block`, `block_and_delete` or `spam`.
    Responded { chat: String, action: &'static str },
    /// Someone's profile key arrived, so their picture can be fetched now.
    ProfileKey { id: String },
    /// A phone-number identity (PNI) and an account (ACI) are the same
    /// person: a chat started by number is filed under the PNI until then.
    Alias { pni: String, aci: String },
    /// The answer to an `avatar` command: the id of the current picture.
    Avatar { id: u64, picture: Option<String>, error: Option<String> },
    /// The answer to `send_file`: where the file now is.
    Uploaded { id: u64, media: Option<Media>, error: Option<String> },
    /// The answer to `upload_pack`: the new pack's id and key, hex.
    Pack { id: u64, pack_id: Option<String>, pack_key: Option<String>, error: Option<String> },
    /// The answer to any other command that carried this `id`.
    Done { id: u64, error: Option<String> },
}

fn emit(event: Event) {
    let Ok(line) = serde_json::to_string(&event) else { return };
    let mut out = std::io::stdout().lock();
    // A closed pipe means the app is gone.
    if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
        std::process::exit(0);
    }
}

fn state(state: &'static str, error: Option<String>) {
    emit(Event::State { state, error });
}

/// The id a group goes by in typing messages, derived from its master key.
fn group_id(key: [u8; 32]) -> [u8; 32] {
    GroupSecretParams::derive_from_master_key(GroupMasterKey::new(key)).get_group_identifier()
}

fn chat_id(thread: &Thread) -> String {
    match thread {
        Thread::Contact(id) => id.raw_uuid().to_string(),
        Thread::Group(key) => format!("{GROUP_PREFIX}{}", hex::encode(key)),
    }
}

/// The chat a message belongs in. A message we sent from another device
/// can name its recipient only in the delivery list, and presage then files
/// it under the sender, us, as if it were a note to self.
fn thread_of(content: &Content) -> Option<Thread> {
    let thread = Thread::try_from(content).ok()?;
    let ContentBody::SynchronizeMessage(SyncMessage { content: Some(SyncContent::Sent(sent)), .. }) = &content.body
    else {
        return Some(thread);
    };
    if matches!(thread, Thread::Group(_)) || sent.parse_destination_service_id().is_some() {
        return Some(thread);
    }
    let [only] = sent.unidentified_status.as_slice() else { return None };
    let id = parse_service_id_with_fallback(
        only.destination_service_id_binary.as_deref(),
        only.destination_service_id.as_deref(),
    )?;
    Some(Thread::Contact(id))
}

/// What a group is besides its name and members.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GroupDetails {
    admins: Vec<String>,
    description: Option<String>,
    /// Invited and not joined yet (ACIs, or PNIs for a phone number).
    invited: Vec<String>,
    /// Asked to join through the link, waiting for an admin.
    requesting: Vec<String>,
    /// Only admins can change the name, picture, description and timer.
    locked: bool,
    /// Only admins can add people.
    add_locked: bool,
    /// The disappearing-message timer, in seconds; 0 is off.
    timer: u32,
}

/// One change to a group: what it was (`added`, `title`, …), who it was
/// done to, when that isn't whoever made it, and what it became.
#[derive(Serialize)]
struct GroupNote {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    who: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
}

/// A look over part of a message's text, as Signal sends it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Look {
    Bold,
    Italic,
    Strike,
    Mono,
    /// Hidden until tapped; the app writes it as `||text||`.
    Spoiler,
}

impl Look {
    /// From the number the protocol gives each style.
    pub(crate) fn from_style(style: i32) -> Option<Look> {
        match style {
            1 => Some(Look::Bold),
            2 => Some(Look::Italic),
            3 => Some(Look::Spoiler),
            4 => Some(Look::Strike),
            5 => Some(Look::Mono),
            _ => None,
        }
    }
}

/// The looks of a live message's text: (start, length, look), in UTF-16 units.
fn looks(ranges: &[BodyRange]) -> Vec<(u32, u32, Look)> {
    ranges
        .iter()
        .filter_map(|range| match range.associated_value {
            Some(body_range::AssociatedValue::Style(style)) => {
                Some((range.start?, range.length?, Look::from_style(style)?))
            }
            _ => None,
        })
        .collect()
}

/// Who a live message mentions, in the order the mentions appear.
fn mentions(ranges: &[BodyRange]) -> Vec<String> {
    let mut found: Vec<(u32, String)> = ranges
        .iter()
        .filter_map(|range| {
            let aci = match &range.associated_value {
                Some(body_range::AssociatedValue::MentionAci(aci)) => aci.clone(),
                Some(body_range::AssociatedValue::MentionAciBinary(bytes)) => Uuid::from_slice(bytes).ok()?.to_string(),
                _ => return None,
            };
            Some((range.start?, aci))
        })
        .collect();
    found.sort_by_key(|(start, _)| *start);
    found.into_iter().map(|(_, aci)| aci).collect()
}

/// Signal writes each mention as U+FFFC and names the person in a range;
/// the app gets "@<ACI>" there, which it turns into the person's name.
pub(crate) fn with_mentions(text: &str, acis: &[String]) -> String {
    if acis.is_empty() {
        return text.to_string();
    }
    let mut acis = acis.iter();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match (c == '\u{fffc}').then(|| acis.next()).flatten() {
            Some(aci) => {
                out.push('@');
                out.push_str(aci);
            }
            None => out.push(c),
        }
    }
    out
}

/// Signal's looks written into the text with WhatsApp's markers, which is
/// how the app keeps and shows formatting.
pub(crate) fn with_markers(text: &str, looks: &[(u32, u32, Look)]) -> String {
    if looks.is_empty() {
        return text.to_string();
    }
    // UTF-16 offsets to char positions.
    let mut unit_to_char = Vec::with_capacity(text.len() + 1);
    let chars: Vec<char> = text.chars().collect();
    for (index, c) in chars.iter().enumerate() {
        for _ in 0..c.len_utf16() {
            unit_to_char.push(index);
        }
    }
    unit_to_char.push(chars.len());
    let at = |unit: u32| unit_to_char.get(unit as usize).copied().unwrap_or(chars.len());
    // (opens at, closes at, marker), trimmed: a marker beside a space doesn't count.
    let mut spans: Vec<(usize, usize, &str)> = looks
        .iter()
        .filter_map(|&(start, length, look)| {
            let (mut from, mut to) = (at(start), at(start.saturating_add(length)));
            while from < to && chars[from].is_whitespace() {
                from += 1;
            }
            while to > from && chars[to - 1].is_whitespace() {
                to -= 1;
            }
            let marker = match look {
                Look::Bold => "*",
                Look::Italic => "_",
                Look::Strike => "~",
                Look::Spoiler => "||",
                Look::Mono if chars[from..to].contains(&'\n') => "```",
                Look::Mono => "`",
            };
            (from < to).then_some((from, to, marker))
        })
        .collect();
    // Outer ones first, so they open before and close after the ones inside.
    spans.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut out = String::with_capacity(text.len() + spans.len() * 2);
    for (index, c) in chars.iter().enumerate().chain(std::iter::once((chars.len(), &'\0'))) {
        for span in spans.iter().rev().filter(|s| s.1 == index) {
            out.push_str(span.2);
        }
        for span in spans.iter().filter(|s| s.0 == index) {
            out.push_str(span.2);
        }
        if index < chars.len() {
            out.push(*c);
        }
    }
    out
}

/// What the app sends: a look over part of the text, with markers taken out.
#[derive(Deserialize)]
struct SendRange {
    start: u32,
    length: u32,
    #[serde(default)]
    style: String,
    /// The ACI of whoever the range (a U+FFFC) mentions, instead of a style.
    #[serde(default)]
    mention: Option<String>,
}

fn body_ranges(ranges: Vec<SendRange>) -> Vec<BodyRange> {
    ranges
        .into_iter()
        .filter_map(|range| {
            if let Some(aci) = range.mention {
                return Some(BodyRange {
                    start: Some(range.start),
                    length: Some(range.length),
                    associated_value: Some(body_range::AssociatedValue::MentionAci(aci)),
                });
            }
            let style = match range.style.as_str() {
                "bold" => body_range::Style::Bold,
                "italic" => body_range::Style::Italic,
                "strikethrough" => body_range::Style::Strikethrough,
                "monospace" => body_range::Style::Monospace,
                "spoiler" => body_range::Style::Spoiler,
                _ => return None,
            };
            Some(BodyRange {
                start: Some(range.start),
                length: Some(range.length),
                associated_value: Some(body_range::AssociatedValue::Style(style as i32)),
            })
        })
        .collect()
}

fn non_empty(text: &Option<String>) -> Option<String> {
    text.as_ref().filter(|t| !t.trim().is_empty()).cloned()
}

/// A UUID that a message names as a string or, from newer clients, as bytes.
fn aci(text: &Option<String>, binary: &Option<Vec<u8>>) -> Option<String> {
    text.clone()
        .or_else(|| Some(Uuid::from_slice(binary.as_deref()?).ok()?.to_string()))
}

/// What an attachment is, as the chat view draws it.
fn attachment_kind(mime: &str, voice: bool, gif: bool) -> &'static str {
    match mime.split('/').next().unwrap_or("") {
        _ if gif || mime == "image/gif" => "gif",
        "image" => "image",
        "audio" if voice => "voice",
        "audio" => "audio",
        "video" => "video",
        _ => "file",
    }
}

/// Kind, text and media label for a message, from the kind and file name of
/// each attachment.
fn summarize(
    text: Option<String>,
    attachments: &[(&'static str, Option<String>)],
) -> Option<(&'static str, Option<String>, Option<String>)> {
    let Some((kind, file_name)) = attachments.first() else {
        return text.map(|text| ("text", Some(text), None));
    };
    let photos = attachments.iter().filter(|(kind, _)| *kind == "image").count();
    Some(match *kind {
        _ if photos > 1 && photos == attachments.len() => ("image", text, Some(format!("{photos} photos"))),
        _ if attachments.len() > 1 => ("media", text, Some("Album".into())),
        "image" => ("image", text, Some("Photo".into())),
        "voice" => ("voice", text, None),
        "gif" => ("media", text, Some("GIF".into())),
        "video" => ("media", text, Some("Video".into())),
        "audio" => ("media", text, Some("Audio".into())),
        "sticker" => ("media", text, Some("Sticker".into())),
        _ => ("media", text, Some(file_name.clone().unwrap_or_else(|| "Document".into()))),
    })
}

/// A message's attachments with their kinds; a sticker counts as one.
fn pointers(message: &DataMessage) -> Vec<(&AttachmentPointer, &'static str)> {
    if let Some(sticker) = message.sticker.as_ref().and_then(|s| s.data.as_ref()) {
        return vec![(sticker, "sticker")];
    }
    message
        .attachments
        .iter()
        .map(|a| {
            let flags = a.flags.unwrap_or(0);
            let mime = a.content_type.as_deref().unwrap_or("");
            (a, attachment_kind(mime, flags & ATTACHMENT_FLAG_VOICE != 0, flags & ATTACHMENT_FLAG_GIF != 0))
        })
        .collect()
}

/// What the chat view shows for a message: kind, text and a media label.
fn describe(message: &DataMessage) -> Option<(&'static str, Option<String>, Option<String>)> {
    let protocol_flags = FLAG_END_SESSION | FLAG_EXPIRATION_TIMER_UPDATE | FLAG_PROFILE_KEY_UPDATE;
    if message.flags.unwrap_or(0) & protocol_flags != 0
        || message.delete.is_some()
    {
        return None;
    }
    if message.sticker.is_some() && message.sticker.as_ref().and_then(|s| s.data.as_ref()).is_none() {
        return Some(("media", non_empty(&message.body), Some("Sticker".into())));
    }
    let kinds: Vec<_> = pointers(message)
        .into_iter()
        .map(|(pointer, kind)| (kind, pointer.file_name.clone()))
        .collect();
    summarize(non_empty(&message.body), &kinds)
}

fn media_of(attachment: &AttachmentPointer, kind: &'static str) -> Option<Media> {
    let cdn_key = match attachment.attachment_identifier.as_ref()? {
        AttachmentIdentifier::CdnKey(key) => key.clone(),
        AttachmentIdentifier::CdnId(id) => id.to_string(),
    };
    Some(Media {
        mime: attachment.content_type.clone().unwrap_or_default(),
        cdn: attachment.cdn_number.unwrap_or(0),
        cdn_key,
        key: hex::encode(attachment.key.as_ref()?),
        size: attachment.size.unwrap_or(0),
        kind: kind.into(),
        file_name: attachment.file_name.clone().filter(|n| !n.trim().is_empty()),
        width: attachment.width.unwrap_or(0),
        height: attachment.height.unwrap_or(0),
    })
}

/// Downloads an attachment and decrypts it. The cipher authenticates the
/// file with the key from the message, so a tampered download is rejected.
async fn fetch_media(media: Media, path: PathBuf) -> Result<(), String> {
    let key: [u8; 64] = hex::decode(&media.key)
        .ok()
        .and_then(|k| k.try_into().ok())
        .ok_or("The attachment key is not valid.")?;
    let pointer = AttachmentPointer {
        cdn_number: Some(media.cdn),
        attachment_identifier: Some(AttachmentIdentifier::CdnKey(media.cdn_key)),
        ..Default::default()
    };
    let fetching = async {
        let mut service = PushService::new(SignalServers::Production, None, USER_AGENT);
        let mut bytes = Vec::new();
        let mut download = service.get_attachment(&pointer).await.map_err(|e| e.to_string())?;
        download.stream.read_to_end(&mut bytes).await.map_err(|e| e.to_string())?;
        decrypt_in_place(key, &mut bytes).map_err(|e| e.to_string())?;
        if media.size > 0 {
            bytes.truncate(media.size as usize);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, bytes).map_err(|e| e.to_string())
    };
    tokio::time::timeout(MEDIA_TIMEOUT, fetching)
        .await
        .map_err(|_| "Signal did not answer in time.".to_string())?
}

struct Receiver {
    manager: Signal,
    me: Uuid,
    /// Replaying stored messages: what they report was already seen.
    history: bool,
    named: HashSet<Uuid>,
    /// Groups told to the app, at the revision they were told at.
    groups: HashMap<[u8; 32], u32>,
    /// Group master keys by the group id typing messages name groups with.
    group_ids: HashMap<[u8; 32], [u8; 32]>,
    /// The blocked list as the phone last sent it, kept whole (groups this
    /// computer doesn't know included) so a change from here keeps the rest.
    blocklist: Rc<RefCell<Option<Blocked>>>,
    /// Senders whose profile key was looked at in this session.
    keyed: HashSet<Uuid>,
    /// PNIs already reported as belonging to an account.
    aliased: HashSet<Uuid>,
}

impl Receiver {
    async fn announce_contacts(&mut self) {
        let Ok(contacts) = self.manager.store().contacts().await else { return };
        for contact in contacts.flatten().filter(|c| !c.name.trim().is_empty()) {
            self.named.insert(contact.uuid);
            emit(Event::Contact { id: contact.uuid.to_string(), name: contact.name, saved: true });
        }
    }

    async fn announce_groups(&mut self) {
        let Ok(groups) = self.manager.store().groups().await else { return };
        let mut keys = Vec::new();
        for (key, group) in groups.flatten() {
            keys.extend(group.members.iter().map(|m| (Uuid::from(m.aci), m.profile_key)));
            self.tell_group(key, group);
        }
        self.fill_keys(keys).await;
    }

    /// Tells the app how a group stands.
    fn tell_group(&mut self, key: [u8; 32], group: presage::model::groups::Group) {
        use presage::libsignal_service::groups_v2::{AccessRequired, Role};
        self.groups.insert(key, group.revision);
        self.group_ids.insert(group_id(key), key);
        let admins_only = |access: Option<AccessRequired>| access == Some(AccessRequired::Administrator);
        let access = group.access_control.as_ref();
        let details = GroupDetails {
            admins: group.members.iter().filter(|m| m.role == Role::Administrator).map(|m| Uuid::from(m.aci).to_string()).collect(),
            description: group.description.clone().filter(|d| !d.trim().is_empty()),
            invited: group.pending_members.iter().map(|m| m.uuid.to_string()).collect(),
            requesting: group.requesting_members.iter().map(|m| Uuid::from(m.aci).to_string()).collect(),
            locked: admins_only(access.map(|a| a.attributes)),
            add_locked: admins_only(access.map(|a| a.members)),
            timer: group.disappearing_messages_timer.as_ref().map_or(0, |t| t.duration),
        };
        emit(Event::Group {
            id: chat_id(&Thread::Group(key)),
            members: group.members.iter().map(|m| Uuid::from(m.aci).to_string()).collect(),
            details: Some(details),
            name: group.title,
        });
    }

    /// Tells the app a group again when a message names a newer revision
    /// than it was told, which presage has fetched by now.
    async fn refresh_group(&mut self, key: [u8; 32], revision: u32) {
        if self.groups.get(&key).is_some_and(|told| *told >= revision) {
            return;
        }
        if let Ok(Some(group)) = self.manager.store().group(key).await
            && group.revision >= revision
        {
            self.tell_group(key, group);
        }
    }

    /// The changes a group update carries, as lines for the chat. A timer
    /// change goes as the timer line one-to-one chats get.
    fn group_change(&self, key: [u8; 32], bytes: &[u8], ts: u64) {
        use presage::libsignal_service::groups_v2::{AccessRequired, GroupChange, GroupOperations, Role};
        use presage::libsignal_service::prelude::ProtobufMessage;
        let Ok(proto) = presage::libsignal_service::proto::GroupChange::decode(bytes) else { return };
        let operations = GroupOperations::new(GroupSecretParams::derive_from_master_key(GroupMasterKey::new(key)));
        let Ok(decoded) = operations.decrypt_group_change(proto) else { return };
        let chat = chat_id(&Thread::Group(key));
        let editor = Uuid::from(decoded.editor);
        let by = |id: Uuid| if id == editor { None } else { Some(id.to_string()) };
        let access = |a: AccessRequired| match a {
            AccessRequired::Administrator => "admins",
            AccessRequired::Unsatisfiable => "off",
            _ => "members",
        };
        let note = |kind: &'static str, who: Option<String>, value: Option<String>| GroupNote { kind, who, value };
        let mut notes = Vec::new();
        for change in decoded.changes {
            notes.push(match change {
                GroupChange::NewMember(m) => match by(m.aci.into()) {
                    None => note("joined", None, None),
                    who => note("added", who, None),
                },
                GroupChange::DeleteMember(aci) => match by(aci.into()) {
                    None => note("left", None, None),
                    who => note("removed", who, None),
                },
                GroupChange::ModifyMemberRole { aci, role } => {
                    note(if role == Role::Administrator { "promoted" } else { "demoted" }, Some(Uuid::from(aci).to_string()), None)
                }
                GroupChange::NewPendingMember(m) => note("invited", Some(m.address.raw_uuid().to_string()), None),
                GroupChange::DeletePendingMember(id) => match by(id.raw_uuid()) {
                    None => note("declined", None, None),
                    who => note("uninvited", who, None),
                },
                GroupChange::PromotePendingMember { address, .. } => note("accepted", by(address.raw_uuid()), None),
                GroupChange::Title(title) => note("title", None, Some(title)),
                GroupChange::Avatar(avatar) => note("avatar", None, Some(if avatar.is_empty() { "removed" } else { "changed" }.into())),
                GroupChange::Description(text) => note("description", None, text.filter(|t| !t.trim().is_empty())),
                GroupChange::Timer(timer) => {
                    emit(Event::Timer {
                        chat: chat.clone(),
                        is_group: true,
                        sender: editor.to_string(),
                        from_me: editor == self.me,
                        ts,
                        secs: timer.map_or(0, |t| t.duration),
                        note: true,
                        history: self.history,
                    });
                    continue;
                }
                GroupChange::AttributeAccess(a) => note("edit_access", None, Some(access(a).into())),
                GroupChange::MemberAccess(a) => note("add_access", None, Some(access(a).into())),
                GroupChange::InviteLinkAccess(a) => note(
                    "link",
                    None,
                    Some(
                        match a {
                            AccessRequired::Any => "on",
                            AccessRequired::Administrator => "approval",
                            _ => "off",
                        }
                        .into(),
                    ),
                ),
                GroupChange::NewRequestingMember(m) => note("requested", Some(Uuid::from(m.aci).to_string()), None),
                GroupChange::DeleteRequestingMember(aci) => match by(aci.into()) {
                    None => note("request_cancelled", None, None),
                    who => note("request_denied", who, None),
                },
                GroupChange::PromoteRequestingMember { aci, .. } => note("approved", Some(Uuid::from(aci).to_string()), None),
                GroupChange::AnnouncementOnly(on) => note("announcements", None, Some(if on { "on" } else { "off" }.into())),
                GroupChange::TerminateGroup => note("ended", None, None),
                _ => continue,
            });
        }
        if !notes.is_empty() {
            emit(Event::GroupChange { chat, editor: Some(editor.to_string()), ts, changes: notes, history: self.history });
        }
    }

    /// Keeps the profile keys a group lists for its members, for the people
    /// who have not sent theirs in a message.
    async fn fill_keys(&self, keys: Vec<(Uuid, ProfileKey)>) {
        let mut store = self.manager.store().clone();
        for (uuid, key) in keys {
            if let Ok(None) = store.profile_key(&ServiceId::Aci(uuid.into())).await {
                let _ = store.upsert_profile_key(&uuid, key).await;
            }
        }
    }

    /// Keeps the profile key a message came with. presage does too, but only
    /// after a network round trip, and the app is told right away.
    async fn learn_key(&mut self, sender: &ServiceId, key: Option<&[u8]>) {
        let uuid = sender.raw_uuid();
        let Some(key) = key.and_then(|k| <[u8; 32]>::try_from(k).ok()).map(ProfileKey::create) else {
            return;
        };
        if !self.keyed.insert(uuid) {
            return;
        }
        let mut store = self.manager.store().clone();
        if !matches!(store.profile_key(sender).await, Ok(Some(known)) if known.bytes == key.bytes) {
            let _ = store.upsert_profile_key(&uuid, key).await;
        }
        emit(Event::ProfileKey { id: uuid.to_string() });
    }

    async fn announce_group(&mut self, key: [u8; 32]) {
        if self.groups.contains_key(&key) {
            return;
        }
        if let Ok(Some(group)) = self.manager.store().group(key).await {
            let keys = group.members.iter().map(|m| (Uuid::from(m.aci), m.profile_key)).collect();
            self.tell_group(key, group);
            self.fill_keys(keys).await;
        }
    }

    /// Finds a name for someone who is not in the phone's contact list.
    async fn announce_sender(&mut self, sender: &ServiceId, profile_key: Option<&[u8]>) {
        let uuid = sender.raw_uuid();
        if uuid == self.me || !self.named.insert(uuid) {
            return;
        }
        if let Ok(Some(contact)) = self.manager.store().contact_by_id(sender).await
            && !contact.name.trim().is_empty()
        {
            return emit(Event::Contact { id: uuid.to_string(), name: contact.name, saved: true });
        }
        let Some(key) = profile_key.and_then(|k| <[u8; 32]>::try_from(k).ok()) else {
            // Try again when a message brings the profile key.
            self.named.remove(&uuid);
            return;
        };
        let lookup = self.manager.retrieve_profile_by_uuid(uuid, ProfileKey::create(key));
        if let Ok(Ok(profile)) = tokio::time::timeout(PROFILE_TIMEOUT, lookup).await
            && let Some(name) = profile.name.map(|n| n.to_string()).filter(|n| !n.trim().is_empty())
        {
            emit(Event::Contact { id: uuid.to_string(), name, saved: false });
        }
    }

    /// Our own profile name, once the connection can fetch it.
    async fn announce_me(&mut self) {
        let lookup = self.manager.retrieve_profile();
        if let Ok(Ok(profile)) = tokio::time::timeout(PROFILE_TIMEOUT, lookup).await {
            emit(Event::Me {
                id: self.me.to_string(),
                phone: self.manager.registration_data().phone_number.to_string(),
                name: profile.name.map(|n| n.to_string()).filter(|n| !n.trim().is_empty()),
            });
        }
    }

    async fn data_message(&mut self, thread: &Thread, sender: ServiceId, from_me: bool, ts: u64, message: &DataMessage) {
        if let (Thread::Group(key), Some(context)) = (thread, &message.group_v2) {
            if let Some(change) = &context.group_change {
                self.group_change(*key, change, ts);
            }
            self.refresh_group(*key, context.revision.unwrap_or(0)).await;
        }
        if let Some(reaction) = &message.reaction {
            let (Some(target_author), Some(target_ts), Some(emoji)) = (
                aci(&reaction.target_author_aci, &reaction.target_author_aci_binary),
                reaction.target_sent_timestamp,
                reaction.emoji.clone(),
            ) else {
                return;
            };
            return emit(Event::Reaction {
                chat: chat_id(thread),
                sender: sender.raw_uuid().to_string(),
                target_author,
                target_ts,
                emoji,
                remove: reaction.remove.unwrap_or(false),
                history: self.history,
            });
        }
        if let Some(target_ts) = message.delete.as_ref().and_then(|d| d.target_sent_timestamp) {
            return emit(Event::Delete {
                chat: chat_id(thread),
                sender: sender.raw_uuid().to_string(),
                target_ts,
                history: self.history,
            });
        }
        if message.flags.unwrap_or(0) & FLAG_EXPIRATION_TIMER_UPDATE != 0 {
            return emit(Event::Timer {
                chat: chat_id(thread),
                is_group: matches!(thread, Thread::Group(_)),
                sender: sender.raw_uuid().to_string(),
                from_me,
                ts,
                secs: message.expire_timer.unwrap_or(0),
                note: true,
                history: self.history,
            });
        }
        let Some((kind, text, media_label)) = describe(message) else { return };
        let text = text.map(|text| with_mentions(&with_markers(&text, &looks(&message.body_ranges)), &mentions(&message.body_ranges)));
        if let Thread::Group(key) = thread {
            self.announce_group(*key).await;
        }
        // A replay must not wait on profile lookups before the live stream.
        if !from_me && !self.history {
            self.announce_sender(&sender, message.profile_key.as_deref()).await;
        }
        let quote = message.quote.as_ref().map(|q| Quote {
            author: aci(&q.author_aci, &q.author_aci_binary),
            ts: q.id,
            text: quote_text(
                non_empty(&q.text),
                &q.attachments.iter().map(|a| (a.content_type.as_deref().unwrap_or(""), a.file_name.clone())).collect::<Vec<_>>(),
            ),
        });
        emit(Event::Message {
            chat: chat_id(thread),
            is_group: matches!(thread, Thread::Group(_)),
            sender: sender.raw_uuid().to_string(),
            from_me,
            ts,
            kind,
            text,
            media_label,
            quote,
            attachments: pointers(message).into_iter().filter_map(|(a, kind)| media_of(a, kind)).collect(),
            history: self.history,
            delivery: None,
            expires_in: message.expire_timer.filter(|secs| *secs > 0),
            expire_start: None,
            view_once: message.is_view_once == Some(true),
        });
        // After the message, so the chat it belongs to exists by then.
        if !from_me && !self.history {
            self.learn_key(&sender, message.profile_key.as_deref()).await;
        }
    }

    /// An edit: the message as first sent, and what it says now. Edits
    /// carry only the new text; anything else in them is ignored.
    fn edit_message(&self, thread: &Thread, sender: ServiceId, edit: &EditMessage) {
        let (Some(target_ts), Some(message)) = (edit.target_sent_timestamp, edit.data_message.as_ref()) else {
            return;
        };
        if message.reaction.is_some() || message.delete.is_some() {
            return;
        }
        let Some(ts) = message.timestamp else { return };
        let text = non_empty(&message.body)
            .map(|text| with_mentions(&with_markers(&text, &looks(&message.body_ranges)), &mentions(&message.body_ranges)));
        emit(Event::Edit {
            chat: chat_id(thread),
            sender: sender.raw_uuid().to_string(),
            target_ts,
            ts,
            text,
            history: self.history,
        });
    }

    /// What our other devices report: the read receipt setting, and what was
    /// read there.
    fn synced(&self, sync: &SyncMessage) {
        if let Some(SyncContent::Configuration(configuration)) = &sync.content {
            if let Some(on) = configuration.read_receipts {
                READ_RECEIPTS.store(on, Ordering::Relaxed);
            }
            if let Some(on) = configuration.typing_indicators {
                TYPING_INDICATORS.store(on, Ordering::Relaxed);
            }
        }
        if let Some(SyncContent::ViewOnceOpen(open)) = &sync.content
            && let (Some(sender), Some(ts)) = (aci(&open.sender_aci, &open.sender_aci_binary), open.timestamp)
        {
            emit(Event::ViewOnceOpened { sender, ts });
        }
        if let Some(SyncContent::Blocked(blocked)) = &sync.content {
            let mut ids: Vec<String> = blocked.acis.clone();
            ids.extend(blocked.acis_binary.iter().filter_map(|b| Some(Uuid::from_slice(b).ok()?.to_string())));
            let groups = blocked
                .group_ids
                .iter()
                .filter_map(|id| <[u8; 32]>::try_from(id.as_slice()).ok())
                .filter_map(|id| self.group_ids.get(&id))
                .map(|key| chat_id(&Thread::Group(*key)))
                .collect();
            *self.blocklist.borrow_mut() = Some(blocked.clone());
            emit(Event::Blocked { ids, groups });
        }
        if let Some(SyncContent::MessageRequestResponse(response)) = &sync.content
            && let Some(chat) = self.request_chat(response)
        {
            use message_request_response::Type;
            let action = match response.r#type() {
                Type::Accept => "accept",
                Type::Delete => "delete",
                Type::Block => "block",
                Type::BlockAndDelete => "block_and_delete",
                Type::Spam | Type::BlockAndSpam => "spam",
                Type::Unknown => return,
            };
            emit(Event::Responded { chat, action });
        }
        let messages: Vec<ReadRef> = sync
            .read
            .iter()
            .filter_map(|read| {
                let sender = read.sender_aci.clone().or_else(|| {
                    Some(Uuid::from_slice(read.sender_aci_binary.as_deref()?).ok()?.to_string())
                })?;
                Some(ReadRef { sender, ts: read.timestamp? })
            })
            .collect();
        if !messages.is_empty() {
            emit(Event::Read { messages });
        }
    }

    /// The chat a message request answer is about.
    fn request_chat(&self, response: &MessageRequestResponse) -> Option<String> {
        if let Some(id) = response.group_id.as_deref() {
            let key = self.group_ids.get(&<[u8; 32]>::try_from(id).ok()?)?;
            return Some(chat_id(&Thread::Group(*key)));
        }
        aci(&response.thread_aci, &response.thread_aci_binary)
    }

    /// Someone typing, in a chat with them or in a group, which typing
    /// messages name by its id rather than its key.
    fn typing(&self, sender: ServiceId, typing: &TypingMessage) {
        let uuid = sender.raw_uuid();
        if self.history || uuid == self.me || !TYPING_INDICATORS.load(Ordering::Relaxed) {
            return;
        }
        let thread = match typing.group_id.as_deref() {
            Some(id) => match <[u8; 32]>::try_from(id).ok().and_then(|id| self.group_ids.get(&id)) {
                Some(key) => Thread::Group(*key),
                None => return,
            },
            None => Thread::Contact(sender),
        };
        let active = typing.action() == typing_message::Action::Started;
        let is_group = matches!(thread, Thread::Group(_));
        emit(Event::Typing { chat: chat_id(&thread), is_group, sender: uuid.to_string(), active });
    }

    /// `stored_in` is the chat presage filed a stored message under.
    async fn content(&mut self, content: &Content, stored_in: Option<&Thread>) {
        // Someone who answers a chat we started by phone number proves their
        // number and account are one, so both chats can become one.
        if let (Some(pni), ServiceId::Aci(_)) = (content.metadata.pni_verified, content.metadata.sender) {
            let pni = Uuid::from(pni);
            if self.aliased.insert(pni) {
                emit(Event::Alias { pni: pni.to_string(), aci: content.metadata.sender.raw_uuid().to_string() });
            }
        }
        if let ContentBody::SynchronizeMessage(sync) = &content.body {
            self.synced(sync);
        }
        if let ContentBody::TypingMessage(typing) = &content.body {
            return self.typing(content.metadata.sender, typing);
        }
        // A message we sent from here is stored as our own data message, which
        // names no recipient: only the chat it was filed under says who.
        let ours = matches!(content.body, ContentBody::DataMessage(_) | ContentBody::EditMessage(_))
            && content.metadata.sender.raw_uuid() == self.me;
        let thread = match stored_in {
            Some(thread) if ours => Some(thread.clone()),
            _ => thread_of(content),
        };
        let Some(thread) = thread else { return };
        let ts = content.timestamp();
        match &content.body {
            // Only stored messages we sent from here come as our own data messages.
            ContentBody::DataMessage(message) => {
                let sender = content.metadata.sender;
                let from_me = sender.raw_uuid() == self.me;
                self.data_message(&thread, sender, from_me, ts, message).await;
            }
            ContentBody::SynchronizeMessage(SyncMessage {
                content: Some(SyncContent::Sent(Sent { message: Some(message), .. })),
                ..
            }) => {
                self.data_message(&thread, content.metadata.sender, true, ts, message).await;
            }
            ContentBody::EditMessage(edit) => self.edit_message(&thread, content.metadata.sender, edit),
            ContentBody::SynchronizeMessage(SyncMessage {
                content: Some(SyncContent::Sent(Sent { edit_message: Some(edit), .. })),
                ..
            }) => self.edit_message(&thread, content.metadata.sender, edit),
            ContentBody::ReceiptMessage(ReceiptMessage { r#type, timestamp }) => {
                let delivery = match receipt_message::Type::try_from(r#type.unwrap_or_default()) {
                    Ok(receipt_message::Type::Delivery) => "delivered",
                    Ok(receipt_message::Type::Read | receipt_message::Type::Viewed) => "read",
                    Err(_) => return,
                };
                emit(Event::Receipt {
                    ids: timestamp.iter().map(u64::to_string).collect(),
                    delivery,
                    sender: content.metadata.sender.raw_uuid().to_string(),
                });
            }
            _ => {}
        }
    }

    /// Offers the app the recent messages presage stored, for any it missed:
    /// one that arrives while the app is closing is stored and acknowledged
    /// here but never reaches it. The app skips those it already has.
    async fn replay(&mut self) {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(REPLAY_WINDOW)
            .as_millis() as u64;
        let mut threads = vec![Thread::Contact(ServiceId::Aci(self.me.into()))];
        if let Ok(contacts) = self.manager.store().contacts().await {
            threads.extend(contacts.flatten().map(|c| Thread::Contact(ServiceId::Aci(c.uuid.into()))));
        }
        if let Ok(groups) = self.manager.store().groups().await {
            threads.extend(groups.flatten().map(|(key, _)| Thread::Group(key)));
        }
        let mut stored = Vec::new();
        for thread in &threads {
            if let Ok(messages) = self.manager.store().messages(thread, since..).await {
                stored.extend(messages.flatten().map(|content| (thread.clone(), content)));
            }
        }
        stored.sort_by_key(|(_, content)| content.timestamp());
        self.history = true;
        for (thread, content) in &stored {
            self.content(content, Some(thread)).await;
        }
        self.history = false;
    }

    /// Runs until the connection drops. `Err` means the account was unlinked.
    async fn run(mut self) -> Result<(), ()> {
        self.announce_contacts().await;
        self.announce_groups().await;
        self.replay().await;

        let mut receiving = self.manager.clone();
        let messages = match receiving.receive_messages().await {
            Ok(messages) => messages,
            Err(presage::Error::ServiceError(ServiceError::Unauthorized)) => return Err(()),
            Err(e) => {
                state("error", Some(format!("Can't reach Signal: {e}")));
                return Ok(());
            }
        };
        pin_mut!(messages);

        let mut asked_for_contacts = !self.named.is_empty();
        let mut caught_up = false;
        while let Some(received) = messages.next().await {
            match received {
                Received::QueueEmpty => {
                    state("connected", None);
                    if !caught_up {
                        caught_up = true;
                        self.announce_me().await;
                        // presage asks for neither; the phone answers both.
                        for kind in [request::Type::Blocked, request::Type::Configuration] {
                            if let Err(e) = request_sync(&mut self.manager, self.me, kind).await {
                                eprintln!("signal: could not ask the phone for {kind:?}: {e}");
                            }
                        }
                    }
                    if !asked_for_contacts {
                        asked_for_contacts = true;
                        if let Err(e) = self.manager.request_contacts().await {
                            eprintln!("signal: could not request contacts: {e}");
                        }
                    }
                }
                Received::Contacts => self.announce_contacts().await,
                Received::Content(content) => self.content(&content, None).await,
                Received::DecryptionError(_) => {}
            }
        }
        state("connecting", None);
        Ok(())
    }
}

async fn send(manager: &mut Signal, chat: &str, mut message: DataMessage, ts: u64) -> Result<(), String> {
    keep_timer(manager, chat, &mut message).await;
    send_as(manager, chat, message, ts, ContentBody::DataMessage).await
}

/// Each chat's disappearing-message timer as the app last said it, in seconds.
static TIMERS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, u32>>> = std::sync::LazyLock::new(Default::default);

fn know_timer(chat: &str, secs: u32) {
    TIMERS.lock().unwrap_or_else(|e| e.into_inner()).insert(chat.to_string(), secs);
}

/// Gives a message the chat's timer when presage doesn't know it. presage
/// keeps a timer only for a chat with someone in its contacts, so Note to
/// Self and people it hasn't stored yet would get messages that never go.
/// A timer it does know it puts in itself, and giving it one counts its
/// version up, so it is left to it then.
async fn keep_timer(manager: &Signal, chat: &str, message: &mut DataMessage) {
    let content = message.body.is_some() || !message.attachments.is_empty() || message.sticker.is_some();
    if !content || message.flags.is_some() || message.expire_timer.is_some() {
        return;
    }
    let Some(secs) = TIMERS.lock().unwrap_or_else(|e| e.into_inner()).get(chat).copied().filter(|s| *s > 0) else {
        return;
    };
    let Some(thread) = thread_named(chat) else {
        return;
    };
    let known = manager.store().expire_timer(&thread).await.ok().flatten().map(|(timer, _)| timer);
    if known != Some(secs) {
        message.expire_timer = Some(secs);
    }
}

/// Sends `message` wrapped by `wrap`, as an edit wraps the message it
/// replaces.
async fn send_as(
    manager: &mut Signal,
    chat: &str,
    mut message: DataMessage,
    ts: u64,
    wrap: impl FnOnce(DataMessage) -> ContentBody,
) -> Result<(), String> {
    message.timestamp = Some(ts);
    let sending = async {
        if let Some(key) = chat.strip_prefix(GROUP_PREFIX) {
            let key: [u8; 32] = hex::decode(key)
                .ok()
                .and_then(|k| k.try_into().ok())
                .ok_or("Unknown group.")?;
            message.group_v2 = Some(GroupContextV2 {
                master_key: Some(key.to_vec()),
                revision: Some(0),
                ..Default::default()
            });
            manager.send_message_to_group(&key, wrap(message), ts).await.map_err(|e| e.to_string())
        } else {
            let uuid: Uuid = chat.parse().map_err(|_| "Unknown chat.")?;
            manager
                .send_message(ServiceId::Aci(uuid.into()), wrap(message), ts)
                .await
                .map_err(|e| e.to_string())
        }
    };
    tokio::time::timeout(SEND_TIMEOUT, sending)
        .await
        .map_err(|_| "Signal did not answer in time.".to_string())?
}

/// Tells a chat we started or stopped typing, unless the phone turned typing
/// indicators off. In a group the message names the group by its id and goes
/// to each member.
async fn send_typing(manager: &mut Signal, chat: &str, active: bool, ts: u64) -> Result<(), String> {
    if !TYPING_INDICATORS.load(Ordering::Relaxed) {
        return Ok(());
    }
    let action = if active { typing_message::Action::Started } else { typing_message::Action::Stopped };
    let mut typing = TypingMessage { timestamp: Some(ts), action: Some(action as i32), group_id: None };
    let sending = async {
        if let Some(key) = chat.strip_prefix(GROUP_PREFIX) {
            let key: [u8; 32] = hex::decode(key)
                .ok()
                .and_then(|k| k.try_into().ok())
                .ok_or("Unknown group.")?;
            typing.group_id = Some(group_id(key).to_vec());
            manager.send_message_to_group(&key, typing, ts).await.map_err(|e| e.to_string())
        } else {
            let uuid: Uuid = chat.parse().map_err(|_| "Unknown chat.")?;
            manager.send_message(ServiceId::Aci(uuid.into()), typing, ts).await.map_err(|e| e.to_string())
        }
    };
    tokio::time::timeout(SEND_TIMEOUT, sending)
        .await
        .map_err(|_| "Signal did not answer in time.".to_string())?
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Sends our other devices a sync message, within the send timeout.
async fn sync_to_self(manager: &mut Signal, me: Uuid, sync: SyncMessage, ts: u64) -> Result<(), String> {
    let sending = manager.send_message(ServiceId::Aci(me.into()), sync, ts);
    tokio::time::timeout(SEND_TIMEOUT, sending)
        .await
        .map_err(|_| "Signal did not answer in time.".to_string())?
        .map_err(|e| e.to_string())
}

/// Asks the phone to send something it keeps, such as the blocked list.
async fn request_sync(manager: &mut Signal, me: Uuid, kind: request::Type) -> Result<(), String> {
    let sync = SyncMessage {
        content: Some(SyncContent::Request(sync_message::Request { r#type: Some(kind as i32) })),
        ..SyncMessage::with_padding(&mut rand::rng())
    };
    sync_to_self(manager, me, sync, now_ms()).await
}

/// The thread presage files a chat's messages under.
fn thread_named(chat: &str) -> Option<Thread> {
    match chat.strip_prefix(GROUP_PREFIX) {
        Some(key) => Some(Thread::Group(hex::decode(key).ok()?.try_into().ok()?)),
        None => Some(Thread::Contact(ServiceId::Aci(chat.parse::<Uuid>().ok()?.into()))),
    }
}

/// The group id the protocol names a group chat with.
fn group_id_of(chat: &str) -> Option<[u8; 32]> {
    let key: [u8; 32] = hex::decode(chat.strip_prefix(GROUP_PREFIX)?).ok()?.try_into().ok()?;
    Some(group_id(key))
}

/// Blocks or unblocks someone, or a group, by sending the phone the whole
/// list. Without the phone's list first, sending ours would undo what it has.
async fn block(
    manager: &mut Signal,
    me: Uuid,
    blocklist: &RefCell<Option<Blocked>>,
    target: &str,
    blocked: bool,
    ts: u64,
) -> Result<(), String> {
    let mut list = blocklist
        .borrow()
        .clone()
        .ok_or("Signal hasn't sent your blocked list yet. Try again in a moment.")?;
    if let Some(id) = group_id_of(target) {
        list.group_ids.retain(|known| known.as_slice() != id);
        if blocked {
            list.group_ids.push(id.to_vec());
        }
    } else {
        let uuid: Uuid = target.parse().map_err(|_| "Unknown chat.")?;
        list.acis.retain(|known| known.parse::<Uuid>().ok() != Some(uuid));
        list.acis_binary.retain(|known| Uuid::from_slice(known).ok() != Some(uuid));
        if blocked {
            list.acis.push(uuid.to_string());
            list.acis_binary.push(uuid.as_bytes().to_vec());
        }
    }
    let sync = SyncMessage { content: Some(SyncContent::Blocked(list.clone())), ..SyncMessage::with_padding(&mut rand::rng()) };
    sync_to_self(manager, me, sync, ts).await?;
    *blocklist.borrow_mut() = Some(list);
    Ok(())
}

/// Tells our other devices that a view-once message was opened here.
async fn view_once_open(manager: &mut Signal, me: Uuid, author: &str, target_ts: u64, ts: u64) -> Result<(), String> {
    let uuid: Uuid = author.parse().map_err(|_| "Unknown sender.")?;
    let open = sync_message::ViewOnceOpen {
        sender_aci: Some(uuid.to_string()),
        sender_aci_binary: Some(uuid.as_bytes().to_vec()),
        timestamp: Some(target_ts),
    };
    let sync = SyncMessage { content: Some(SyncContent::ViewOnceOpen(open)), ..SyncMessage::with_padding(&mut rand::rng()) };
    sync_to_self(manager, me, sync, ts).await
}

/// Answers a message request on our other devices. Accepting also gives the
/// person our profile key, so they see our name and picture, as Signal does.
async fn respond(manager: &mut Signal, me: Uuid, chat: &str, action: &str, ts: u64) -> Result<(), String> {
    use message_request_response::Type;
    let kind = match action {
        "accept" => Type::Accept,
        "delete" => Type::Delete,
        "block" => Type::Block,
        "block_and_delete" => Type::BlockAndDelete,
        _ => return Err(format!("Unknown answer: {action}")),
    };
    let mut response = MessageRequestResponse { r#type: Some(kind as i32), ..Default::default() };
    if let Some(id) = group_id_of(chat) {
        response.group_id = Some(id.to_vec());
    } else {
        let uuid: Uuid = chat.parse().map_err(|_| "Unknown chat.")?;
        response.thread_aci = Some(uuid.to_string());
        response.thread_aci_binary = Some(uuid.as_bytes().to_vec());
    }
    let sync = SyncMessage { content: Some(SyncContent::MessageRequestResponse(response)), ..SyncMessage::with_padding(&mut rand::rng()) };
    sync_to_self(manager, me, sync, ts).await?;
    if kind == Type::Accept {
        // presage puts our profile key in every data message it sends.
        let message = DataMessage { flags: Some(FLAG_PROFILE_KEY_UPDATE), ..Default::default() };
        send(manager, chat, message, ts + 1).await?;
    }
    Ok(())
}

/// A file the app asked to send.
struct OutgoingFile {
    path: PathBuf,
    mime: String,
    file_name: Option<String>,
    kind: String,
    width: Option<u32>,
    height: Option<u32>,
    caption: Option<String>,
    quote: Option<SendQuote>,
}

/// Uploads a file and sends it as a message's one attachment, returning
/// where it now lives so the app can show it as received ones are.
async fn send_file(manager: &mut Signal, chat: &str, file: OutgoingFile, ts: u64) -> Result<Media, String> {
    let bytes = tokio::fs::read(&file.path).await.map_err(|e| format!("could not read the file: {e}"))?;
    let kind = match file.kind.as_str() {
        "image" => "image",
        "video" => "video",
        "audio" => "audio",
        _ => "file",
    };
    let spec = AttachmentSpec {
        content_type: file.mime,
        length: bytes.len(),
        file_name: file.file_name,
        width: file.width,
        height: file.height,
        ..Default::default()
    };
    let uploading = manager.upload_attachments(vec![(spec, bytes)]);
    let pointer = tokio::time::timeout(UPLOAD_TIMEOUT, uploading)
        .await
        .map_err(|_| "Signal did not take the file in time.".to_string())?
        .map_err(|e| e.to_string())?
        .pop()
        .ok_or("Nothing was uploaded.")?
        .map_err(|e| e.to_string())?;
    let media = media_of(&pointer, kind).ok_or("The upload came back without a reference.")?;
    let quote = file.quote.map(SendQuote::into_proto);
    let message = DataMessage {
        body: file.caption,
        attachments: vec![pointer],
        quote,
        ..Default::default()
    };
    send(manager, chat, message, ts).await?;
    Ok(media)
}

async fn mark_read(manager: &mut Signal, me: Uuid, messages: Vec<ReadRef>, ts: u64, quiet: bool) -> Result<(), String> {
    let sending = async {
        let sync = SyncMessage {
            read: messages
                .iter()
                .map(|m| sync_message::Read {
                    sender_aci: Some(m.sender.clone()),
                    timestamp: Some(m.ts),
                    ..Default::default()
                })
                .collect(),
            ..SyncMessage::with_padding(&mut rand::rng())
        };
        manager
            .send_message(ServiceId::Aci(me.into()), sync, ts)
            .await
            .map_err(|e| e.to_string())?;
        if quiet || !READ_RECEIPTS.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut by_sender: HashMap<Uuid, Vec<u64>> = HashMap::new();
        for message in &messages {
            if let Ok(uuid) = message.sender.parse::<Uuid>()
                && uuid != me
            {
                by_sender.entry(uuid).or_default().push(message.ts);
            }
        }
        for (uuid, timestamp) in by_sender {
            let receipt = ReceiptMessage {
                r#type: Some(receipt_message::Type::Read as i32),
                timestamp,
            };
            manager
                .send_message(ServiceId::Aci(uuid.into()), receipt, ts)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    tokio::time::timeout(SEND_TIMEOUT, sending)
        .await
        .map_err(|_| "Signal did not answer in time.".to_string())?
}

/// Links as a new device. Signal drops a linking code that the phone has not
/// confirmed in time, so a fresh one replaces it until the window closes.
/// `Err(None)` means the window closed.
async fn link(store: &SqliteStore) -> Result<linking::Linked, Option<String>> {
    let deadline = Instant::now() + LINK_WINDOW;
    loop {
        match linking::link_once(store.clone()).await {
            Ok(linked) => return Ok(linked),
            Err(linking::LinkError::Expired) => {
                if Instant::now() >= deadline {
                    return Err(None);
                }
            }
            Err(linking::LinkError::Failed(e)) => return Err(Some(e)),
        }
    }
}

/// Serves one linked session: receives in the background, sends on request.
async fn session(
    manager: Signal,
    history: Option<(history::HistoryAccess, &Path)>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> Result<(), ()> {
    state("connecting", None);
    let data = manager.registration_data();
    let me = data.service_ids.aci;
    emit(Event::Me { id: me.to_string(), phone: data.phone_number.to_string(), name: None });
    // Before the live stream, so older messages land first.
    if let Some((access, dir)) = history {
        history::import(access, dir, manager.store().clone()).await;
    }

    let service = avatars::service(data);
    if let Some(service) = service.clone() {
        let store = manager.store().clone();
        tokio::task::spawn_local(async move {
            // The network is often not up yet when the app starts.
            for attempt in 1..=KEY_SYNC_ATTEMPTS {
                match avatars::sync_keys(store.clone(), service.clone()).await {
                    Ok(()) => return,
                    Err(e) => eprintln!("signal: could not read the profile keys (try {attempt}): {e}"),
                }
                tokio::time::sleep(RETRY_DELAY * attempt).await;
            }
        });
    }
    let blocklist = Rc::new(RefCell::new(None));
    let receiver = Receiver {
        manager: manager.clone(),
        me,
        history: false,
        named: HashSet::new(),
        groups: HashMap::new(),
        group_ids: HashMap::new(),
        blocklist: blocklist.clone(),
        keyed: HashSet::new(),
        aliased: HashSet::new(),
    };
    let mut receiving = tokio::task::spawn_local(receiver.run());
    let mut sender = manager;

    loop {
        tokio::select! {
            ended = &mut receiving => return ended.unwrap_or(Ok(())),
            command = commands.recv() => match command {
                Some(Command::Send { id, chat, text, ts, quote, preview, ranges, expire }) => {
                    know_timer(&chat, expire);
                    let quote = quote.map(SendQuote::into_proto);
                    let preview = match preview {
                        Some(preview) => vec![link_preview(&mut sender, preview, ts).await],
                        None => Vec::new(),
                    };
                    let body_ranges = body_ranges(ranges);
                    let message = DataMessage { body: Some(text), quote, preview, body_ranges, ..Default::default() };
                    let error = send(&mut sender, &chat, message, ts).await.err();
                    emit(Event::Done { id, error });
                }
                // On its own task: an upload can take minutes, and the
                // commands behind it should not wait for it.
                Some(Command::SendFile { id, chat, path, mime, file_name, kind, width, height, caption, quote, ts, expire }) => {
                    know_timer(&chat, expire);
                    let mut manager = sender.clone();
                    tokio::task::spawn_local(async move {
                        let file = OutgoingFile { path, mime, file_name, kind, width, height, caption, quote };
                        let (media, error) = match send_file(&mut manager, &chat, file, ts).await {
                            Ok(media) => (Some(media), None),
                            Err(e) => (None, Some(e)),
                        };
                        emit(Event::Uploaded { id, media, error });
                    });
                }
                Some(Command::Delete { id, chat, target_ts, ts }) => {
                    let message = DataMessage {
                        delete: Some(Delete { target_sent_timestamp: Some(target_ts) }),
                        ..Default::default()
                    };
                    let error = send(&mut sender, &chat, message, ts).await.err();
                    emit(Event::Done { id, error });
                }
                Some(Command::Edit { id, chat, target_ts, text, ranges, quote, ts }) => {
                    let quote = quote.map(SendQuote::into_proto);
                    // The whole message again, as it now is, naming the one first sent.
                    let message = DataMessage { body: Some(text), body_ranges: body_ranges(ranges), quote, ..Default::default() };
                    let wrap = |message| {
                        ContentBody::EditMessage(EditMessage { target_sent_timestamp: Some(target_ts), data_message: Some(message) })
                    };
                    let error = send_as(&mut sender, &chat, message, ts, wrap).await.err();
                    emit(Event::Done { id, error });
                }
                Some(Command::React { id, chat, target_author, target_ts, emoji, remove, ts }) => {
                    let message = DataMessage {
                        reaction: Some(Reaction {
                            emoji: Some(emoji),
                            remove: Some(remove),
                            target_author_aci: Some(target_author),
                            target_sent_timestamp: Some(target_ts),
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    let error = send(&mut sender, &chat, message, ts).await.err();
                    emit(Event::Done { id, error });
                }
                // On its own task: a busy group has many people to tell.
                Some(Command::Read { id, messages, ts, quiet }) => {
                    let mut manager = sender.clone();
                    tokio::task::spawn_local(async move {
                        let error = mark_read(&mut manager, me, messages, ts, quiet).await.err();
                        emit(Event::Done { id, error });
                    });
                }
                // On its own task: a large download must not hold up sending.
                Some(Command::Media { id, media, path }) => {
                    tokio::task::spawn_local(async move {
                        let error = fetch_media(media, path).await.err();
                        emit(Event::Done { id, error });
                    });
                }
                Some(Command::Avatar { id, target, have, path }) => {
                    let (mut manager, service) = (sender.clone(), service.clone());
                    tokio::task::spawn_local(async move {
                        let fetched = match &service {
                            Some(service) => {
                                avatars::fetch(&mut manager, service, &target, have.as_deref(), &path).await
                            }
                            None => Err("The Signal session could not be read.".into()),
                        };
                        let (picture, error) = match fetched {
                            Ok(picture) => (picture, None),
                            Err(e) => (None, Some(e)),
                        };
                        emit(Event::Avatar { id, picture, error });
                    });
                }
                // On its own task: typing must not wait behind a send, nor hold one up.
                Some(Command::Typing { id, chat, active, ts }) => {
                    let mut manager = sender.clone();
                    tokio::task::spawn_local(async move {
                        let error = send_typing(&mut manager, &chat, active, ts).await.err();
                        emit(Event::Done { id, error });
                    });
                }
                Some(Command::Block { id, target, blocked, ts }) => {
                    let error = block(&mut sender, me, &blocklist, &target, blocked, ts).await.err();
                    emit(Event::Done { id, error });
                }
                Some(Command::Timer { id, chat, secs, ts }) => {
                    let error = if chat.starts_with(GROUP_PREFIX) {
                        // A group's timer is a change to the group itself.
                        Some("A group's timer can only be changed from your phone for now.".into())
                    } else {
                        // presage counts the timer's version up when one is given.
                        let message = DataMessage {
                            flags: Some(FLAG_EXPIRATION_TIMER_UPDATE),
                            expire_timer: Some(secs),
                            ..Default::default()
                        };
                        send(&mut sender, &chat, message, ts).await.err()
                    };
                    emit(Event::Done { id, error });
                }
                Some(Command::Forget { id, chat, timestamps }) => {
                    let error = match thread_named(&chat) {
                        Some(thread) => {
                            let mut store = sender.store().clone();
                            let mut error = None;
                            for ts in timestamps {
                                if let Err(e) = store.delete_message(&thread, ts).await {
                                    error = Some(e.to_string());
                                }
                            }
                            error
                        }
                        None => Some("Unknown chat.".into()),
                    };
                    emit(Event::Done { id, error });
                }
                Some(Command::ViewOnceOpen { id, sender: author, target_ts, ts }) => {
                    let error = view_once_open(&mut sender, me, &author, target_ts, ts).await.err();
                    emit(Event::Done { id, error });
                }
                Some(Command::Respond { id, chat, action, ts }) => {
                    let error = respond(&mut sender, me, &chat, &action, ts).await.err();
                    emit(Event::Done { id, error });
                }
                // On its own task: a pack is many uploads.
                Some(Command::UploadPack { id, title, author, stickers, install, ts }) => {
                    let (mut manager, service) = (sender.clone(), service.clone());
                    tokio::task::spawn_local(async move {
                        let uploaded = match &service {
                            Some(service) => stickers::upload_pack(service, &title, &author, stickers).await,
                            None => Err("The Signal session could not be read.".into()),
                        };
                        let event = match uploaded {
                            Ok((pack_id, pack_key)) => {
                                // The pack is on Signal either way; the phone can still add it later.
                                if install && let Err(e) = stickers::sync_pack(&mut manager, me, &pack_id, &pack_key, true, ts).await {
                                    eprintln!("signal: the new pack was not installed on the phone: {e}");
                                }
                                Event::Pack { id, pack_id: Some(pack_id), pack_key: Some(pack_key), error: None }
                            }
                            Err(e) => Event::Pack { id, pack_id: None, pack_key: None, error: Some(e) },
                        };
                        emit(event);
                    });
                }
                Some(Command::InstallPack { id, pack_id, pack_key, install, ts }) => {
                    let error = stickers::sync_pack(&mut sender, me, &pack_id, &pack_key, install, ts).await.err();
                    emit(Event::Done { id, error });
                }
                Some(Command::SendSticker { id, chat, pack_id, pack_key, sticker_id, emoji, path, mime, quote, ts, expire }) => {
                    know_timer(&chat, expire);
                    let mut manager = sender.clone();
                    tokio::task::spawn_local(async move {
                        let sticker = stickers::OutgoingSticker { chat, pack_id, pack_key, sticker_id, emoji, path, mime, quote };
                        let (media, error) = match stickers::send_sticker(&mut manager, sticker, ts).await {
                            Ok(media) => (Some(media), None),
                            Err(e) => (None, Some(e)),
                        };
                        emit(Event::Uploaded { id, media, error });
                    });
                }
                Some(Command::Link) => {}
                None => std::process::exit(0),
            },
        }
    }
}

async fn run(path: String) {
    // The app keeps the store encrypted (SQLCipher) under a key it passes here.
    let key = std::env::var("OMEGA_ZAP_DB_KEY").ok();
    let store = match SqliteStore::open_with_passphrase(&path, key.as_deref(), OnNewIdentity::Trust).await {
        Ok(store) => store,
        Err(e) => return state("error", Some(format!("Could not open the Signal store: {e}"))),
    };

    let (tx, mut commands) = mpsc::unbounded_channel();
    tokio::task::spawn_local(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            match serde_json::from_str::<Command>(&line) {
                Ok(command) => {
                    if tx.send(command).is_err() {
                        break;
                    }
                }
                Err(e) => eprintln!("signal: ignored command: {e}"),
            }
        }
        // Dropping `tx` tells the main loop the app closed the pipe.
    });

    let dir = PathBuf::from(&path).parent().map(Path::to_path_buf).unwrap_or_default();
    loop {
        let (manager, history) = if store.is_registered().await {
            match Manager::load_registered(store.clone()).await {
                Ok(manager) => (manager, None),
                Err(e) => return state("error", Some(format!("Could not load the Signal session: {e}"))),
            }
        } else {
            state("idle", None);
            loop {
                match commands.recv().await {
                    Some(Command::Link) => break,
                    Some(
                        Command::Send { id, .. }
                        | Command::SendFile { id, .. }
                        | Command::Delete { id, .. }
                        | Command::Edit { id, .. }
                        | Command::React { id, .. }
                        | Command::Read { id, .. }
                        | Command::Media { id, .. }
                        | Command::Avatar { id, .. }
                        | Command::Typing { id, .. }
                        | Command::Block { id, .. }
                        | Command::Respond { id, .. }
                        | Command::ViewOnceOpen { id, .. }
                        | Command::Timer { id, .. }
                        | Command::Forget { id, .. }
                        | Command::UploadPack { id, .. }
                        | Command::InstallPack { id, .. }
                        | Command::SendSticker { id, .. },
                    ) => emit(Event::Done { id, error: Some("Signal is not linked.".into()) }),
                    None => return,
                }
            }
            match link(&store).await {
                Ok(linked) => (linked.manager, linked.history),
                Err(Some(e)) => {
                    state("error", Some(format!("Linking failed: {e}")));
                    continue;
                }
                Err(None) => {
                    state("qr_expired", None);
                    continue;
                }
            }
        };

        let history = history.map(|access| (access, dir.as_path()));
        if session(manager, history, &mut commands).await.is_err() {
            return state("logged_out", Some("This computer was unlinked from Signal.".into()));
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: omega-zap-signal <database path>");
        std::process::exit(2);
    };
    tokio::task::LocalSet::new().run_until(run(path)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quoted_photo_reads_as_one() {
        assert_eq!(quote_text(None, &[("image/jpeg", None)]), "Photo");
        assert_eq!(quote_text(Some("look".into()), &[("image/jpeg", None)]), "Photo: look");
        assert_eq!(quote_text(None, &[("application/pdf", Some("cv.pdf".into()))]), "cv.pdf");
        assert_eq!(quote_text(Some("hi".into()), &[]), "hi");
        assert_eq!(quote_text(None, &[]), "Message");
    }

    #[test]
    fn albums_and_files_are_summarized() {
        let photos = [("image", None), ("image", None)];
        assert_eq!(summarize(Some("hi".into()), &photos), Some(("image", Some("hi".into()), Some("2 photos".into()))));
        let mixed = [("image", None), ("video", None)];
        assert_eq!(summarize(None, &mixed).unwrap().2.as_deref(), Some("Album"));
        let file = [("file", Some("notes.pdf".to_string()))];
        assert_eq!(summarize(None, &file).unwrap().2.as_deref(), Some("notes.pdf"));
        assert_eq!(summarize(None, &[("voice", None)]).unwrap().0, "voice");
        assert_eq!(summarize(Some("hi".into()), &[]), Some(("text", Some("hi".into()), None)));
        assert_eq!(attachment_kind("video/mp4", false, true), "gif");
        assert_eq!(attachment_kind("audio/aac", true, false), "voice");
    }

    #[test]
    fn authors_are_read_from_either_field() {
        let uuid = Uuid::from_bytes([7; 16]);
        assert_eq!(aci(&None, &Some(uuid.as_bytes().to_vec())), Some(uuid.to_string()));
        assert_eq!(aci(&Some("x".into()), &None).as_deref(), Some("x"));
        assert_eq!(aci(&None, &Some(vec![1, 2])), None);
    }
}

#[cfg(test)]
mod marker_tests {
    use super::*;

    #[test]
    fn writes_looks_as_markers() {
        assert_eq!(with_markers("hi bold both x", &[(3, 9, Look::Bold), (8, 4, Look::Italic), (13, 1, Look::Strike)]), "hi *bold _both_* ~x~");
        // A look that starts or ends on a space keeps its marker beside the word.
        assert_eq!(with_markers("a big one", &[(1, 5, Look::Bold)]), "a *big* one");
        assert_eq!(with_markers("x = 1", &[(0, 5, Look::Mono)]), "`x = 1`");
        assert_eq!(with_markers("he did it", &[(3, 6, Look::Spoiler)]), "he ||did it||");
        // Offsets count UTF-16 units: the emoji takes two.
        assert_eq!(with_markers("😅 ok", &[(3, 2, Look::Italic)]), "😅 _ok_");
    }
}
