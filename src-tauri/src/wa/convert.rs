use whatsapp_rust::prelude::*;
use whatsapp_rust::waproto::whatsapp::web_message_info::Status as WebStatus;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use super::store::{CardPhone, Content, ContactCard, Delivery, Incoming, LinkPreview, MsgKind, Place, Poll, ReplyRef, SharedPack, SharedSticker, StoredMessage, CdnRef};

fn non_empty(text: &Option<String>) -> Option<String> {
    text.as_ref().filter(|t| !t.trim().is_empty()).cloned()
}

fn reply_ref(ctx: &wa::ContextInfo) -> Option<ReplyRef> {
    let quoted = ctx.quoted_message.as_option()?;
    let text = content(quoted).map(|c| c.preview()).unwrap_or_else(|| "Message".into());
    Some(ReplyRef {
        author_jid: ctx.participant.clone(),
        id: ctx.stanza_id.clone(),
        text,
    })
}

/// What a message's context says: the message it answers, and whether it
/// was forwarded.
fn with_context(c: &mut Content, ctx: &MessageField<wa::ContextInfo>) {
    let Some(ctx) = ctx.as_option() else { return };
    c.reply_to = reply_ref(ctx);
    if ctx.is_forwarded == Some(true) {
        c.forwarded = ctx.forwarding_score.unwrap_or(0).max(1);
    }
    // 1 is "@all": everyone in the group.
    c.mentions_all = ctx.non_jid_mentions.is_some_and(|n| n & 1 != 0);
}

fn encoded(field: &Option<Vec<u8>>) -> Option<String> {
    field.as_ref().filter(|b| !b.is_empty()).map(|b| BASE64.encode(b))
}

fn large_thumbnail(ext: &wa::message::ExtendedTextMessage) -> Option<CdnRef> {
    Some(CdnRef {
        path: non_empty(&ext.thumbnail_direct_path)?,
        key: encoded(&ext.media_key)?,
        sha256: encoded(&ext.thumbnail_sha256)?,
        enc_sha256: encoded(&ext.thumbnail_enc_sha256)?,
        size: 0,
        mime: None,
        width: ext.thumbnail_width.unwrap_or_default(),
        height: ext.thumbnail_height.unwrap_or_default(),
        kind: None,
        file_name: None,
    })
}

/// The fields every WhatsApp media message carries, whatever its type.
struct Fields<'a> {
    direct_path: &'a Option<String>,
    url: &'a Option<String>,
    /// A full URL on WhatsApp's static host, for files of WhatsApp's own
    /// messages, like the welcome video: there is no CDN path then.
    static_url: Option<&'a String>,
    media_key: &'a Option<Vec<u8>>,
    file_sha256: &'a Option<Vec<u8>>,
    file_enc_sha256: &'a Option<Vec<u8>>,
    file_length: Option<u64>,
    mimetype: &'a Option<String>,
}

/// Where a file is on the CDN. `kind` is `None` for a photo.
fn file_ref(f: Fields<'_>, kind: Option<&str>, width: Option<u32>, height: Option<u32>) -> Option<CdnRef> {
    let path = non_empty(f.direct_path)
        .or_else(|| path_of_url(f.url))
        .or_else(|| f.static_url.filter(|u| u.starts_with("https://")).cloned());
    if path.is_none() || f.media_key.is_none() {
        log::info!("whatsapp: {} with no file to fetch (path: {}, key: {})", kind.unwrap_or("photo"), path.is_some(), f.media_key.is_some());
    }
    Some(CdnRef {
        path: path?,
        key: encoded(f.media_key)?,
        sha256: encoded(f.file_sha256)?,
        enc_sha256: encoded(f.file_enc_sha256)?,
        size: f.file_length.unwrap_or_default(),
        mime: non_empty(f.mimetype),
        width: width.unwrap_or_default(),
        height: height.unwrap_or_default(),
        kind: kind.map(str::to_string),
        file_name: None,
    })
}

