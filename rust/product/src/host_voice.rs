//! Authenticated per-source voice menus on the existing serialized Host owner.
use super::{Host, PeerReply, PhoneSource, RuntimeClock, RuntimeError, voice_menu::*};
use crate::{
    management::access::{Access, Permission},
    voice_storage::{self, MailboxId, Message, MessageId, VoiceStore},
};
use rpt_advanced_core::{
    audio::PcmStreamReader,
    config::resources::{
        candidate::{ResourceId, ResourceKind, ResourceScope},
        profiles::{credentials::CredentialSlot, mailbox::PublicMailbox},
    },
    controller::VoiceCaptureProgress,
    media::PreparedAudio,
    messages::VoicePrompt as Prompt,
    runtime::{GenerationWork, dtmf::DigitEvent},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::management::AnnouncementPublisher as Publish;
type Job = Box<dyn FnOnce() + Send>;

#[path = "unread_voice.rs"]
mod unread;

#[cfg(test)]
#[path = "host_voice_tests.rs"]
mod tests;

#[derive(Eq, PartialEq, Ord, PartialOrd)]
enum Source {
    Rf(String),
    Phone(PhoneSource),
}

#[derive(Clone, Copy)]
enum Destination {
    Mailbox(MailboxId),
    Announcement(Option<ResourceId>, u32),
}

struct Draft {
    destination: Destination,
    audio: PreparedAudio,
}

impl Draft {
    fn prompt(&self) -> Prompt {
        Prompt::Review {
            send: matches!(self.destination, Destination::Mailbox(_)),
        }
    }
}

enum Work {
    Listed(Vec<Message>),
    Clip(MessageId, Vec<f32>),
    Saved,
    Removed,
}

type Outcome = Result<Work, voice_storage::Error>;

enum Stage {
    Login,
    Pin(String),
    Menu,
    Folders,
    Inbox,
    Destination,
    Announcement,
    AnnouncementChoice(usize),
    Interval {
        member: Option<ResourceId>,
        record: bool,
    },
    Record {
        destination: Destination,
        started: bool,
        frames: Vec<f32>,
    },
    Review(Draft),
    Waiting(Permission, mpsc::Receiver<Outcome>),
}

struct PhoneSession {
    source: PhoneSource,
    reply: PeerReply,
}

struct Session {
    local: String,
    port: ResourceId,
    exact: Arc<GenerationWork>,
    phone: Option<PhoneSession>,
    mailbox: Option<MailboxId>,
    authority_revision: u64,
    failures: u8,
    digits: Digits,
    stage: Stage,
    prompt: Option<Receipt>,
    followup: Option<Prompt>,
    playing: Option<(MessageId, Receipt)>,
    inactive_since: u64,
    inbox: Vec<Message>,
    index: usize,
}

impl Session {
    fn cancel_media(&mut self) {
        self.followup = None;
        if let Some(prompt) = self.prompt.take() {
            prompt.cancel();
        }
        if let Some((_, playback)) = self.playing.take() {
            playback.cancel();
        }
    }

    fn accepts_barge_in(&self, symbol: char, back: &str) -> bool {
        if !matches!(
            self.stage,
            Stage::Login | Stage::Menu | Stage::Record { .. } | Stage::Waiting(..)
        ) && ((self.digits.symbols().is_empty() && back.starts_with(symbol))
            || (back.strip_suffix('0') == Some(self.digits.symbols()) && symbol == '0'))
        {
            return true;
        }
        match self.stage {
            Stage::Login | Stage::Pin(_) | Stage::Destination | Stage::Interval { .. } => {
                symbol.is_ascii_digit()
            }
            Stage::Menu => matches!(symbol, '1'..='4'),
            Stage::Folders => matches!(symbol, '1' | '2'),
            Stage::Inbox => matches!(symbol, '1'..='4'),
            Stage::Announcement => matches!(symbol, '0' | '1'),
            Stage::AnnouncementChoice(_) | Stage::Review(_) => matches!(symbol, '1'..='3'),
            Stage::Record { .. } | Stage::Waiting(..) => false,
        }
    }

    fn rf(&self) -> bool {
        self.phone.is_none()
    }

    fn reply(&self) -> Option<&PeerReply> {
        self.phone.as_ref().map(|phone| &phone.reply)
    }
}

#[derive(Default)]
pub(super) struct Voice {
    store: Option<Arc<VoiceStore>>,
    access: Option<Arc<Access>>,
    publish: Option<Publish>,
    worker: Option<mpsc::Sender<Job>>,
    sessions: BTreeMap<Source, Session>,
    notices: unread::Notices,
    authority_revision: Option<u64>,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| time.as_millis().try_into().ok())
        .unwrap_or(0)
}

