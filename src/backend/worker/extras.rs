//! This fork's extras, each behind its own setting:
//!
//! - **Chat commands.** `!sticker` on a photo or video (as its caption, or
//!   in a reply to it) answers with a sticker of it; `!sticker-audio` on a
//!   video answers with an animated sticker that plays the video's sound;
//!   `!help` lists the commands. Only messages from this account run them,
//!   unless the account lets anyone in its chats run them.
//! - **Keeping hidden messages.** A message its sender deletes for everyone
//!   keeps what it said, marked deleted, and view-once photos, videos and
//!   audio stay to be seen here any number of times, marked view once. Both
//!   need WhatsApp to have sent this device the message: a view-once message
//!   that reached it as a bare placeholder has nothing to keep.
//! - **History sync check.** What the phone's history upload did, for the
//!   button in Settings.

use super::*;
use crate::model::Kept;

/// How long after a phone that said 100% last sent a chunk its upload still
/// counts as running: an iPhone sends background chunks for a while after.
pub(super) const UPLOAD_SETTLE: Duration = Duration::from_secs(2 * 60);
/// How old a command may be when it arrives: older ones were replayed by a
/// reconnect or history and already answered, or are stale.
const COMMAND_FRESHNESS: i64 = 3 * 60;
/// The longest stretch of a video a sticker plays.
const STICKER_SECONDS: u64 = 8;
/// Frames a second in an animated sticker.
const STICKER_FPS: u32 = 12;

/// This fork's extra behaviours, from the account's settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extras {
    /// `!sticker`, `!sticker-audio` and `!help` answer in the chat.
    pub sticker_commands: bool,
    /// Others in this account's chats may run the commands too.
    pub commands_from_others: bool,
    /// Deleted and view-once messages stay, marked.
    pub keep_hidden: bool,
}

/// What the phone's history upload did since this link connected.
#[derive(Debug, Default)]
pub(super) struct HistoryWatch {
    pub chunks: u32,
    pub progress: Option<u32>,
    pub last: Option<Instant>,
    pub held: u32,
    pub failed: u32,
}

impl HistoryWatch {
    pub fn chunk(&mut self, progress: Option<u32>) {
        self.chunks += 1;
        self.last = Some(Instant::now());
        if let Some(progress) = progress {
            self.progress = Some(progress.min(100));
        }
    }

    /// Whether the phone said it sent everything.
    pub fn complete(&self) -> bool {
        self.progress.is_some_and(|progress| progress >= 100)
    }
}

/// A chat command, read from a message's text or caption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChatCommand {
    Help,
    Sticker,
    StickerAudio,
}

impl ChatCommand {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "!help" | "!ajuda" => Some(Self::Help),
            "!sticker" | "!s" | "!figurinha" => Some(Self::Sticker),
            "!sticker-audio" | "!sticker-som" | "!sa" => Some(Self::StickerAudio),
            _ => None,
        }
    }
}

/// The reply to `!help`.
pub(super) const HELP: &str = "*Comandos do ZapFast*\n\
\n\
*!sticker* — na legenda de uma foto ou vídeo, ou respondendo a uma, vira figurinha (vídeo vira figurinha animada, sem som).\n\
*!sticker-audio* — o mesmo com um vídeo, e a figurinha toca o som do vídeo.\n\
*!help* — mostra esta lista.";

/// The text or caption a command is read from.
fn command_text(content: &Content) -> Option<&str> {
    match content {
        Content::Text { text, .. } => Some(text),
        Content::Image { caption, .. } | Content::Video { caption, .. } => caption.as_deref(),
        _ => None,
    }
}

/// Whether `content` is something a sticker can be made of.
fn sticker_source(content: &Content) -> bool {
    matches!(content, Content::Image { .. } | Content::Video { .. })
}

/// A view-once message's own photo, video or audio, when it reached this
/// device with the keys to download it.
pub(super) fn view_once_content(message: &wa::Message) -> Option<Content> {
    let base = message.get_base_message();
    let keyed = |key: &Option<Vec<u8>>, path: &Option<String>, url: &Option<String>| {
        key.as_ref().is_some_and(|key| !key.is_empty())
            && (path.as_ref().is_some_and(|path| !path.is_empty())
                || url.as_ref().is_some_and(|url| !url.is_empty()))
    };
    let downloadable = if let Some(image) = base.image_message.as_option() {
        keyed(&image.media_key, &image.direct_path, &image.url)
    } else if let Some(video) = base.video_message.as_option() {
        keyed(&video.media_key, &video.direct_path, &video.url)
    } else if let Some(audio) = base.audio_message.as_option() {
        keyed(&audio.media_key, &audio.direct_path, &audio.url)
    } else {
        false
    };
    if !downloadable {
        return None;
    }
    classify_base(base).filter(|content| crate::model::OnceMedia::of(content).is_some())
}