/// The CDN path in a full media URL. Some messages, like WhatsApp's own
/// welcome video, carry only the URL.
fn path_of_url(url: &Option<String>) -> Option<String> {
    let rest = non_empty(url)?;
    let rest = rest.split_once("://").map_or(rest.as_str(), |(_, r)| r);
    let path = &rest[rest.find('/')?..];
    Some(path.to_string())
}

macro_rules! fields {
    ($m:expr) => {
        Fields {
            direct_path: &$m.direct_path,
            url: &$m.url,
            static_url: None,
            media_key: &$m.media_key,
            file_sha256: &$m.file_sha256,
            file_enc_sha256: &$m.file_enc_sha256,
            file_length: $m.file_length,
            mimetype: &$m.mimetype,
        }
    };
}

fn image_ref(image: &wa::message::ImageMessage) -> Option<CdnRef> {
    file_ref(Fields { static_url: image.static_url.as_ref(), ..fields!(image) }, None, image.width, image.height)
}

fn video_ref(video: &wa::message::VideoMessage, kind: &str) -> Option<CdnRef> {
    file_ref(Fields { static_url: video.static_url.as_ref(), ..fields!(video) }, Some(kind), video.width, video.height)
}

/// The link card of a text message, when the sender's phone made one.
fn link_preview(ext: &wa::message::ExtendedTextMessage) -> Option<LinkPreview> {
    let url = non_empty(&ext.matched_text)?;
    let title = non_empty(&ext.title);
    let description = non_empty(&ext.description);
    let thumbnail = ext
        .jpeg_thumbnail
        .as_ref()
        .filter(|bytes| !bytes.is_empty())
        .map(|bytes| format!("data:image/jpeg;base64,{}", BASE64.encode(bytes)));
    let large = large_thumbnail(ext);
    if title.is_none() && description.is_none() && thumbnail.is_none() && large.is_none() {
        return None;
    }
    Some(LinkPreview { url, title, description, thumbnail, large })
}