impl Host {
    /// Share the managed recording store and live account role owner with all keypad sessions.
    pub(crate) fn install_voice_services(
        &mut self,
        store: Arc<VoiceStore>,
        access: Option<Arc<Access>>,
    ) {
        let (sender, receiver) = mpsc::channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        let processors = thread::available_parallelism().map_or(1, |count| count.get());
        let mut started = false;
        #[cfg(test)]
        let refuse_start = tests::REFUSE_STORAGE_WORKERS.replace(false);
        for _ in 0..processors {
            #[cfg(test)]
            if refuse_start {
                continue;
            }
            let receiver = receiver.clone();
            started |= thread::Builder::new()
                .name("rpt-voice-storage".into())
                .spawn(move || {
                    loop {
                        let job = {
                            receiver
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .recv()
                        };
                        match job {
                            Ok(job) => job(),
                            Err(_) => break,
                        }
                    }
                })
                .is_ok();
        }
        if started {
            self.voice.store = Some(store);
            self.voice.access = access;
            self.voice.worker = Some(sender);
        }
    }

    /// Submit recorded announcements to the same transaction owner as HAL edits.
    pub(crate) fn install_voice_announcement_publisher(&mut self, publish: Publish) {
        self.voice.publish = Some(publish);
    }

    fn voice_mailbox(&self, port: ResourceId, binding: MailboxId) -> Option<&PublicMailbox> {
        self.runtime
            .modular_configuration()?
            .scopes
            .get(&ResourceScope::Port(port))?
            .mailboxes
            .effective
            .values()
            .find(|mailbox| mailbox.binding.id == binding)
    }

    pub(super) fn voice_authentication_access(&self) -> Option<Arc<Access>> {
        self.voice.access.clone()
    }

    pub(super) fn voice_account_current(&self, mailbox: &PublicMailbox) -> bool {
        account_current(self.voice.access.as_deref(), mailbox)
    }

    pub(super) fn voice_phone_mailbox_current(
        &self,
        port: ResourceId,
        source: &PhoneSource,
        reply: &PeerReply,
    ) -> bool {
        self.phone_calls
            .mailbox(source, reply)
            .and_then(|mailbox| mailbox.binding)
            .and_then(|id| self.voice_mailbox(port, id))
            .is_some_and(|mailbox| self.voice_account_current(mailbox))
    }

    fn voice_permitted(&self, session: &Session, permission: Permission) -> bool {
        session
            .mailbox
            .and_then(|id| self.voice_mailbox(session.port, id))
            .and_then(|mailbox| mailbox.owner_account)
            .zip(self.voice.access.as_ref())
            .is_some_and(|(owner, access)| {
                access
                    .account_authority(owner)
                    .is_ok_and(|authority| authority.permits(permission, Some(session.port)))
            })
    }

    fn main_voice_prompt(&self, session: &Session) -> Prompt {
        let voice = self.voice_permitted(session, Permission::VoiceMessaging);
        let announcement = self.voice.publish.is_some()
            && self.voice_permitted(session, Permission::AnnouncementManagement);
        if !voice && !announcement && session.rf() {
            Prompt::Unavailable
        } else {
            Prompt::Menu {
                voice,
                announcement,
                phone: !session.rf(),
            }
        }
    }

    fn voice_menu_prompt(&mut self, session: &mut Session) -> Result<(), RuntimeError> {
        self.voice_prompt(session, self.main_voice_prompt(session))
    }

    fn voice_report_and_menu(
        &mut self,
        session: &mut Session,
        report: Prompt,
    ) -> Result<(), RuntimeError> {
        session.stage = Stage::Menu;
        self.voice_prompt(session, report)?;
        session.followup = Some(self.main_voice_prompt(session));
        Ok(())
    }

    fn voice_prompt(&mut self, session: &mut Session, prompt: Prompt) -> Result<(), RuntimeError> {
        session.cancel_media();
        let audio = self.runtime.prepare_voice_menu(&session.local, prompt)?;
        session.prompt = Some(self.voice_output(session, audio)?);
        Ok(())
    }

    fn voice_output(
        &mut self,
        session: &Session,
        audio: Box<dyn PcmStreamReader>,
    ) -> Result<Receipt, RuntimeError> {
        let receipt = Receipt::default();
        if let Some(PhoneSession { source, reply }) = &session.phone {
            self.phone_calls
                .queue_voice_reply(source, reply, audio, receipt.clone())
                .map_err(|_| RuntimeError::Busy)?;
        } else {
            self.runtime.queue_rf_voice(
                &session.local,
                Box::new(Tracked::new(audio, receipt.clone())),
                None,
            )?;
        }
        Ok(receipt)
    }

    fn voice_close(&mut self, session: &mut Session) {
        session.cancel_media();
        if let Some(PhoneSession { source, reply }) = &session.phone {
            let _ = self.phone_calls.finish_voice_recording(source, reply);
        } else {
            self.runtime.isolate_rf_voice(&session.local, false);
        }
    }

    pub(super) fn voice_forget_call(&mut self, source: PhoneSource) {
        if let Some(mut session) = self.voice.sessions.remove(&Source::Phone(source)) {
            self.voice_close(&mut session);
        }
    }