impl Worker {
    /// Whether a message delivered now may run a command.
    fn may_command(&self, from_me: bool, timestamp: i64) -> bool {
        self.extras.sticker_commands
            && (from_me || self.extras.commands_from_others)
            && (crate::util::now() - timestamp).abs() <= COMMAND_FRESHNESS
    }

    /// Runs the command a newly filed message carries, if any. `quoted` is
    /// the message it replies to.
    pub(super) fn run_chat_command(
        &mut self,
        chat: &str,
        id: &str,
        from_me: bool,
        timestamp: i64,
        content: &Content,
        quoted: Option<&str>,
    ) {
        let Some(command) = command_text(content).and_then(ChatCommand::parse) else {
            return;
        };
        if !self.may_command(from_me, timestamp) {
            return;
        }
        let reply = Some(crate::model::ReplyTarget::from(id.to_owned()));
        log::info!("chat command {command:?}");
        match command {
            ChatCommand::Help => self.command_reply(chat, HELP.to_owned(), reply),
            ChatCommand::Sticker | ChatCommand::StickerAudio => {
                let source = if sticker_source(content) {
                    Some(id.to_owned())
                } else {
                    quoted.map(str::to_owned).filter(|quoted| {
                        self.archive
                            .message(chat, quoted)
                            .ok()
                            .flatten()
                            .is_some_and(|row| sticker_source(&row.content))
                    })
                };
                let Some(source) = source else {
                    self.command_reply(
                        chat,
                        "Mande *!sticker* na legenda de uma foto ou vídeo, ou responda a uma foto ou vídeo com *!sticker*.".to_owned(),
                        reply,
                    );
                    return;
                };
                self.make_command_sticker(
                    chat.to_owned(),
                    source,
                    command == ChatCommand::StickerAudio,
                    reply,
                );
            }
        }
    }

    /// A command typed in this app's composer: it has no id yet, so its
    /// answer quotes the message it replied to, if any.
    pub(super) fn run_typed_command(
        &mut self,
        chat: &str,
        text: &str,
        quoting: Option<&crate::model::ReplyTarget>,
    ) {
        let quoted = quoting
            .filter(|target| target.chat.is_none())
            .map(|target| target.id.clone());
        let Some(command) = ChatCommand::parse(text) else {
            return;
        };
        if !self.extras.sticker_commands {
            return;
        }
        match command {
            ChatCommand::Help => self.command_reply(chat, HELP.to_owned(), None),
            ChatCommand::Sticker | ChatCommand::StickerAudio => {
                let source = quoted.filter(|quoted| {
                    self.archive
                        .message(chat, quoted)
                        .ok()
                        .flatten()
                        .is_some_and(|row| sticker_source(&row.content))
                });
                match source {
                    Some(source) => {
                        let reply = Some(crate::model::ReplyTarget::from(source.clone()));
                        self.make_command_sticker(
                            chat.to_owned(),
                            source,
                            command == ChatCommand::StickerAudio,
                            reply,
                        );
                    }
                    None => self.command_reply(
                        chat,
                        "Responda a uma foto ou vídeo com *!sticker*, ou mande *!sticker* na legenda dela.".to_owned(),
                        None,
                    ),
                }
            }
        }
    }

    fn command_reply(&self, chat: &str, text: String, quoting: Option<crate::model::ReplyTarget>) {
        let _ = self.commands.send(Command::SendText {
            chat: chat.to_owned(),
            text,
            quoting,
            mentions: Vec::new(),
            preview: None,
        });
    }