/// What the chat view can show for a message. `None` for protocol traffic
/// (reactions, edits, revokes, key distribution) and types we don't render.
pub fn content(message: &wa::Message) -> Option<Content> {
    let mut base = message.get_base_message();
    // Each picture of an album arrives wrapped as a child of the album.
    if let Some(child) = base.associated_child_message.as_option().and_then(|w| w.message.as_option()) {
        base = child.get_base_message();
    }

    if let Some(text) = non_empty(&base.conversation) {
        return Some(Content::text(text, None));
    }
    if let Some(ext) = base.extended_text_message.as_option() {
        let text = non_empty(&ext.text)?;
        let mut c = Content::text(text, None);
        with_context(&mut c, &ext.context_info);
        c.link = link_preview(ext);
        return Some(c);
    }
    if let Some(image) = base.image_message.as_option() {
        let mut c = Content::media(MsgKind::Image, "Photo", non_empty(&image.caption));
        with_context(&mut c, &image.context_info);
        c.wa_media = image_ref(image);
        return Some(c);
    }
    if let Some(video) = base.video_message.as_option() {
        let gif = video.gif_playback == Some(true);
        let mut c = Content::media(MsgKind::Media, if gif { "GIF" } else { "Video" }, non_empty(&video.caption));
        with_context(&mut c, &video.context_info);
        c.wa_media = video_ref(video, if gif { "gif" } else { "video" });
        return Some(c);
    }
    if let Some(video) = base.ptv_message.as_option() {
        let mut c = Content::media(MsgKind::Media, "Video message", None);
        with_context(&mut c, &video.context_info);
        c.wa_media = video_ref(video, "video");
        return Some(c);
    }
    if let Some(audio) = base.audio_message.as_option() {
        let voice = audio.ptt == Some(true);
        let mut c = if voice {
            Content::media(MsgKind::Voice, "Voice message", None)
        } else {
            Content::media(MsgKind::Media, "Audio", None)
        };
        c.voice_seconds = audio.seconds;
        c.waveform = audio.waveform.clone().unwrap_or_default();
        with_context(&mut c, &audio.context_info);
        c.wa_media = file_ref(fields!(audio), Some(if voice { "voice" } else { "audio" }), None, None);
        return Some(c);
    }
    if let Some(doc) = base.document_message.as_option() {
        let name = non_empty(&doc.file_name)
            .or_else(|| non_empty(&doc.title))
            .unwrap_or_else(|| "Document".into());
        let mut c = Content::media(MsgKind::Media, name.clone(), non_empty(&doc.caption));
        with_context(&mut c, &doc.context_info);
        c.wa_media = file_ref(fields!(doc), Some("file"), None, None).map(|r| CdnRef { file_name: Some(name), ..r });
        return Some(c);
    }
    if let Some(sticker) = base.sticker_message.as_option() {
        let mut c = Content::media(MsgKind::Media, "Sticker", None);
        with_context(&mut c, &sticker.context_info);
        c.wa_media = file_ref(fields!(sticker), Some("sticker"), sticker.width, sticker.height);
        return Some(c);
    }
    if let Some(pack) = base.sticker_pack_message.as_option() {
        let mut c = Content::media(MsgKind::Media, "Sticker pack", non_empty(&pack.caption));
        with_context(&mut c, &pack.context_info);
        let zip = (|| {
            Some(CdnRef {
                path: non_empty(&pack.direct_path)?,
                key: encoded(&pack.media_key)?,
                sha256: encoded(&pack.file_sha256)?,
                enc_sha256: encoded(&pack.file_enc_sha256)?,
                size: pack.file_length.unwrap_or_default(),
                mime: Some("application/zip".into()),
                width: 0,
                height: 0,
                kind: Some("sticker_pack".into()),
                file_name: None,
            })
        })();
        c.sticker_pack = Some(SharedPack {
            id: non_empty(&pack.sticker_pack_id).unwrap_or_default(),
            name: non_empty(&pack.name).unwrap_or_else(|| "Sticker pack".into()),
            publisher: non_empty(&pack.publisher).unwrap_or_default(),
            stickers: pack
                .stickers
                .iter()
                .filter_map(|s| {
                    Some(SharedSticker {
                        file: non_empty(&s.file_name)?,
                        emojis: s.emojis.clone(),
                        animated: s.is_animated == Some(true),
                        lottie: s.is_lottie == Some(true),
                    })
                })
                .collect(),
            zip,
        });
        return Some(c);
    }
    if let Some(location) = base.location_message.as_option() {
        let mut c = Content::media(MsgKind::Media, "Location", non_empty(&location.comment));
        with_context(&mut c, &location.context_info);
        c.place = place(location.degrees_latitude, location.degrees_longitude, &location.jpeg_thumbnail, false).map(|p| Place {
            name: non_empty(&location.name),
            address: non_empty(&location.address),
            url: non_empty(&location.url),
            live: location.is_live == Some(true),
            ..p
        });
        return Some(c);
    }
    if let Some(live) = base.live_location_message.as_option() {
        let mut c = Content::media(MsgKind::Media, "Live location", non_empty(&live.caption));
        with_context(&mut c, &live.context_info);
        c.place = place(live.degrees_latitude, live.degrees_longitude, &live.jpeg_thumbnail, true);
        return Some(c);
    }
    if let Some(contact) = base.contact_message.as_option() {
        let mut c = Content::media(MsgKind::Media, "Contact", None);
        with_context(&mut c, &contact.context_info);
        c.contacts.extend(card(contact));
        return Some(c);
    }
    if let Some(contacts) = base.contacts_array_message.as_option() {
        let mut c = Content::media(MsgKind::Media, "Contacts", None);
        with_context(&mut c, &contacts.context_info);
        c.contacts = contacts.contacts.iter().filter_map(card).collect();
        return Some(c);
    }
    let poll = [
        &base.poll_creation_message,
        &base.poll_creation_message_v2,
        &base.poll_creation_message_v3,
        &base.poll_creation_message_v5,
        &base.poll_creation_message_v6,
    ]
    .into_iter()
    .find_map(|p| p.as_option());
    if let Some(poll) = poll {
        let mut c = Content::media(MsgKind::Media, "Poll", non_empty(&poll.name));
        with_context(&mut c, &poll.context_info);
        // The secret travels beside the message, outside any wrapper.
        let secret = [message, base]
            .into_iter()
            .find_map(|m| m.message_context_info.as_option().and_then(|info| encoded(&info.message_secret)));
        c.poll = Some(Poll {
            options: poll.options.iter().filter_map(|o| o.option_name.clone()).collect(),
            selectable: poll.selectable_options_count.unwrap_or(0),
            secret,
            votes: Vec::new(),
        });
        return Some(c);
    }
    None
}