    pub(super) fn voice_mode(
        &mut self,
        local: &str,
        phone: Option<&PeerReply>,
        exit: bool,
        now: u64,
    ) -> Result<(), RuntimeError> {
        let (source, phone) = if let Some(reply) = phone {
            let source = self.current_phone_reply(local, reply)?.clone();
            (
                Source::Phone(source.clone()),
                Some(PhoneSession {
                    source,
                    reply: reply.clone(),
                }),
            )
        } else {
            (Source::Rf(local.into()), None)
        };
        if let Some(mut previous) = self.voice.sessions.remove(&source) {
            self.voice_close(&mut previous);
        }
        if exit {
            return Ok(());
        }
        if self.voice.store.is_none() {
            return Err(RuntimeError::Unavailable);
        }
        let port: ResourceId = local.parse().map_err(|_| RuntimeError::Rejected)?;
        let exact = self
            .runtime
            .node(local)
            .and_then(|node| node.command_work())
            .ok_or(RuntimeError::MissingNode)?;
        let mailbox = if let Some(PhoneSession { source, reply }) = &phone {
            let id = self
                .phone_calls
                .mailbox(source, reply)
                .and_then(|mailbox| mailbox.binding)
                .ok_or(RuntimeError::Rejected)?;
            self.phone_calls
                .detach_radio(source, reply)
                .map_err(|_| RuntimeError::Rejected)?;
            Some(id)
        } else {
            self.runtime.isolate_rf_voice(local, true);
            None
        };
        let stage = if phone.is_some() {
            Stage::Menu
        } else {
            Stage::Login
        };
        let mut session = Session {
            local: local.into(),
            port,
            exact,
            phone,
            mailbox,
            authority_revision: self
                .voice
                .access
                .as_ref()
                .map_or(0, |a| a.authority_revision()),
            failures: 0,
            digits: Digits::default(),
            stage,
            prompt: None,
            followup: None,
            playing: None,
            inactive_since: now,
            inbox: Vec::new(),
            index: 0,
        };
        let result = if session.rf() {
            self.voice_prompt(&mut session, Prompt::Mailbox)
        } else {
            self.voice_menu_prompt(&mut session)
        };
        if result.is_ok() {
            self.voice.sessions.insert(source, session);
        } else {
            self.voice_close(&mut session);
        }
        result
    }

    pub(super) fn voice_after_phone_login(
        &mut self,
        local: &str,
        reply: &PeerReply,
        clock: RuntimeClock,
    ) -> Result<bool, RuntimeError> {
        if self.voice.store.is_none() {
            return Ok(false);
        }
        self.voice_mode(local, Some(reply), false, clock.now_ms)?;
        Ok(true)
    }

    pub(super) fn private_voice_phone_digit(
        &mut self,
        source: &PhoneSource,
        digit: char,
        received: u64,
        clock: RuntimeClock,
    ) -> bool {
        self.voice_input(Source::Phone(source.clone()), Some(digit), received, clock)
    }

    pub(super) fn private_voice_rf_digit(
        &mut self,
        local: &str,
        event: DigitEvent,
        clock: RuntimeClock,
    ) -> bool {
        let source = Source::Rf(local.into());
        match event {
            DigitEvent::Digit { digit, now_ms } => {
                self.voice_input(source, Some(digit), now_ms, clock)
            }
            DigitEvent::Unkey { now_ms } => self.voice_input(source, None, now_ms, clock),
            DigitEvent::Lost => {
                if let Some(session) = self.voice.sessions.get_mut(&source) {
                    session.digits.reset();
                    return true;
                }
                false
            }
        }
    }

    fn voice_input(
        &mut self,
        source: Source,
        symbol: Option<char>,
        received: u64,
        clock: RuntimeClock,
    ) -> bool {
        let Some(mut session) = self.voice.sessions.remove(&source) else {
            return false;
        };
        let Some(settings) = self
            .runtime
            .modular_configuration()
            .and_then(|configuration| configuration.scopes.get(&ResourceScope::Port(session.port)))
        else {
            self.voice_close(&mut session);
            return true;
        };
        let language = &settings.commands.language;
        let terminator = language.terminator;
        let voice_terminator = language.voice_terminator();
        let back = Prompt::back_command(voice_terminator);
        let digit_timeout = language.inactivity_timeout_ms;
        let _ = self.confirm_voice_playback(&mut session, received);
        let expired = session
            .digits
            .expired(received)
            .then(|| session.digits.finish())
            .flatten();
        if let Some(data) = expired {
            if !self.voice_complete(&mut session, &data, clock, true) {
                self.voice_close(&mut session);
                return true;
            }
        }
        let command_boundary = symbol.is_none() || symbol == Some(terminator);
        let menu_boundary = symbol.is_none()
            || symbol == Some(voice_terminator)
            || (command_boundary
                && self
                    .runtime
                    .voice_menu_command(
                        &session.local,
                        session.digits.symbols(),
                        session.reply(),
                        clock.now_ms,
                    )
                    .is_some());
        let data = match symbol {
            Some(symbol) if !menu_boundary => {
                if session.accepts_barge_in(symbol, back) {
                    session.cancel_media();
                    session.inactive_since = received;
                }
                session.digits.digit(symbol, received, digit_timeout);
                None
            }
            Some(_)
                if session.phone.is_some()
                    && matches!(session.stage, Stage::Record { started: true, .. }) =>
            {
                Some(session.digits.finish().unwrap_or_default())
            }
            _ => session.digits.finish(),
        };
        if data.as_ref().is_some_and(|digits| {
            !self.voice_complete(&mut session, digits, clock, command_boundary)
        }) {
            self.voice_close(&mut session);
        } else {
            self.voice.sessions.insert(source, session);
        }
        true
    }