    /// Fetches the photo or video `source` and makes its sticker off the
    /// worker, then sends it as an answer to `reply`.
    fn make_command_sticker(
        &mut self,
        chat: ChatId,
        source: String,
        sound: bool,
        reply: Option<crate::model::ReplyTarget>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Ok(Some(row)) = self.archive.message(&chat, &source) else {
            return;
        };
        let video = matches!(row.content, Content::Video { .. });
        if sound && !video {
            self.command_reply(
                &chat,
                "*!sticker-audio* precisa de um vídeo com som. Para uma foto, use *!sticker*."
                    .to_owned(),
                reply,
            );
            return;
        }
        let Some(media) = row.content.media().cloned() else {
            return;
        };
        let dir = self.dirs.media_cache_dir();
        let local = media.path.clone().filter(|path| path.is_file());
        let path = local
            .clone()
            .unwrap_or_else(|| media_path(&dir, &chat, &source, &media.mime, None));
        let downloadable: Option<Box<dyn Downloadable>> = if local.is_some() || path.is_file() {
            None
        } else {
            let raw = self.archive.raw(&chat, &source).ok().flatten();
            let message = raw.and_then(|raw| wa::Message::decode_from_slice(&raw).ok());
            let Some(message) = message else {
                self.command_reply(
                    &chat,
                    "Não achei essa mídia para fazer a figurinha.".to_owned(),
                    reply,
                );
                return;
            };
            let base = message.get_base_message();
            if let Some(image) = base.image_message.as_option() {
                Some(Box::new(image.clone()))
            } else if let Some(video) = base
                .video_message
                .as_option()
                .or(base.ptv_message.as_option())
            {
                Some(Box::new(video.clone()))
            } else {
                None
            }
        };
        let commands = self.commands.clone();
        tokio::spawn(async move {
            let result = async {
                let path = match downloadable {
                    Some(downloadable) => {
                        download_attachment(
                            &client,
                            downloadable.as_ref(),
                            &dir,
                            &path,
                            ATTACHMENT_DOWNLOAD_LIMIT,
                        )
                        .await?
                    }
                    None => path,
                };
                let made = tokio::task::spawn_blocking({
                    let path = path.clone();
                    let dir = dir.clone();
                    let source = source.clone();
                    move || build_command_sticker(&path, video, sound, &dir, &source)
                })
                .await
                .map_err(|error| error.to_string())??;
                Ok::<_, String>(made)
            }
            .await;
            match result {
                Ok((sticker, sound)) => {
                    let _ = commands.send(Command::SendCommandSticker {
                        chat,
                        sticker,
                        sound,
                        quoting: reply,
                    });
                }
                Err(error) => {
                    log::warn!("chat command sticker failed: {error}");
                    let _ = commands.send(Command::SendText {
                        chat,
                        text: format!("Não consegui fazer a figurinha: {error}"),
                        quoting: reply,
                        mentions: Vec::new(),
                        preview: None,
                    });
                }
            }
        });
    }

    /// Sends a sticker a command made, with its sound when it has one.
    pub(super) fn send_command_sticker(
        &mut self,
        chat: ChatId,
        sticker: PathBuf,
        sound: Option<(PathBuf, u32)>,
        quoting: Option<crate::model::ReplyTarget>,
    ) {
        let Some((sound, seconds)) = sound else {
            self.send_sticker(chat, sticker, quoting);
            return;
        };
        let quote = self.quote_target(&chat, quoting.as_ref()).ok().flatten();
        let Some(client) = self.connected_client() else {
            return;
        };
        let commands = self.commands.clone();
        let dir = self.dirs.media_cache_dir();
        let me = self.me();
        tokio::spawn(async move {
            let outcome = async {
                let bytes = tokio::fs::read(&sticker)
                    .await
                    .map_err(|error| error.to_string())?;
                let audio = tokio::fs::read(&sound)
                    .await
                    .map_err(|error| error.to_string())?;
                let mut prepared = prepare_sticker(&client, bytes).await?;
                let upload = client
                    .upload(audio.clone(), MediaType::Audio, UploadOptions::default())
                    .await
                    .map_err(|error| error.to_string())?;
                let mut message = audio_message(upload, audio.len() as u64, seconds);
                message.ptt = Some(false);
                let shown = attach_quote(&mut prepared.message, quote)?;
                add_sticker_sound(&mut prepared.message, message);
                if let Content::Sticker { sound, .. } = &mut prepared.content {
                    *sound = Some(crate::model::StickerSound {
                        seconds: Some(seconds),
                        ..Default::default()
                    });
                }
                let (mut row, raw) =
                    file_outbound(&client, &chat, &me, &dir, prepared, None, Vec::new()).await?;
                row.quoted = shown;
                Ok::<_, String>((row, raw))
            }
            .await;
            let _ = tokio::fs::remove_file(&sound).await;
            match outcome {
                Ok((row, raw)) => {
                    let _ = commands.send(Command::Outbound {
                        chat,
                        row: Box::new(row),
                        raw,
                        turn: None,
                    });
                }
                Err(error) => {
                    let _ = commands.send(Command::Sent {
                        chat,
                        id: String::new(),
                        error: Some(format!("Could not send the sticker: {error}")),
                    });
                }
            }
        });
    }