/// A shared place, without its name and address.
fn place(lat: Option<f64>, lng: Option<f64>, thumbnail: &Option<Vec<u8>>, live: bool) -> Option<Place> {
    Some(Place {
        lat: lat?,
        lng: lng?,
        name: None,
        address: None,
        url: None,
        thumbnail: encoded(thumbnail).map(|b| format!("data:image/jpeg;base64,{b}")),
        live,
    })
}

/// A contact card from its vCard: the name and every phone number.
fn card(contact: &wa::message::ContactMessage) -> Option<ContactCard> {
    let vcard = contact.vcard.as_deref().unwrap_or_default();
    let (name, phones) = parse_vcard(vcard);
    let name = non_empty(&contact.display_name).or(name)?;
    Some(ContactCard { name, phones })
}

/// The formatted name and phone numbers of a vCard. WhatsApp marks a
/// number that has an account with `waid=<digits>`.
pub(crate) fn parse_vcard(vcard: &str) -> (Option<String>, Vec<CardPhone>) {
    // Long lines are folded onto the next one, which starts with a space.
    let unfolded = vcard.replace("\r\n ", "").replace("\n ", "");
    let mut name = None;
    let mut phones = Vec::new();
    for line in unfolded.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let mut params = key.split(';');
        // "item1.TEL" groups a number with its label.
        let field = params.next().unwrap_or_default();
        let field = field.rsplit('.').next().unwrap_or(field).to_ascii_uppercase();
        let value = value.trim();
        match field.as_str() {
            "FN" if !value.is_empty() => name = Some(value.replace("\\,", ",")),
            "TEL" if !value.is_empty() => {
                let wa_id = params
                    .find_map(|p| p.trim().strip_prefix("waid=").or_else(|| p.trim().strip_prefix("WAID=")))
                    .map(str::to_string)
                    .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
                phones.push(CardPhone { number: value.to_string(), wa_id });
            }
            _ => {}
        }
    }
    (name, phones)
}

/// A vote on a poll, still sealed.
pub struct SealedVote {
    /// The poll.
    pub target: String,
    /// Who made the poll, as the vote names it: `None` for us.
    pub creator: Option<String>,
    pub payload: Vec<u8>,
    pub iv: Vec<u8>,
    pub at_ms: i64,
}

/// The vote a live message carries.
pub fn poll_vote(message: &wa::Message, sent_ms: i64) -> Option<SealedVote> {
    let update = message.get_base_message().poll_update_message.as_option()?;
    let key = update.poll_creation_message_key.as_option()?;
    let vote = update.vote.as_option()?;
    Some(SealedVote {
        target: key.id.clone()?,
        creator: if key.from_me == Some(true) { None } else { key.participant.clone().or_else(|| key.remote_jid.clone()) },
        payload: vote.enc_payload.clone()?,
        iv: vote.enc_iv.clone()?,
        at_ms: update.sender_timestamp_ms.filter(|t| *t > 0).unwrap_or(sent_ms),
    })
}

/// Which options `hashes` pick, as the poll's options are hashed.
pub fn picked(options: &[String], hashes: &[Vec<u8>]) -> Vec<usize> {
    hashes
        .iter()
        .filter_map(|hash| {
            options
                .iter()
                .position(|name| whatsapp_rust::wacore::poll::compute_option_hash(name).as_slice() == hash.as_slice())
        })
        .collect()
}