    fn voice_complete(
        &mut self,
        session: &mut Session,
        data: &str,
        clock: RuntimeClock,
        command_boundary: bool,
    ) -> bool {
        let now = clock.now_ms;
        if command_boundary
            && let Some(exit) =
                self.runtime
                    .voice_menu_command(&session.local, data, session.reply(), now)
        {
            if exit {
                return false;
            }
            if matches!(session.stage, Stage::Menu) {
                return self.select_reverse_patch(session).is_err();
            }
            return true;
        }
        if self
            .runtime
            .modular_configuration()
            .and_then(|config| config.scopes.get(&ResourceScope::Port(session.port)))
            .is_some_and(|scope| {
                data == Prompt::back_command(scope.commands.language.voice_terminator())
            })
        {
            session.inactive_since = now;
            return self.voice_back(session).is_ok();
        }
        if !data.bytes().all(|digit| digit.is_ascii_digit()) {
            return true;
        }
        // A completed recording or inbox mutation is indivisible and cannot be submitted twice.
        if matches!(session.stage, Stage::Waiting(..)) {
            return true;
        }
        session.inactive_since = now;
        let result = self.voice_choice(session, data);
        if let Err(error) = result {
            if matches!(error, RuntimeError::Rejected)
                && matches!(session.stage, Stage::Login | Stage::Pin(_))
            {
                session.failures += 1;
                if session.failures >= 3 {
                    return false;
                }
                session.stage = Stage::Login;
                return self.voice_prompt(session, Prompt::Retry).is_ok();
            }
            return self
                .voice_report_and_menu(session, Prompt::Unavailable)
                .is_ok();
        }
        // Selecting reverse patch has queued its media route and ends the menu.
        !(data == "3" && session.reply().is_some_and(PeerReply::phone_media_allowed))
    }

    fn voice_back(&mut self, session: &mut Session) -> Result<(), RuntimeError> {
        let (stage, prompt) = match &session.stage {
            Stage::Pin(_) => (Stage::Login, Prompt::Mailbox),
            Stage::Folders | Stage::Destination | Stage::Announcement => {
                session.stage = Stage::Menu;
                return self.voice_menu_prompt(session);
            }
            Stage::Inbox => (Stage::Folders, Prompt::Folders),
            Stage::AnnouncementChoice(_) => (Stage::Announcement, Prompt::Announcement),
            Stage::Interval { member, .. } => {
                let selection = member.and_then(|member| {
                    self.voice_announcements(session.port)
                        .position(|(id, _)| id == member)
                });
                if let Some(index) = selection {
                    return self.voice_announcement_choice(session, index);
                }
                (Stage::Announcement, Prompt::Announcement)
            }
            Stage::Record { destination, .. } | Stage::Review(Draft { destination, .. }) => {
                let destination = *destination;
                if let Some(PhoneSession { source, reply }) = &session.phone {
                    let _ = self.phone_calls.finish_voice_recording(source, reply);
                } else {
                    self.runtime.stop_rf_voice(&session.local);
                }
                match destination {
                    Destination::Mailbox(_) => (Stage::Destination, Prompt::Destination),
                    Destination::Announcement(member, _) => (
                        Stage::Interval {
                            member,
                            record: true,
                        },
                        Prompt::Interval,
                    ),
                }
            }
            Stage::Login | Stage::Menu | Stage::Waiting(..) => return Ok(()),
        };
        session.stage = stage;
        self.voice_prompt(session, prompt)
    }

    fn select_reverse_patch(&mut self, session: &Session) -> Result<(), RuntimeError> {
        let PhoneSession { source, reply } =
            session.phone.as_ref().ok_or(RuntimeError::Rejected)?;
        if !self.voice_phone_mailbox_current(session.port, source, reply) {
            return Err(RuntimeError::Rejected);
        }
        self.phone_calls
            .attach_radio(source, reply)
            .map_err(|_| RuntimeError::Rejected)
    }