    /// Keeps a message its sender deleted for everyone, when the account
    /// asked to: marks it and leaves its content, files and keys. True when
    /// it was kept, and the revoke must not touch it.
    pub(super) fn keep_revoked(&self, chat: &str, id: &str) -> bool {
        if !self.extras.keep_hidden {
            return false;
        }
        let Ok(Some(old)) = self.archive.message(chat, id) else {
            return false;
        };
        if old.from_me
            || matches!(
                old.content,
                Content::Revoked
                    | Content::DisappearingTimer { .. }
                    | Content::Call { .. }
                    | Content::Unsupported { .. }
            )
        {
            return false;
        }
        if let Err(error) = self.archive.mark_kept(chat, id, Kept::Deleted) {
            log::warn!("could not keep a deleted message: {error}");
            return false;
        }
        self.emit(Event::KeptChanged {
            chat: chat.to_owned(),
            message: id.to_owned(),
            kept: Kept::Deleted,
        });
        self.emit_message(chat, id);
        true
    }

    /// Files a view-once message's own media as kept, and fetches it now:
    /// the server lets it go once it is opened on the phone.
    pub(super) fn keep_view_once(&mut self, chat: &str, id: &str) {
        if let Err(error) = self.archive.mark_kept(chat, id, Kept::ViewOnce) {
            log::warn!("could not keep a view-once message: {error}");
            return;
        }
        self.emit(Event::KeptChanged {
            chat: chat.to_owned(),
            message: id.to_owned(),
            kept: Kept::ViewOnce,
        });
        self.download_media(chat.to_owned(), id.to_owned(), None, true);
    }

    /// Whether `content` is a view-once placeholder that should show its
    /// media instead, and that media.
    pub(super) fn unwrap_view_once(
        &self,
        message: &wa::Message,
        content: &Content,
    ) -> Option<Content> {
        (self.extras.keep_hidden && matches!(content, Content::PhoneOnly { once: Some(_), .. }))
            .then(|| view_once_content(message))
            .flatten()
    }

    /// The account turned keeping on: view-once placeholders already filed
    /// whose message carries its keys show their media, if the server still
    /// has it.
    pub(super) fn revive_view_once(&mut self) {
        let rows = match self.archive.media_with_raw() {
            Ok(rows) => rows,
            Err(error) => {
                log::warn!("could not read archived view-once messages: {error}");
                return;
            }
        };
        let mut revived = Vec::new();
        for (chat, id, raw) in rows {
            let Ok(message) = wa::Message::decode_from_slice(&raw) else {
                continue;
            };
            if !message.is_view_once() {
                continue;
            }
            let Some(content) = view_once_content(&message) else {
                continue;
            };
            let Ok(Some(existing)) = self.archive.message(&chat, &id) else {
                continue;
            };
            if !matches!(existing.content, Content::PhoneOnly { .. }) {
                continue;
            }
            if let Ok(true) = self
                .archive
                .set_content(&chat, &id, &content, existing.edited)
            {
                revived.push((chat, id));
            }
        }
        if revived.is_empty() {
            return;
        }
        log::info!("showing {} kept view-once messages", revived.len());
        for (chat, id) in revived {
            self.keep_view_once(&chat, &id);
            self.emit_message(&chat, &id);
        }
        self.emit_chats();
    }

    /// Applies new settings, catching up on what turning one on changes.
    pub(super) fn set_extras(&mut self, extras: Extras) {
        let keeping = !self.extras.keep_hidden && extras.keep_hidden;
        self.extras = extras;
        if keeping {
            self.revive_view_once();
        }
    }

    /// The kept messages of a chat, for the labels on their bubbles.
    pub(super) fn emit_kept(&self, chat: &str) {
        match self.archive.kept_in(chat) {
            Ok(marks) => self.emit(Event::Kept {
                chat: chat.to_owned(),
                marks,
            }),
            Err(error) => log::warn!("could not read kept messages: {error}"),
        }
    }