/// The votes a history-sync poll carries, already opened by the phone:
/// who voted (`None` for us), what, and when.
pub fn history_votes(chat_id: &str, item: &wa::HistorySyncMsg) -> Vec<(Option<String>, Vec<Vec<u8>>, i64)> {
    let Some(web) = item.message.as_option() else { return Vec::new() };
    web.poll_updates
        .iter()
        .filter_map(|update| {
            let key = update.poll_update_message_key.as_option()?;
            let voter = if key.from_me == Some(true) {
                None
            } else {
                Some(key.participant.clone().unwrap_or_else(|| chat_id.to_string()))
            };
            let vote = update.vote.as_option()?;
            Some((voter, vote.selected_options.clone(), update.sender_timestamp_ms.unwrap_or_default()))
        })
        .collect()
}

/// The id of the message a live revoke takes back.
pub fn revoke(message: &wa::Message) -> Option<String> {
    let protocol = message.get_base_message().protocol_message.as_option()?;
    if protocol.r#type != Some(wa::message::protocol_message::Type::REVOKE) {
        return None;
    }
    protocol.key.as_option()?.id.clone()
}

/// A reaction carried by a live message: the id of the message it is on, and
/// the emoji, or `None` when the reaction was taken back.
pub fn reaction(message: &wa::Message) -> Option<(String, Option<String>)> {
    let reaction = message.get_base_message().reaction_message.as_option()?;
    let target = reaction.key.as_option()?.id.clone()?;
    Some((target, non_empty(&reaction.text)))
}

/// A message changed by its sender: which one, what it says now, and when.
pub struct Edit {
    pub target: String,
    pub content: Content,
    pub at_ms: i64,
}

/// The edit a message carries. `sent_ms` stands in for the time when the
/// edit has none of its own.
pub fn edit(message: &wa::Message, sent_ms: i64) -> Option<Edit> {
    let protocol = message.get_base_message().protocol_message.as_option()?;
    if protocol.r#type != Some(wa::message::protocol_message::Type::MESSAGE_EDIT) {
        return None;
    }
    Some(Edit {
        target: protocol.key.as_option()?.id.clone()?,
        content: content(protocol.edited_message.as_option()?)?,
        at_ms: protocol.timestamp_ms.filter(|t| *t > 0).unwrap_or(sent_ms),
    })
}

/// Whether a message is an edit sealed with the original message's secret,
/// which this app does not keep.
pub fn is_sealed_edit(message: &wa::Message) -> bool {
    whatsapp_rust::features::message_edit::extract_envelope(message.get_base_message()).is_some()
}

/// An edit recorded in a history-sync conversation, and who made it
/// (`None` for us).
pub fn history_edit(chat_id: &str, item: &wa::HistorySyncMsg) -> Option<(Option<String>, Edit)> {
    let web = item.message.as_option()?;
    let key = web.key.as_option()?;
    let edit = edit(web.message.as_option()?, web.message_timestamp.unwrap_or_default() as i64 * 1000)?;
    let editor = if key.from_me.unwrap_or(false) {
        None
    } else {
        Some(key.participant.clone().or_else(|| web.participant.clone()).unwrap_or_else(|| chat_id.to_string()))
    };
    Some((editor, edit))
}

/// A message pinned for everyone, or unpinned.
pub struct Pin {
    /// The pinned message.
    pub target: String,
    pub at_ms: i64,
    /// When the pin runs out; `None` for an unpin.
    pub until_ms: Option<i64>,
    /// Who pinned or unpinned it; `None` for us. Only history fills it in.
    pub by: Option<String>,
}

/// Who sent a history message under `key`: `None` for us.
fn sender_of(key: Option<&wa::MessageKey>, participant: Option<&String>, chat_id: &str) -> Option<String> {
    if key.and_then(|k| k.from_me).unwrap_or(false) {
        return None;
    }
    Some(key.and_then(|k| k.participant.clone()).or_else(|| participant.cloned()).unwrap_or_else(|| chat_id.to_string()))
}