    fn voice_choice(&mut self, session: &mut Session, data: &str) -> Result<(), RuntimeError> {
        match &session.stage {
            Stage::Login if (1..=32).contains(&data.len()) => {
                session.stage = Stage::Pin(data.into());
                self.voice_prompt(session, Prompt::Pin)
            }
            Stage::Pin(number) if (4..=32).contains(&data.len()) => {
                let active = self
                    .runtime
                    .modular_configuration()
                    .ok_or(RuntimeError::Rejected)?;
                let mailbox = active
                    .scopes
                    .get(&ResourceScope::Port(session.port))
                    .and_then(|profile| profile.mailboxes.effective.get(number.as_str()))
                    .ok_or(RuntimeError::Rejected)?;
                let credential = self
                    .radio_preparation
                    .credentials
                    .as_deref()
                    .and_then(|credentials| {
                        credentials.get(mailbox.binding.id, CredentialSlot::Pin)
                    })
                    .and_then(|secret| std::str::from_utf8(secret.expose_bytes()).ok());
                if !self.voice_account_current(mailbox)
                    || !credential.is_some_and(|hash| {
                        rpt_advanced_core::config::verify_mailbox_pin(hash, data)
                    })
                {
                    return Err(RuntimeError::Rejected);
                }
                session.mailbox = Some(mailbox.binding.id);
                session.stage = Stage::Menu;
                self.voice_menu_prompt(session)
            }
            Stage::Menu if data == "3" && !session.rf() => self.select_reverse_patch(session),
            Stage::Menu
                if data == "1" && self.voice_permitted(session, Permission::VoiceMessaging) =>
            {
                session.stage = Stage::Folders;
                self.voice_prompt(session, Prompt::Folders)
            }
            Stage::Menu
                if data == "2" && self.voice_permitted(session, Permission::VoiceMessaging) =>
            {
                session.stage = Stage::Destination;
                self.voice_prompt(session, Prompt::Destination)
            }
            Stage::Menu
                if data == "4"
                    && self.voice.publish.is_some()
                    && self.voice_permitted(session, Permission::AnnouncementManagement) =>
            {
                session.stage = Stage::Announcement;
                self.voice_prompt(session, Prompt::Announcement)
            }
            Stage::Folders if matches!(data, "1" | "2") => {
                let mailbox = session.mailbox.ok_or(RuntimeError::Rejected)?;
                let saved = data == "2";
                self.voice_job(session, Permission::VoiceMessaging, move |store| {
                    let mut messages = store.list(mailbox, unix_ms())?;
                    messages.retain(|item| item.saved == saved);
                    Ok(Work::Listed(messages))
                })
            }
            Stage::Inbox => self.voice_inbox(session, data),
            Stage::Destination => {
                let active = self
                    .runtime
                    .modular_configuration()
                    .ok_or(RuntimeError::Rejected)?;
                let destination = active
                    .scopes
                    .get(&ResourceScope::Port(session.port))
                    .and_then(|profile| profile.mailboxes.effective.get(data))
                    .filter(|mailbox| self.voice_account_current(mailbox))
                    .ok_or(RuntimeError::Rejected)?;
                self.voice_record(session, Destination::Mailbox(destination.binding.id))
            }
            Stage::Announcement if data == "0" => {
                session.stage = Stage::Interval {
                    member: None,
                    record: true,
                };
                self.voice_prompt(session, Prompt::Interval)
            }
            Stage::Announcement if data == "1" => self.voice_announcement_choice(session, 0),
            Stage::AnnouncementChoice(index) if data == "1" => {
                self.voice_announcement_choice(session, index + 1)
            }
            Stage::AnnouncementChoice(index) if matches!(data, "2" | "3") => {
                let (member, _) = self
                    .voice_announcements(session.port)
                    .nth(*index)
                    .ok_or(RuntimeError::Rejected)?;
                session.stage = Stage::Interval {
                    member: Some(member),
                    record: data == "3",
                };
                self.voice_prompt(session, Prompt::Interval)
            }
            Stage::Interval { member, record } => {
                let minutes = data
                    .parse::<u32>()
                    .ok()
                    .filter(|minutes| *minutes != 0)
                    .ok_or(RuntimeError::Rejected)?;
                if *record {
                    self.voice_record(session, Destination::Announcement(*member, minutes))
                } else {
                    let member = member.ok_or(RuntimeError::Rejected)?;
                    let scope = ResourceScope::Port(session.port);
                    let owner = session
                        .mailbox
                        .and_then(|id| self.voice_mailbox(session.port, id))
                        .and_then(|mailbox| mailbox.owner_account)
                        .ok_or(RuntimeError::Rejected)?;
                    let publish = self
                        .voice
                        .publish
                        .as_ref()
                        .ok_or(RuntimeError::Unavailable)?
                        .clone();
                    self.voice_job(session, Permission::AnnouncementManagement, move |_| {
                        publish(owner, scope, Some(member), minutes, Vec::new())?;
                        Ok(Work::Saved)
                    })
                }
            }
            Stage::Record {
                destination,
                started: true,
                ..
            } if data.is_empty() => {
                let destination = *destination;
                let PhoneSession { source, reply } =
                    session.phone.as_ref().ok_or(RuntimeError::Rejected)?;
                let (rate, frames) = self
                    .phone_calls
                    .finish_voice_recording(source, reply)
                    .ok_or(RuntimeError::Rejected)?;
                let draft = Draft {
                    destination,
                    audio: PreparedAudio::new(rate, frames)
                        .map_err(|_| RuntimeError::Preparation)?,
                };
                let prompt = draft.prompt();
                session.stage = Stage::Review(draft);
                self.voice_prompt(session, prompt)
            }
            Stage::Review(draft)
                if !self.voice_permitted(session, draft.destination.permission()) =>
            {
                Err(RuntimeError::Rejected)
            }
            Stage::Review(draft) if data == "1" => {
                let next = draft.prompt();
                let audio = self
                    .runtime
                    .prepare_voice_recording(&session.local, draft.audio.clone())?;
                session.cancel_media();
                session.prompt = Some(self.voice_output(session, audio)?);
                session.followup = Some(next);
                Ok(())
            }
            Stage::Review(draft) if data == "2" => self.voice_record(session, draft.destination),
            Stage::Review(draft) if data == "3" => {
                self.voice_save_recording(session, draft.destination, draft.audio.clone())
            }
            _ => Ok(()),
        }
    }