    /// Tells Settings what the phone's history upload did.
    pub(super) fn report_history_sync(&self) {
        let watch = &self.history_watch;
        self.emit(Event::SyncReport(crate::model::SyncReport {
            chunks: watch.chunks,
            progress: watch.progress,
            last_chunk_secs: watch.last.map(|last| last.elapsed().as_secs()),
            holding: self.phone_uploading(),
            held: watch.held,
            failed: watch.failed,
            connected: matches!(self.status, LinkStatus::Connected),
        }));
    }
}

/// An uploaded OGG/Opus sound as the audio of a sticker.
fn audio_message(
    upload: whatsapp_rust::upload::UploadResponse,
    length: u64,
    seconds: u32,
) -> wa::message::AudioMessage {
    let mut audio = wa::message::AudioMessage::default();
    audio.url = Some(upload.url);
    audio.direct_path = Some(upload.direct_path);
    audio.media_key = Some(upload.media_key.to_vec());
    audio.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
    audio.file_sha256 = Some(upload.file_sha256.to_vec());
    audio.file_length = Some(upload.file_length.max(length));
    audio.media_key_timestamp = Some(upload.media_key_timestamp);
    audio.mimetype = Some("audio/ogg; codecs=opus".to_owned());
    audio.seconds = Some(seconds);
    audio
}

/// Puts a sound in a sticker message, making it an audio sticker.
///
/// WhatsApp's own apps wrap an audio sticker in `audioStickerMessage`, but
/// the protocol library this build uses does not see a sticker inside that
/// wrapper when sending (oxidezap/whatsapp-rust#2110 came later), so the
/// stanza would leave without its media type and the server would drop it.
/// The sound goes in the sticker itself, where the wrapper keeps it too.
fn add_sticker_sound(message: &mut wa::Message, audio: wa::message::AudioMessage) {
    use wa::__buffa::oneof::message::sticker_message::Audio;
    if let Some(sticker) = message.sticker_message.as_option_mut() {
        sticker.audio = Some(Audio::from(audio));
    }
}