/// How long a pin lasts when it doesn't say: WhatsApp's default.
const DEFAULT_PIN_SECS: u32 = 7 * 24 * 3600;

fn pin_of(
    kind: Option<bool>,
    key: &MessageField<wa::MessageKey>,
    sent_ms: Option<i64>,
    duration_s: Option<u32>,
    fallback_ms: i64,
) -> Option<Pin> {
    let target = key.as_option()?.id.clone()?;
    let at_ms = sent_ms.filter(|t| *t > 0).unwrap_or(fallback_ms);
    let until_ms = match kind? {
        true => Some(at_ms + duration_s.filter(|d| *d > 0).unwrap_or(DEFAULT_PIN_SECS) as i64 * 1000),
        false => None,
    };
    Some(Pin { target, at_ms, until_ms, by: None })
}

/// A pin or unpin carried by a message. `sent_ms` stands in for the time
/// when the pin has none of its own.
pub fn pin(message: &wa::Message, sent_ms: i64) -> Option<Pin> {
    use wa::message::pin_in_chat_message::Type;
    let base = message.get_base_message();
    let pin = base.pin_in_chat_message.as_option()?;
    let kind = match pin.r#type {
        Some(Type::PIN_FOR_ALL) => Some(true),
        Some(Type::UNPIN_FOR_ALL) => Some(false),
        _ => None,
    };
    let duration = [message, base]
        .into_iter()
        .find_map(|m| m.message_context_info.as_option().and_then(|c| c.message_add_on_duration_in_secs));
    pin_of(kind, &pin.key, pin.sender_timestamp_ms, duration, sent_ms)
}

/// Pins and unpins recorded on a history-sync message: as the message
/// itself, as what it says about a pin, or as add-ons of a pinned message.
pub fn history_pins(chat_id: &str, item: &wa::HistorySyncMsg) -> Vec<Pin> {
    use wa::message_add_on::MessageAddOnType;
    use wa::pin_in_chat::Type;
    let Some(web) = item.message.as_option() else {
        return Vec::new();
    };
    let sent_ms = web.message_timestamp.unwrap_or_default() as i64 * 1000;
    let sender = sender_of(web.key.as_option(), web.participant.as_ref(), chat_id);
    let mut out = Vec::new();
    out.extend(web.message.as_option().and_then(|m| pin(m, sent_ms)).map(|p| Pin { by: sender.clone(), ..p }));
    if let Some(p) = web.pin_in_chat.as_option() {
        let kind = match p.r#type {
            Some(Type::PIN_FOR_ALL) => Some(true),
            Some(Type::UNPIN_FOR_ALL) => Some(false),
            _ => None,
        };
        let duration = p.message_add_on_context_info.as_option().and_then(|c| c.message_add_on_duration_in_secs);
        out.extend(pin_of(kind, &p.key, p.sender_timestamp_ms, duration, sent_ms).map(|p| Pin { by: sender.clone(), ..p }));
    }
    for add_on in &web.message_add_ons {
        if add_on.message_add_on_type != Some(MessageAddOnType::PIN_IN_CHAT) {
            continue;
        }
        let Some(message) = add_on.message_add_on.as_option() else { continue };
        let Some(mut p) = pin(message, add_on.sender_timestamp_ms.unwrap_or(sent_ms)) else { continue };
        let duration = add_on.add_on_context_info.as_option().and_then(|c| c.message_add_on_duration_in_secs);
        if let (Some(_), Some(d)) = (p.until_ms, duration.filter(|d| *d > 0)) {
            p.until_ms = Some(p.at_ms + d as i64 * 1000);
        }
        p.by = sender_of(add_on.message_add_on_key.as_option(), None, chat_id);
        out.push(p);
    }
    out
}