    fn voice_announcements(&self, port: ResourceId) -> impl Iterator<Item = (ResourceId, &str)> {
        let scope = ResourceScope::Port(port);
        self.runtime
            .modular_configuration()
            .and_then(|active| active.scopes.get(&scope))
            .into_iter()
            .flat_map(|port| &port.media.members)
            .filter(move |((kind, _), (binding, _))| {
                *kind == ResourceKind::Announcement && binding.scope == scope
            })
            .map(|((_, key), (binding, fields))| {
                (
                    binding.id,
                    fields
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(key),
                )
            })
    }

    fn voice_announcement_choice(
        &mut self,
        session: &mut Session,
        index: usize,
    ) -> Result<(), RuntimeError> {
        if !self.voice_permitted(session, Permission::AnnouncementManagement) {
            return Err(RuntimeError::Rejected);
        }
        let count = self.voice_announcements(session.port).count();
        if count == 0 {
            session.stage = Stage::Announcement;
            return self.voice_prompt(session, Prompt::Empty);
        }
        let index = index % count;
        let name = self
            .voice_announcements(session.port)
            .nth(index)
            .ok_or(RuntimeError::Rejected)?
            .1
            .to_owned();
        session.stage = Stage::AnnouncementChoice(index);
        session.cancel_media();
        let audio = self
            .runtime
            .prepare_announcement_choice(&session.local, &name)?;
        session.prompt = Some(self.voice_output(session, audio)?);
        Ok(())
    }

    fn voice_record(
        &mut self,
        session: &mut Session,
        destination: Destination,
    ) -> Result<(), RuntimeError> {
        if !self.voice_permitted(session, destination.permission()) {
            return Err(RuntimeError::Rejected);
        }
        session.stage = Stage::Record {
            destination,
            started: false,
            frames: Vec::new(),
        };
        self.voice_prompt(
            session,
            if session.rf() {
                Prompt::RecordRf
            } else {
                Prompt::RecordPhone
            },
        )
    }

    fn voice_save_recording(
        &mut self,
        session: &mut Session,
        destination: Destination,
        recording: PreparedAudio,
    ) -> Result<(), RuntimeError> {
        let mailbox = session.mailbox.ok_or(RuntimeError::Rejected)?;
        let scope = ResourceScope::Port(session.port);
        let publish = self.voice.publish.clone();
        let owner = self
            .voice_mailbox(session.port, mailbox)
            .and_then(|mailbox| mailbox.owner_account)
            .ok_or(RuntimeError::Rejected)?;
        self.voice_job(session, destination.permission(), move |store| {
            match destination {
                Destination::Mailbox(target) => {
                    store.deposit(
                        target,
                        mailbox,
                        recording.sample_rate_hz(),
                        recording.samples(),
                        unix_ms(),
                    )?;
                }
                Destination::Announcement(member, minutes) => {
                    let bytes = voice_storage::encode_clip(
                        recording.sample_rate_hz(),
                        recording.samples(),
                    )?;
                    publish.ok_or(voice_storage::Error::Unavailable)?(
                        owner, scope, member, minutes, bytes,
                    )?;
                }
            }
            Ok(Work::Saved)
        })
    }

    fn voice_inbox(&mut self, session: &mut Session, data: &str) -> Result<(), RuntimeError> {
        if !self.voice_permitted(session, Permission::VoiceMessaging) {
            return Err(RuntimeError::Rejected);
        }
        let Some(item) = session.inbox.get(session.index) else {
            return self.voice_prompt(session, Prompt::Empty);
        };
        let id = item.id;
        let mailbox = session.mailbox.ok_or(RuntimeError::Rejected)?;
        match data {
            "1" => self.voice_job(session, Permission::VoiceMessaging, move |store| {
                let bytes = store.audio(mailbox, id, unix_ms())?;
                let audio = voice_storage::decode_clip(&bytes, store.maximum_recording_frames())?;
                Ok(Work::Clip(id, audio.samples))
            }),
            "2" => {
                session.index += 1;
                self.voice_prompt(
                    session,
                    if session.index < session.inbox.len() {
                        Prompt::Inbox
                    } else {
                        Prompt::Empty
                    },
                )
            }
            "3" => self.voice_job(session, Permission::VoiceMessaging, move |store| {
                store.save(mailbox, id, unix_ms())?;
                Ok(Work::Removed)
            }),
            "4" => self.voice_job(session, Permission::VoiceMessaging, move |store| {
                store.delete(mailbox, id, unix_ms())?;
                Ok(Work::Removed)
            }),
            _ => Ok(()),
        }
    }