/// Makes the sticker for a command from the downloaded file at `path`:
/// the WebP's path and, for `sound`, the OGG/Opus sound's and its length.
fn build_command_sticker(
    path: &Path,
    video: bool,
    sound: bool,
    dir: &Path,
    source: &str,
) -> Result<(PathBuf, Option<(PathBuf, u32)>), String> {
    let limit = Duration::from_secs(STICKER_SECONDS);
    let webp = if video {
        let frames: Vec<(Duration, image::RgbaImage)> =
            crate::video::sticker_frames(path, limit, 512, STICKER_FPS)?
                .into_iter()
                .filter_map(|(at, frame)| {
                    let [width, height] = frame.size;
                    let bytes: Vec<u8> = frame
                        .pixels
                        .iter()
                        .flat_map(|pixel| pixel.to_array())
                        .collect();
                    image::RgbaImage::from_raw(width as u32, height as u32, bytes)
                        .map(|image| (at, image))
                })
                .collect();
        super::super::sticker_maker::animated(&frames)?
    } else {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        super::super::sticker_maker::fitted(&bytes)?
    };
    let safe: String = source
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(40)
        .collect();
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let sticker = dir.join(format!("command-sticker-{safe}.webp"));
    std::fs::write(&sticker, &webp).map_err(|error| error.to_string())?;
    if !sound {
        return Ok((sticker, None));
    }
    let Some((samples, channels, rate)) = crate::video::sticker_sound(path, limit)? else {
        return Err("esse vídeo não tem som".to_owned());
    };
    let mono = crate::voice::mono_at_rate(&samples, channels, rate);
    if mono.is_empty() {
        return Err("esse vídeo não tem som".to_owned());
    }
    let seconds = (mono.len() as u64)
        .div_ceil(u64::from(crate::voice::RATE))
        .max(1) as u32;
    let ogg = crate::voice::encode(&mono)?;
    let sound = dir.join(format!("command-sticker-{safe}.ogg"));
    std::fs::write(&sound, &ogg).map_err(|error| error.to_string())?;
    Ok((sticker, Some((sound, seconds))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_read_whole_and_ignoring_case() {
        assert_eq!(ChatCommand::parse("!sticker"), Some(ChatCommand::Sticker));
        assert_eq!(
            ChatCommand::parse("  !STICKER \n"),
            Some(ChatCommand::Sticker)
        );
        assert_eq!(
            ChatCommand::parse("!sticker-audio"),
            Some(ChatCommand::StickerAudio)
        );
        assert_eq!(ChatCommand::parse("!help"), Some(ChatCommand::Help));
        assert_eq!(ChatCommand::parse("!sticker please"), None);
        assert_eq!(ChatCommand::parse("sticker"), None);
        // The help text names the commands without being one itself.
        assert_eq!(ChatCommand::parse(HELP), None);
    }

    #[test]
    fn an_audio_sticker_reads_back_as_a_sticker_with_its_sound() {
        let mut sticker = wa::message::StickerMessage::default();
        sticker.mimetype = Some("image/webp".to_owned());
        sticker.is_animated = Some(true);
        let mut message = wa::Message::default();
        message.sticker_message = MessageField::some(sticker);
        let mut audio = wa::message::AudioMessage::default();
        audio.mimetype = Some("audio/ogg; codecs=opus".to_owned());
        audio.seconds = Some(4);
        add_sticker_sound(&mut message, audio);
        assert_eq!(
            whatsapp_rust::wacore::send::media_type_from_message(&message),
            Some("sticker"),
            "the stanza names the sticker, or the server drops it"
        );
        assert!(matches!(
            classify(&message),
            Some(Content::Sticker { animated: true, sound: Some(sound), .. })
                if sound.seconds == Some(4)
        ));
    }

    #[test]
    fn a_view_once_photo_with_its_keys_is_kept_and_one_without_is_not() {
        let photo = |keyed: bool| {
            let mut image = wa::message::ImageMessage::default();
            image.mimetype = Some("image/jpeg".to_owned());
            image.view_once = Some(true);
            if keyed {
                image.media_key = Some(vec![1; 32]);
                image.direct_path = Some("/v/t62/photo".to_owned());
            }
            let mut inner = wa::Message::default();
            inner.image_message = MessageField::some(image);
            let mut wrapper = wa::message::FutureProofMessage::default();
            wrapper.message = MessageField::some(inner);
            let mut message = wa::Message::default();
            message.view_once_message_v2 = MessageField::some(wrapper);
            message
        };
        assert!(matches!(
            classify(&photo(true)),
            Some(Content::PhoneOnly { once: Some(_), .. })
        ));
        assert!(matches!(
            view_once_content(&photo(true)),
            Some(Content::Image { .. })
        ));
        assert_eq!(view_once_content(&photo(false)), None);
    }

    #[test]
    fn a_watch_waits_longer_before_the_phone_says_it_is_done() {
        let mut watch = HistoryWatch::default();
        watch.chunk(Some(40));
        assert!(!watch.complete());
        watch.chunk(Some(100));
        assert!(watch.complete());
        watch.chunk(None);
        assert!(watch.complete(), "a later chunk without progress keeps it");
        assert_eq!(watch.chunks, 3);
    }

    /// The real conversion, on the videos in the repository: an animated
    /// sticker within WhatsApp's limit, and for a video with sound an
    /// OGG/Opus file a voice player reads back.
    #[test]
    fn a_video_becomes_an_animated_sticker_with_its_sound() {
        let dir = tempfile::tempdir().unwrap();
        let mut with_sound = 0;
        for name in [
            "tests/fixtures/video/sample.mp4",
            "assets/demo/videos/note.mp4",
            "assets/demo/videos/launch.mp4",
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
            let (sticker, _) = build_command_sticker(&path, true, false, dir.path(), "plain")
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let webp = std::fs::read(&sticker).unwrap();
            assert!(webp.len() <= 1024 * 1024, "{name}: {} bytes", webp.len());
            let decoder =
                image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(&webp)).unwrap();
            assert_eq!(
                image::ImageDecoder::dimensions(&decoder),
                (512, 512),
                "{name}"
            );
            if crate::video::sticker_sound(&path, Duration::from_secs(1))
                .ok()
                .flatten()
                .is_some()
            {
                let (_, sound) =
                    build_command_sticker(&path, true, true, dir.path(), "loud").unwrap();
                let (sound, seconds) = sound.expect("a sound file");
                let samples = crate::voice::decode(&std::fs::read(sound).unwrap()).unwrap();
                assert!(!samples.is_empty(), "{name}: the sound decodes");
                assert!((1..=8).contains(&seconds), "{name}: {seconds} s");
                with_sound += 1;
            }
        }
        assert!(with_sound > 0, "at least one fixture has sound to test");
    }
}