/// Reactions recorded on a history-sync message: who reacted and with what.
/// `None` as the author means us.
pub fn history_reactions(chat_id: &str, item: &wa::HistorySyncMsg) -> Vec<(Option<String>, String)> {
    let Some(web) = item.message.as_option() else {
        return Vec::new();
    };
    web.reactions
        .iter()
        .filter_map(|reaction| {
            let emoji = non_empty(&reaction.text)?;
            let key = reaction.key.as_option()?;
            let author = if key.from_me.unwrap_or(false) {
                None
            } else {
                Some(key.participant.clone().unwrap_or_else(|| chat_id.to_string()))
            };
            Some((author, emoji))
        })
        .collect()
}

/// A live (or offline-drained) message from the event stream.
/// A message that is a second copy of one sent just before it, not a
/// message of its own.
#[derive(Debug)]
pub enum SecondCopy {
    /// The HD version of a photo or video, which the phone sends after the
    /// standard one: it takes the place of that message's file.
    Hd { parent: String, file: CdnRef },
    /// Another copy with nothing to add here: an HEVC video (the standard
    /// one plays everywhere) or a motion photo's clip.
    Skip,
}

/// What a message is when it is a second copy of another.
pub fn second_copy(message: &wa::Message) -> Option<SecondCopy> {
    use wa::message_association::AssociationType as T;
    let base = message.get_base_message();
    let child = base.associated_child_message.as_option().and_then(|w| w.message.as_option());
    let association = [Some(base), child.map(|c| c.get_base_message())].into_iter().flatten().find_map(|m| {
        m.message_context_info.as_option().and_then(|info| info.message_association.as_option())
    })?;
    match association.association_type? {
        T::HD_IMAGE_DUAL_UPLOAD | T::HD_VIDEO_DUAL_UPLOAD => {
            let parent = association.parent_message_key.as_option().and_then(|key| key.id.clone());
            let file = content(message).and_then(|c| c.wa_media);
            Some(match (parent, file) {
                (Some(parent), Some(file)) => SecondCopy::Hd { parent, file },
                _ => SecondCopy::Skip,
            })
        }
        T::HEVC_VIDEO_DUAL_UPLOAD | T::MOTION_PHOTO => Some(SecondCopy::Skip),
        _ => None,
    }
}