    fn voice_job(
        &mut self,
        session: &mut Session,
        permission: Permission,
        work: impl FnOnce(&VoiceStore) -> Outcome + Send + 'static,
    ) -> Result<(), RuntimeError> {
        let input = self.voice_worker_job(session, permission, work)?;
        session.cancel_media();
        session.stage = Stage::Waiting(permission, input);
        Ok(())
    }

    fn voice_worker_job(
        &mut self,
        session: &Session,
        permission: Permission,
        work: impl FnOnce(&VoiceStore) -> Outcome + Send + 'static,
    ) -> Result<mpsc::Receiver<Outcome>, RuntimeError> {
        let access = self
            .voice
            .access
            .as_ref()
            .ok_or(RuntimeError::Rejected)?
            .clone();
        let mailbox = session
            .mailbox
            .and_then(|id| self.voice_mailbox(session.port, id))
            .and_then(|mailbox| mailbox.owner_account)
            .ok_or(RuntimeError::Rejected)?;
        let store = self
            .voice
            .store
            .as_ref()
            .ok_or(RuntimeError::Unavailable)?
            .clone();
        let worker = self
            .voice
            .worker
            .as_ref()
            .ok_or(RuntimeError::Unavailable)?;
        let port = session.port;
        let (output, input) = mpsc::sync_channel(1);
        let exact = session.exact.clone();
        let reply = session.reply().cloned();
        worker
            .send(Box::new(move || {
                let result = if exact.is_current()
                    && reply.as_ref().is_none_or(|reply| !reply.ended())
                    && access
                        .account_authority(mailbox)
                        .is_ok_and(|authority| authority.permits(permission, Some(port)))
                {
                    work(&store)
                } else {
                    Err(voice_storage::Error::Unavailable)
                };
                let _ = output.send(result);
            }))
            .map_err(|_| RuntimeError::Unavailable)?;
        Ok(input)
    }

    fn confirm_voice_playback(
        &mut self,
        session: &mut Session,
        now: u64,
    ) -> Result<bool, RuntimeError> {
        if session
            .playing
            .as_ref()
            .is_none_or(|(_, receipt)| receipt.pending())
        {
            return Ok(false);
        }
        let (id, receipt) = session.playing.take().expect("complete playback");
        session.inactive_since = now;
        if !receipt.played() {
            return Ok(false);
        }
        let mailbox = session.mailbox.ok_or(RuntimeError::Rejected)?;
        self.voice_worker_job(session, Permission::VoiceMessaging, move |store| {
            store.mark_played(mailbox, id, unix_ms())?;
            Ok(Work::Saved)
        })?;
        Ok(true)
    }

    fn reconcile_voice_call_accounts(&mut self) {
        let Some(access) = &self.voice.access else {
            return;
        };
        let revision = access.authority_revision();
        if self.voice.authority_revision == Some(revision) {
            return;
        }
        self.voice.authority_revision = Some(revision);
        let Some(active) = self.runtime.modular_configuration() else {
            return;
        };
        let retired = self.phone_calls.retain_current(|local, _, mailbox| {
            let Some(mailbox) = mailbox else {
                return true;
            };
            mailbox
                .binding
                .zip(local.parse().ok())
                .and_then(|(id, port)| {
                    active
                        .scopes
                        .get(&ResourceScope::Port(port))?
                        .mailboxes
                        .effective
                        .values()
                        .find(|mailbox| mailbox.binding.id == id)
                })
                .is_some_and(|mailbox| account_current(Some(access), mailbox))
        });
        for call in retired {
            self.retire_phone_source(call);
        }
    }

    pub(super) fn pump_voice(&mut self, clock: RuntimeClock) {
        self.reconcile_voice_call_accounts();
        if let (Some(store), Some(worker)) = (&self.voice.store, &self.voice.worker) {
            self.voice
                .notices
                .pump(&mut self.runtime, store, worker, clock);
        }
        let sessions = std::mem::take(&mut self.voice.sessions);
        for (source, mut session) in sessions {
            if self
                .pump_voice_session(&mut session, clock)
                .unwrap_or(false)
            {
                self.voice.sessions.insert(source, session);
            } else {
                self.voice_close(&mut session);
            }
        }
    }

    fn pump_voice_session(
        &mut self,
        session: &mut Session,
        clock: RuntimeClock,
    ) -> Result<bool, RuntimeError> {
        if !session.exact.is_current() || session.reply().is_some_and(PeerReply::ended) {
            return Ok(false);
        }
        let settings = self
            .runtime
            .modular_configuration()
            .and_then(|active| active.scopes.get(&ResourceScope::Port(session.port)))
            .ok_or(RuntimeError::MissingNode)?;
        let timeout = settings.policy.voice_inactivity_ms;
        if let Some(access) = &self.voice.access {
            let revision = access.authority_revision();
            if revision != session.authority_revision {
                let permission = match session.stage {
                    Stage::Waiting(permission, _) => Some(permission),
                    Stage::Record { destination, .. }
                    | Stage::Review(Draft { destination, .. }) => Some(destination.permission()),
                    Stage::Announcement | Stage::AnnouncementChoice(_) | Stage::Interval { .. } => {
                        Some(Permission::AnnouncementManagement)
                    }
                    Stage::Folders | Stage::Inbox | Stage::Destination => {
                        Some(Permission::VoiceMessaging)
                    }
                    _ => None,
                };
                let attached = session
                    .mailbox
                    .and_then(|id| self.voice_mailbox(session.port, id));
                if attached.is_some_and(|mailbox| !self.voice_account_current(mailbox))
                    || permission
                        .is_some_and(|permission| !self.voice_permitted(session, permission))
                {
                    return Ok(false);
                }
                session.authority_revision = revision;
            }
        }
        if session.digits.expired(clock.now_ms)
            && let Some(digits) = session.digits.finish()
            && !self.voice_complete(session, &digits, clock, true)
        {
            return Ok(false);
        }
        if let Some(prompt) = session.prompt.take_if(|prompt| !prompt.pending()) {
            if !prompt.played() && matches!(session.stage, Stage::Record { started: false, .. }) {
                return Ok(false);
            }
            session.inactive_since = clock.now_ms;
            if prompt.played()
                && let Some(next) = session.followup.take()
            {
                self.voice_prompt(session, next)?;
            }
        }
        if self.confirm_voice_playback(session, clock.now_ms)? {
            self.voice_prompt(session, Prompt::Inbox)?;
        }
        if let Stage::Waiting(_, work) = &session.stage {
            let result = match work.try_recv() {
                Ok(value) => value,
                Err(mpsc::TryRecvError::Empty) => return Ok(true),
                Err(mpsc::TryRecvError::Disconnected) => Err(voice_storage::Error::Unavailable),
            };
            session.inactive_since = clock.now_ms;
            match result {
                Ok(Work::Listed(messages)) => {
                    session.index = 0;
                    session.inbox = messages;
                    session.stage = Stage::Inbox;
                    self.voice_prompt(
                        session,
                        if session.inbox.is_empty() {
                            Prompt::Empty
                        } else {
                            Prompt::Inbox
                        },
                    )?;
                }
                Ok(Work::Clip(id, frames)) => {
                    session.stage = Stage::Inbox;
                    session.playing = Some((
                        id,
                        self.voice_output(session, Box::new(Clip(frames.into_iter())))?,
                    ));
                }
                Ok(Work::Removed) => {
                    session.inbox.remove(session.index);
                    session.stage = Stage::Inbox;
                    self.voice_prompt(
                        session,
                        if session.index < session.inbox.len() {
                            Prompt::Inbox
                        } else {
                            Prompt::Empty
                        },
                    )?;
                }
                Ok(Work::Saved) => {
                    self.voice_report_and_menu(session, Prompt::Saved)?;
                }
                Err(error) => {
                    self.voice_report_and_menu(
                        session,
                        if error == voice_storage::Error::Full {
                            Prompt::Full
                        } else {
                            Prompt::Unavailable
                        },
                    )?;
                }
            }
        }
        if let Stage::Record {
            destination,
            started,
            frames,
        } = &mut session.stage
            && session.prompt.is_none()
        {
            let maximum = self
                .voice
                .store
                .as_ref()
                .ok_or(RuntimeError::Unavailable)?
                .maximum_recording_frames();
            if !*started {
                if let Some(PhoneSession { source, reply }) = &session.phone {
                    self.phone_calls
                        .start_voice_recording(source, reply, maximum)
                        .map_err(|_| RuntimeError::Rejected)?;
                } else {
                    self.runtime.start_rf_voice(&session.local);
                }
                *started = true;
            }
            if session.phone.is_none() {
                let previous = frames.len();
                match self.runtime.drain_rf_voice(&session.local, frames, maximum) {
                    VoiceCaptureProgress::Complete => {
                        let (destination, frames) = (*destination, std::mem::take(frames));
                        let recording = PreparedAudio::new(48_000, frames)
                            .map_err(|_| RuntimeError::Preparation)?;
                        self.voice_save_recording(session, destination, recording)?;
                    }
                    VoiceCaptureProgress::Failed => {
                        session.stage = Stage::Menu;
                        self.voice_prompt(session, Prompt::Unavailable)?;
                    }
                    VoiceCaptureProgress::Pending if frames.len() != previous => {
                        session.inactive_since = clock.now_ms;
                    }
                    VoiceCaptureProgress::Pending => {}
                }
            }
        }
        Ok(!session.rf()
            || session.prompt.is_some()
            || session.playing.is_some()
            || clock.now_ms.saturating_sub(session.inactive_since) < timeout)
    }
}

pub(super) fn account_current(access: Option<&Access>, mailbox: &PublicMailbox) -> bool {
    // Fixtures and configurations without managed accounts still verify a legacy PIN.
    // All managed inbox and announcement operations require an active stable account.
    access.is_none_or(|access| {
        mailbox.owner_account.is_some_and(|owner| {
            access
                .account_authority(owner)
                .is_ok_and(|authority| authority.active())
        })
    })
}

impl Destination {
    fn permission(self) -> Permission {
        match self {
            Self::Mailbox(_) => Permission::VoiceMessaging,
            Self::Announcement(..) => Permission::AnnouncementManagement,
        }
    }
}