pub fn live(message: &wa::Message, info: &MessageInfo) -> Option<Incoming> {
    if second_copy(message).is_some() {
        return None;
    }
    let content = content(message)?;
    let source = &info.source;

    let mut lid_pn_pairs = Vec::new();
    if let Some(alt) = &source.sender_alt {
        lid_pn_pairs.push((source.sender.to_non_ad_string(), alt.to_non_ad_string()));
    }
    if !source.is_group
        && let Some(alt) = &source.recipient_alt
    {
        lid_pn_pairs.push((source.chat.to_non_ad_string(), alt.to_non_ad_string()));
    }

    Some(Incoming {
        chat: source.chat.to_non_ad_string(),
        is_group: source.is_group,
        sender: Some(source.sender.to_non_ad_string()),
        push_name: Some(info.push_name.to_string()).filter(|n| !n.is_empty()),
        lid_pn_pairs,
        message: StoredMessage {
            id: info.id.to_string(),
            from_me: source.is_from_me,
            ts_ms: info.timestamp.timestamp_millis(),
            author_jid: None,
            content,
            status: source.is_from_me.then_some(Delivery::Sent),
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
    })
}

/// A message from a history-sync conversation.
pub fn history(chat_id: &str, item: &wa::HistorySyncMsg) -> Option<Incoming> {
    let web = item.message.as_option()?;
    let key = web.key.as_option()?;
    let message = web.message.as_option()?;
    if second_copy(message).is_some() {
        return None;
    }
    let mut content = content(message)?;
    if let Some(poll) = content.poll.as_mut().filter(|p| p.secret.is_none()) {
        poll.secret = encoded(&web.message_secret);
    }
    let id = key.id.clone()?;
    let from_me = key.from_me.unwrap_or(false);
    let is_group = chat_id.ends_with("@g.us");
    let sender = if is_group {
        key.participant.clone().or_else(|| web.participant.clone())
    } else if from_me {
        None
    } else {
        Some(chat_id.to_string())
    };
    let status = from_me.then_some(match web.status {
        Some(WebStatus::READ | WebStatus::PLAYED) => Delivery::Read,
        Some(WebStatus::DELIVERY_ACK) => Delivery::Delivered,
        _ => Delivery::Sent,
    });

    Some(Incoming {
        chat: chat_id.to_string(),
        is_group,
        sender,
        push_name: non_empty(&web.push_name),
        lid_pn_pairs: Vec::new(),
        message: StoredMessage {
            id,
            from_me,
            ts_ms: web.message_timestamp.unwrap_or_default() as i64 * 1000,
            author_jid: None,
            content,
            status,
            reactions: Vec::new(),
            wire: None,
            read_by: Vec::new(),
            receipts: Vec::new(),
            starred: web.starred.unwrap_or(false),
            deleted: None,
            edited_ms: None,
            expires_in: None,
            expires_at_ms: None,
        },
    })
}

#[cfg(test)]
mod card_tests {
    use super::*;

    fn photo(association: Option<wa::message_association::AssociationType>) -> wa::Message {
        let mut info = wa::MessageContextInfo::default();
        if let Some(kind) = association {
            let mut parent = wa::MessageKey::default();
            parent.id = Some("SD1".into());
            let mut link = wa::MessageAssociation::default();
            link.association_type = Some(kind);
            link.parent_message_key = MessageField::some(parent);
            info.message_association = MessageField::some(link);
        }
        let mut image = wa::message::ImageMessage::default();
        image.direct_path = Some("/v/hd".into());
        image.media_key = Some(b"key".to_vec());
        image.file_sha256 = Some(b"hd".to_vec());
        image.file_enc_sha256 = Some(b"enc".to_vec());
        let mut inner = wa::Message::default();
        inner.image_message = MessageField::some(image);
        inner.message_context_info = MessageField::some(info);
        let mut wrapper = wa::message::FutureProofMessage::default();
        wrapper.message = MessageField::some(inner);
        let mut outer = wa::Message::default();
        outer.associated_child_message = MessageField::some(wrapper);
        outer
    }

    #[test]
    fn hd_copies_upgrade_the_message_they_follow() {
        use wa::message_association::AssociationType as T;
        match second_copy(&photo(Some(T::HD_IMAGE_DUAL_UPLOAD))) {
            Some(SecondCopy::Hd { parent, file }) => {
                assert_eq!(parent, "SD1");
                assert_eq!(file.sha256, BASE64.encode(b"hd"));
            }
            other => panic!("not an HD copy: {other:?}"),
        }
        assert!(matches!(second_copy(&photo(Some(T::MOTION_PHOTO))), Some(SecondCopy::Skip)));
        assert!(second_copy(&photo(Some(T::MEDIA_ALBUM))).is_none());
        assert!(second_copy(&photo(None)).is_none());
    }

    #[test]
    fn vcards_give_names_and_numbers() {
        let vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:;Maya;;;\r\nFN:Maya Chen\r\n\
            item1.TEL;waid=351912345678:+351 912 345 678\r\nitem1.X-ABLabel:Mobile\r\n\
            TEL;type=HOME:+1 555 0100\r\nEND:VCARD";
        let (name, phones) = parse_vcard(vcard);
        assert_eq!(name.as_deref(), Some("Maya Chen"));
        assert_eq!(phones.len(), 2);
        assert_eq!(phones[0].wa_id.as_deref(), Some("351912345678"));
        assert_eq!(phones[0].number, "+351 912 345 678");
        assert_eq!(phones[1].wa_id, None);
    }

    #[test]
    fn votes_pick_options_by_hash() {
        let options = vec!["Pizza".to_string(), "Sushi".to_string()];
        let hash = whatsapp_rust::wacore::poll::compute_option_hash("Sushi").to_vec();
        assert_eq!(picked(&options, &[hash, vec![1, 2]]), [1]);
    }
}
