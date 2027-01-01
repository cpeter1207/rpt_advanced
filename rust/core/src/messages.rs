//! Fluent-backed bounded messages, prepared on control for their explicit audience.

/// Native Fluent parsing and composition boundaries for modular configuration.
pub mod patterns;
mod prewarm;
/// Configuration preparation of native Fluent locale overlays.
pub mod projection;

mod provider;
use crate::schedule::{CivilTime, Weekday};
use provider::{Handle, api, check, view};
use std::{borrow::Cow, collections::BTreeMap};
#[cfg(test)]
#[path = "../../test-support/english.rs"]
mod fixture;
#[cfg(test)]
pub(crate) use fixture::ENGLISH;

pub(crate) const MAX_MESSAGE_BYTES: usize = 127;
/// Count audible source bytes without charging internal speech-assembly separators.
pub(crate) fn speech_text_bytes(text: &str) -> usize {
    text.chars()
        .filter(|ch| {
            !matches!(
                ch,
                '\u{2062}' | '\u{2063}' | '\u{2066}' | '\u{2067}' | '\u{2068}' | '\u{2069}'
            )
        })
        .map(char::len_utf8)
        .sum()
}

const ATTRIBUTES: [&str; 3] = ["text", "tts", "morse"];

/// A typed built-in message request; callers cannot select arbitrary Fluent IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    /// Terminal result of the initiating station's outgoing call, without destination or SIP reason text.
    PhoneDialFailure {
        /// Final INVITE response, or zero for a local/provider failure.
        status: u32,
    },
    /// Credential-free prompt prepared exclusively for an exact private call.
    PhoneAuthentication {
        /// Login/result stage; no caller-supplied digits can enter the catalog.
        prompt: PhoneAuthenticationPrompt,
    },
    /// Credential-free RF or telephone voice navigation prompt.
    VoiceMenu {
        /// Menu stage.
        prompt: VoicePrompt,
        /// Localized name of the active DTMF terminator.
        terminator: &'a str,
        /// Localized name of the first digit in the Back command.
        back: &'a str,
    },
    /// Name and operations of a periodic announcement.
    VoiceAnnouncementChoice {
        /// Configured display name.
        name: &'a str,
        /// Localized name of the active DTMF terminator.
        terminator: &'a str,
        /// Localized name of the first digit in the Back command.
        back: &'a str,
    },
    /// Current count for a configured mailbox owner's call sign.
    VoiceUnread {
        /// Localized station identity.
        callsign: &'a str,
        /// Number of unread messages.
        count: usize,
    },
    /// Fixed outcome of a local or caller command without supplied digits or credentials.
    OperationResult {
        /// One of the credential-free confirmation or failure states.
        result: OperationResult,
    },
    /// Explain a denied or expired source-owned command expansion without its digits.
    DtmfMacroStopped,
    /// No keypad symbols were received during a local pad test.
    PadTestEmpty,
    /// Report discarded symbols before reading back the retained prefix.
    PadTestOverflow,
    /// One keypad symbol, localized independently for each output form.
    DtmfSymbol {
        /// Conventional DTMF symbol.
        symbol: char,
    },
    /// Report that no peers are connected.
    NoLinks,
    /// Summarize connected peer count, the first peer, and its mode.
    LinkStatus {
        /// Number of non-retiring connected peers.
        count: usize,
        /// First peer in the current link status.
        peer: &'a str,
        /// Mode key selected by the core.
        mode: LinkDisplayMode,
    },
    /// Report that no peer has keyed the node yet.
    LastKeyedNone,
    /// Report the last peer that keyed the node.
    LastKeyed {
        /// Last keyed peer identity.
        peer: &'a str,
    },
    /// Announce a direct peer connection.
    PeerConnectedLocal {
        /// Peer whose connection was accepted.
        peer: &'a str,
    },
    /// Announce a direct peer disconnection.
    PeerDisconnectedLocal {
        /// Peer whose connection ended.
        peer: &'a str,
    },
    /// Announce a third-party connection.
    PeerConnectedThirdParty {
        /// First node in the connection pair.
        first: &'a str,
        /// Second node in the connection pair.
        second: &'a str,
    },
    /// Announce a third-party disconnection.
    PeerDisconnectedThirdParty {
        /// First node in the connection pair.
        first: &'a str,
        /// Second node in the connection pair.
        second: &'a str,
    },
    /// Return the localized daypart greeting.
    Greeting {
        /// Daypart rendered from the catalog.
        daypart: Daypart,
    },
    /// Return the localized weekday name for an existing custom-template value.
    DayOfWeek {
        /// Weekday from the captured local civil time.
        day: Weekday,
    },
    /// Announce the time with localized wording and a separately generated clock value.
    TimeAnnouncement {
        /// Display/status greeting.
        greeting_text: &'a str,
        /// Spoken greeting.
        greeting_tts: &'a str,
        /// Formatted clock text.
        time: &'a str,
    },
    /// Explain a rejected topology loop.
    LoopRejected {
        /// Node whose proposed connection would create a topology loop.
        node: &'a str,
    },
    /// Explain that the destination protocol has no remote-command route.
    RemoteCommandUnsupported {
        /// Requested remote node's canonical operator alias.
        node: &'a str,
    },
    /// Announce the initially selected member of a named priority group.
    PriorityGroupSelected {
        /// Configured group display name.
        group: &'a str,
        /// Selected node identity.
        peer: &'a str,
    },
    /// Announce that no member of a priority group is reachable.
    PriorityGroupUnavailable {
        /// Configured group display name.
        group: &'a str,
    },
    /// Warn about a scheduled link change.
    ScheduledLinkChange {
        /// Effective group name or exact remote node identity.
        target: &'a str,
        /// True before connection, false before disconnection.
        connecting: bool,
        /// Localized remaining-time phrase.
        time_remaining: &'a str,
    },
    /// Report the elapsed transmitter watchdog duration.
    RepeaterTimedOut {
        /// Localized elapsed-duration phrase for this output form.
        duration: &'a str,
    },
    /// Announce that every receive input has cleared after a transmitter timeout.
    RepeaterTimeoutCleared,
    /// Format one nonzero duration component, or zero seconds.
    DurationPart {
        /// Whole number of the selected units.
        count: u64,
        /// Unit selected by the duration formatter.
        unit: DurationUnit,
    },
    /// Report the retained receive burst's peak and RMS levels.
    ParrotLevels {
        /// Peak dBFS rounded to the nearest integer.
        peak_dbfs: i32,
        /// RMS dBFS rounded to the nearest integer.
        rms_dbfs: i32,
    },
}

/// Private login wording; no account, mailbox or credential arguments are accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhoneAuthenticationPrompt {
    /// Ask every admitted caller for the mailbox number only.
    Login,
    /// Ask for the numeric password after the completed mailbox field.
    Password,
    /// Generic failure, without revealing whether a mailbox exists.
    Retry,
    /// Confirm ordinary private access; this never promises node unlock.
    Authenticated,
    /// The requested private route or media operation is not currently supported.
    Unavailable,
    /// Credential-free failure of the exact caller's requested operation.
    Failed,
}

/// Voice menu stages with no caller-supplied values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoicePrompt {
    /// Ask for a valid mailbox number.
    Mailbox,
    /// Ask for a valid PIN.
    Pin,
    /// Authentication failed.
    Retry,
    /// List the currently authorized menu choices.
    Menu {
        /// Mailbox inbox and deposit access.
        voice: bool,
        /// Announcement recording access.
        announcement: bool,
        /// The caller may select the same account's reverse patch.
        phone: bool,
    },
    /// Select Inbox or Saved.
    Folders,
    /// Choose an inbox operation.
    Inbox,
    /// No further messages in the selected folder.
    Empty,
    /// Identify the recipient mailbox.
    Destination,
    /// Record one local receive burst.
    RecordRf,
    /// Record until the telephone end key.
    RecordPhone,
    /// Review a finished private telephone recording before delivery.
    Review {
        /// Sending voicemail, as opposed to saving a periodic announcement.
        send: bool,
    },
    /// Confirm that a recording or inbox change was stored.
    Saved,
    /// Quota prevented a deposit.
    Full,
    /// Authenticated action failed or unavailable.
    Unavailable,
    /// Ask for the positive announcement interval.
    Interval,
    /// Ask for the existing announcement number or zero to create.
    Announcement,
}

impl VoicePrompt {
    /// The private submenu Back key sequence, before the terminator.
    pub fn back_command(terminator: char) -> &'static str {
        if terminator == '*' { "#0" } else { "*0" }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Mailbox => "mailbox",
            Self::Pin => "pin",
            Self::Retry => "retry",
            Self::Menu { .. } => "menu",
            Self::Folders => "folders",
            Self::Inbox => "inbox",
            Self::Empty => "empty",
            Self::Destination => "destination",
            Self::RecordRf => "record-rf",
            Self::RecordPhone => "record-phone",
            Self::Review { .. } => "review",
            Self::Saved => "saved",
            Self::Full => "full",
            Self::Unavailable => "unavailable",
            Self::Interval => "interval",
            Self::Announcement => "announcement",
        }
    }
}

/// Generic operation outcomes returned only to the command source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationResult {
    /// The operation finished successfully.
    Completed,
    /// Command authorization, routing or availability did not permit the operation.
    Unavailable,
    /// The operation failed after admission.
    Failed,
    /// The originating caller's transmit audio and keying are muted.
    CallerMuted,
    /// The originating caller's transmit audio and keying are unmuted.
    CallerUnmuted,
}

/// Ordered units used by localized compound durations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationUnit {
    /// The current local month's Gregorian day count.
    Month,
    /// Seven days.
    Week,
    /// Twenty-four hours.
    Day,
    /// Sixty minutes.
    Hour,
    /// Sixty seconds.
    Minute,
    /// One second.
    Second,
}

impl DurationUnit {
    /// Stable Fluent selection key, independent of translated unit wording.
    fn key(self) -> &'static str {
        match self {
            Self::Month => "month",
            Self::Week => "week",
            Self::Day => "day",
            Self::Hour => "hour",
            Self::Minute => "minute",
            Self::Second => "second",
        }
    }
}

/// Link mode used by the localized status message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkDisplayMode {
    /// Peer sends and receives linked audio.
    Transceive,
    /// Peer audio is received but not forwarded.
    Monitor,
    /// Peer has local-monitor-only routing.
    Local,
}

/// Daypart selected for the local-time announcement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Daypart {
    /// Midnight through 11:59 AM.
    Morning,
    /// Noon through 4:59 PM.
    Afternoon,
    /// 5 PM through 11:59 PM.
    Evening,
}

/// Independent wording for display/status, speech, and Morse playback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageForms {
    /// Text/status wording.
    pub text: String,
    /// TTS wording.
    pub tts: String,
    /// Morse wording.
    pub morse: String,
}

impl MessageForms {
    /// Read the matching audience form while composing localized fragments.
    fn attribute(&self, attribute: &str) -> &str {
        match attribute {
            "text" => &self.text,
            "tts" => &self.tts,
            _ => &self.morse,
        }
    }
}

/// A configuration-selected argument, formatted independently for each audience.
#[derive(Clone, Debug, PartialEq)]
pub enum MessageArgument {
    /// Natural numeric value, retaining Fluent plural/number formatting.
    Number(f64),
    /// Already localized identity, time, status, or unavailable-value wording.
    Forms(MessageForms),
}

enum BuiltInArgument<'a> {
    Text(Cow<'a, str>),
    Number(f64),
}

struct BuiltInArguments<F>(F);

impl<'a, F: FnMut(&'static str, BuiltInArgument<'a>)> BuiltInArguments<F> {
    fn set(&mut self, name: &'static str, value: impl Into<Cow<'a, str>>) {
        (self.0)(name, BuiltInArgument::Text(value.into()));
    }

    fn number(&mut self, name: &'static str, value: f64) {
        (self.0)(name, BuiltInArgument::Number(value));
    }
}

/// Catalog loading, validation, or formatting failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogError {
    /// A pad report contains symbols outside the DTMF alphabet.
    InvalidSymbol,
    /// The required packaged English catalog is missing, invalid or incomplete.
    InvalidEnglish,
    /// A formatted RF message exceeds the 127-byte telemetry bound.
    OutputTooLong,
    /// A configured message, attribute, or required argument could not be resolved.
    InvalidMessage,
}

#[derive(Default)]
pub(crate) struct InheritedArguments {
    pub(crate) available: BTreeMap<String, MessageArgument>,
    pub(crate) unavailable: BTreeMap<String, String>,
}

type Arguments = BTreeMap<String, MessageArgument>;

impl MessageArgument {
    fn spoken(text: &str, speech: &str) -> Self {
        Self::Forms(MessageForms {
            text: text.into(),
            tts: speech.into(),
            morse: text.into(),
        })
    }
    fn literal(text: &str) -> Self {
        Self::spoken(text, text)
    }
}

/// Immutable installed Fluent layers captured once at bootstrap or module load.
/// Each preparation validates a fresh generation from the same pristine snapshot.
pub struct InstalledMessageSources(Result<Handle, CatalogError>);

impl InstalledMessageSources {
    /// Capture the package and both administrator directories in the provider.
    pub fn capture() -> Self {
        Self(api().and_then(|api| {
            let table = api.catalog;
            // SAFETY: the provider receives an exclusive empty output slot.
            Handle::acquire(table.release.unwrap(), |slot| unsafe {
                table.capture.unwrap()(slot)
            })
        }))
    }

    /// Prepare a candidate without rereading the filesystem.
    pub fn catalog(&self, locale: &str) -> Result<MessageCatalog, CatalogError> {
        let sources = self.0.as_ref().map_err(|e| *e)?;
        let table = api()?.catalog;
        // SAFETY: inputs remain live until the independent catalog is returned.
        MessageCatalog::new(Handle::acquire(table.destroy.unwrap(), |out| unsafe {
            table.prepare.unwrap()(sources.ptr(), view(locale), out)
        })?)
    }
}

/// One configuration generation's validated Fluent catalog.
pub struct MessageCatalog {
    handle: Handle,
    speech_is_english: bool,
    translation_warnings: Vec<String>,
    names: Vec<String>,
    pub(crate) fallback_bindings: projection::MessageBindings,
    pub(crate) inherited_bindings: projection::MessageBindings,
}

impl MessageCatalog {
    fn new(handle: Handle) -> Result<Self, CatalogError> {
        let mut catalog = Self {
            handle,
            speech_is_english: false,
            translation_warnings: Vec::new(),
            names: Vec::new(),
            fallback_bindings: Default::default(),
            inherited_bindings: Default::default(),
        };
        catalog.inspect()?;
        Ok(catalog)
    }

    fn inspect(&mut self) -> Result<(), CatalogError> {
        let table = api()?.catalog;
        let mut info = Default::default();
        // SAFETY: this catalog is live and all output slots are exclusive.
        unsafe {
            check(table.inspect.unwrap()(self.handle.ptr(), &mut info))?;
            self.speech_is_english = info.speech_is_english != 0;
            self.translation_warnings.clear();
            for index in 0..info.warning_count {
                let mut text = Default::default();
                check(table.warning.unwrap()(self.handle.ptr(), index, &mut text))?;
                self.translation_warnings.push(provider::copy(text));
            }
        }
        Ok(())
    }

    pub(crate) fn speech_is_english(&self) -> bool {
        self.speech_is_english
    }

    /// Validation issues in the optional locale overlay; bad attributes use English fallback.
    pub fn translation_warnings(&self) -> &[String] {
        &self.translation_warnings
    }
}

impl std::fmt::Debug for MessageCatalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MessageCatalog")
    }
}

impl MessageCatalog {
    /// Load installed catalogs and admin overrides during configuration preparation.
    ///
    /// Missing translations use English. A malformed English source rejects the candidate
    /// generation, so the caller can keep the currently active catalog.
    pub fn load(locale: &str) -> Result<Self, CatalogError> {
        InstalledMessageSources::capture().catalog(locale)
    }

    /// Validate an English source and add a best-effort optional locale overlay.
    pub fn from_sources(
        locale: &str,
        english: &str,
        translation: Option<&str>,
    ) -> Result<Self, CatalogError> {
        let table = api()?.catalog;
        // SAFETY: all spans remain live for this call. Missing and empty
        // translations have distinct representations in the catalog ABI.
        Self::new(Handle::acquire(table.destroy.unwrap(), |slot| unsafe {
            table.from_sources.unwrap()(
                view(locale),
                view(english),
                translation.map(view).unwrap_or_default(),
                slot,
            )
        })?)
    }

    /// Format three RF variants, falling back independently to English per attribute.
    pub fn format(&self, message: &Message<'_>) -> Result<MessageForms, CatalogError> {
        self.format_named(message.id(), &message.captured_arguments())
    }

    /// Spell the callsign in speech while preserving its ordinary spelling in Morse and text.
    pub(crate) fn format_voice_unread(
        &self,
        callsign: &str,
        spoken_callsign: &str,
        count: usize,
    ) -> Result<MessageForms, CatalogError> {
        self.format_named(
            "voice-unread",
            &BTreeMap::from([
                (
                    "callsign".into(),
                    MessageArgument::spoken(callsign, spoken_callsign),
                ),
                ("count".into(), MessageArgument::Number(count as f64)),
            ]),
        )
    }

    /// Resolve the keypad labels shared by menu rendering and speech prewarming.
    pub(crate) fn voice_menu_keys(
        &self,
        terminator: char,
    ) -> Result<(MessageForms, MessageForms), CatalogError> {
        let back = char::from(VoicePrompt::back_command(terminator).as_bytes()[0]);
        Ok((
            self.format(&Message::DtmfSymbol { symbol: terminator })?,
            self.format(&Message::DtmfSymbol { symbol: back })?,
        ))
    }

    /// Resolve the fixed menu phrases for the active keypad and speech cache.
    pub(crate) fn voice_menu_warmup(&self, symbol: char) -> Vec<String> {
        let Ok((terminator, back)) = self.voice_menu_keys(symbol) else {
            return Vec::new();
        };
        use VoicePrompt::*;
        let prompts = [
            Mailbox,
            Pin,
            Retry,
            Folders,
            Inbox,
            Empty,
            Destination,
            RecordRf,
            RecordPhone,
            Review { send: true },
            Review { send: false },
            Saved,
            Full,
            Unavailable,
            Interval,
            Announcement,
        ]
        .into_iter()
        .chain((1_u8..8).map(|abilities| Menu {
            voice: abilities & 1 != 0,
            announcement: abilities & 2 != 0,
            phone: abilities & 4 != 0,
        }));
        prompts
            .filter_map(|prompt| {
                self.format(&Message::VoiceMenu {
                    prompt,
                    terminator: &terminator.tts,
                    back: &back.tts,
                })
                .ok()
            })
            .map(|forms| forms.tts)
            .collect()
    }

    /// Format the configured EchoLink identity in the normal local connection
    /// notice. Both uses the real node number followed by the callsign; speech
    /// spells identity characters without changing text/Morse or command identity.
    pub fn format_echo_peer(
        &self,
        mode: crate::config::EchoLinkAnnouncement,
        node: &str,
        callsign: &str,
        message: &Message<'_>,
    ) -> Result<Option<MessageForms>, CatalogError> {
        use crate::config::EchoLinkAnnouncement as Mode;
        let mode = match mode {
            Mode::Off => return Ok(None),
            Mode::Node => "node",
            Mode::Callsign => "callsign",
            Mode::Both => "both",
        };
        let spell = |text: &str| {
            text.chars()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let spoken_node = spell(node);
        let spoken_callsign = spell(callsign);

        let identity = self.format_named(
            "echo-peer-identity",
            &BTreeMap::from([
                ("mode".into(), MessageArgument::literal(mode)),
                ("node".into(), MessageArgument::spoken(node, &spoken_node)),
                (
                    "callsign".into(),
                    MessageArgument::spoken(callsign, &spoken_callsign),
                ),
            ]),
        )?;
        let fields = match message {
            Message::PeerConnectedLocal { peer } | Message::PeerDisconnectedLocal { peer } => {
                vec![("peer", *peer)]
            }
            Message::PeerConnectedThirdParty { first, second }
            | Message::PeerDisconnectedThirdParty { first, second } => {
                vec![("first", *first), ("second", *second)]
            }
            _ => return Err(CatalogError::InvalidMessage),
        };

        let mut args = message.captured_arguments();
        for (key, value) in &fields {
            if crate::link::PeerIdentity::from_operator(value).is_ok_and(|id| {
                id.protocol() == crate::link::ProtocolId::EchoLink && id.node() == Some(node)
            }) {
                args.insert((*key).into(), MessageArgument::Forms(identity.clone()));
            }
        }
        self.format_named(message.id(), &args).map(Some)
    }

    /// Attribute incoming human text without interpreting its body as a template.
    /// Sender characters are separated only for speech; the total bound includes
    /// the already-bounded source/body and one translated catalog literal.
    pub fn format_incoming_text(
        &self,
        source: &str,
        body: &str,
    ) -> Result<MessageForms, CatalogError> {
        let spoken = source
            .chars()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(",");

        let kind = if source.bytes().all(|byte| byte.is_ascii_digit()) {
            "node"
        } else {
            "callsign"
        };
        self.compound(
            "incoming-text",
            &BTreeMap::from([
                ("source".into(), MessageArgument::spoken(source, &spoken)),
                ("kind".into(), MessageArgument::literal(kind)),
                ("body".into(), MessageArgument::literal(body)),
            ]),
        )
    }

    /// Format a validated configuration-selected ID. Arguments are always literal data.
    pub fn format_named(&self, id: &str, args: &Arguments) -> Result<MessageForms, CatalogError> {
        self.format_with(id, args, api()?.catalog.format.unwrap())
    }

    // Only the four typed compound built-ins have a budget beyond a single literal.
    fn compound(&self, id: &str, args: &Arguments) -> Result<MessageForms, CatalogError> {
        self.format_with(id, args, api()?.catalog.format_bounded_attributes.unwrap())
    }

    fn format_with(
        &self,
        id: &str,
        args: &Arguments,
        format: provider::Format,
    ) -> Result<MessageForms, CatalogError> {
        let args = provider::arguments(args);
        // SAFETY: both the typed data and their backing strings are borrowed until return.
        provider::render(|sink, context| unsafe {
            format(
                self.handle.ptr(),
                view(id),
                args.as_ptr(),
                args.len(),
                sink,
                context,
            )
        })
    }

    /// Format a compound duration from largest to smallest unit, omitting zero parts.
    /// A month uses the current local month's length, not a fixed thirty-day approximation.
    /// Zero is spoken as zero seconds. Fluent owns plurals and list punctuation for each form.
    /// Each unit/literal keeps the catalog fragment bound; the composed total may be longer.
    pub fn format_duration(
        &self,
        seconds: u64,
        local: CivilTime,
    ) -> Result<MessageForms, CatalogError> {
        let (year, month, ..) = local.components();
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let month_days = match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        let mut remaining = seconds;
        let mut parts = Vec::with_capacity(6);
        for (unit, size) in [
            (DurationUnit::Month, month_days * 86400),
            (DurationUnit::Week, 604800),
            (DurationUnit::Day, 86400),
            (DurationUnit::Hour, 3600),
            (DurationUnit::Minute, 60),
            (DurationUnit::Second, 1),
        ] {
            let count = remaining / size;
            remaining %= size;
            if count != 0 || (seconds == 0 && unit == DurationUnit::Second) {
                parts.push(self.format(&Message::DurationPart { count, unit })?);
            }
        }
        let mut forms = parts.remove(0);
        for (index, part) in parts.iter().enumerate() {
            let position = if index + 1 == parts.len() {
                "last"
            } else {
                "more"
            };
            forms = self.compound(
                "duration-join",
                &BTreeMap::from([
                    ("head".into(), MessageArgument::Forms(forms)),
                    ("tail".into(), MessageArgument::Forms(part.clone())),
                    ("position".into(), MessageArgument::literal(position)),
                ]),
            )?;
        }
        Ok(forms)
    }

    /// Format a watchdog notice with matching localized duration forms.
    /// Each duration fragment keeps its existing bound within the composed notice.
    pub fn format_timeout(
        &self,
        seconds: u64,
        local: CivilTime,
    ) -> Result<MessageForms, CatalogError> {
        let duration = self.format_duration(seconds, local)?;

        self.compound(
            "repeater-timed-out",
            &BTreeMap::from([("duration".into(), MessageArgument::Forms(duration))]),
        )
    }

    /// Format a named connect/disconnect warning with matching localized duration forms.
    /// Bounded target and duration fragments feed the existing composed telemetry stream.
    pub fn format_schedule_warning(
        &self,
        seconds: u64,
        local: CivilTime,
        target: &MessageForms,
        connecting: bool,
    ) -> Result<MessageForms, CatalogError> {
        if ATTRIBUTES
            .iter()
            .any(|attribute| target.attribute(attribute).len() > MAX_MESSAGE_BYTES)
        {
            return Err(CatalogError::OutputTooLong);
        }
        let duration = self.format_duration(seconds, local)?;
        let warning = Message::ScheduledLinkChange {
            target: &target.text,
            connecting,
            time_remaining: &duration.text,
        };

        let mut args = warning.captured_arguments();
        args.insert("target".into(), MessageArgument::Forms(target.clone()));
        args.insert("time_remaining".into(), MessageArgument::Forms(duration));
        self.compound("scheduled-link-change", &args)
    }

    /// Compose one local pad reply from at most 128 independently bounded fragments.
    /// Ordinary catalog messages retain their 127-byte bound.
    pub fn format_pad_test(
        &self,
        digits: &str,
        overflowed: bool,
    ) -> Result<MessageForms, CatalogError> {
        if digits.len() > 127 {
            return Err(CatalogError::OutputTooLong);
        }
        if !digits
            .bytes()
            .all(|digit| b"0123456789*#ABCD".contains(&digit))
        {
            return Err(CatalogError::InvalidSymbol);
        }
        if digits.is_empty() {
            return self.format(&Message::PadTestEmpty);
        }
        let mut forms = MessageForms {
            text: String::new(),
            tts: String::new(),
            morse: String::new(),
        };
        let fragments = overflowed
            .then_some(Message::PadTestOverflow)
            .into_iter()
            .chain(digits.chars().map(|symbol| Message::DtmfSymbol { symbol }));
        for message in fragments {
            let fragment = self.format(&message)?;
            // Separate spoken keys with a breath so a number is never read as a quantity.
            for (target, part, separator) in [
                (&mut forms.text, fragment.text, " "),
                (&mut forms.tts, fragment.tts, ", "),
                (&mut forms.morse, fragment.morse, " "),
            ] {
                if !target.is_empty() {
                    target.push_str(separator);
                }
                target.push_str(&part);
            }
        }
        Ok(forms)
    }
}

impl Message<'_> {
    pub(crate) fn id(&self) -> &'static str {
        match self {
            Self::PhoneDialFailure { .. } => "phone-dial-failure",
            Self::PhoneAuthentication { .. } => "phone-authentication",
            Self::VoiceMenu { .. } => "voice-menu",
            Self::VoiceAnnouncementChoice { .. } => "voice-announcement-choice",
            Self::VoiceUnread { .. } => "voice-unread",
            Self::OperationResult { .. } => "operation-result",
            Self::DtmfMacroStopped => "dtmf-macro-stopped",
            Self::PadTestEmpty => "pad-test-empty",
            Self::PadTestOverflow => "pad-test-overflow",
            Self::DtmfSymbol { .. } => "dtmf-symbol",
            Self::NoLinks => "no-links",
            Self::LinkStatus { .. } => "link-status",
            Self::LastKeyedNone => "last-keyed-none",
            Self::LastKeyed { .. } => "last-keyed",
            Self::PeerConnectedLocal { .. } => "peer-connected-local",
            Self::PeerDisconnectedLocal { .. } => "peer-disconnected-local",
            Self::PeerConnectedThirdParty { .. } => "peer-connected-third-party",
            Self::PeerDisconnectedThirdParty { .. } => "peer-disconnected-third-party",
            Self::Greeting {
                daypart: Daypart::Morning,
            } => "greeting-morning",
            Self::Greeting {
                daypart: Daypart::Afternoon,
            } => "greeting-afternoon",
            Self::Greeting {
                daypart: Daypart::Evening,
            } => "greeting-evening",
            Self::DayOfWeek { .. } => "day-of-week",
            Self::TimeAnnouncement { .. } => "time-announcement",
            Self::LoopRejected { .. } => "loop-rejected",
            Self::RemoteCommandUnsupported { .. } => "remote-command-unsupported",
            Self::PriorityGroupSelected { .. } => "priority-group-selected",
            Self::PriorityGroupUnavailable { .. } => "priority-group-unavailable",
            Self::ScheduledLinkChange { .. } => "scheduled-link-change",
            Self::RepeaterTimedOut { .. } => "repeater-timed-out",
            Self::RepeaterTimeoutCleared => "repeater-timeout-cleared",
            Self::DurationPart { .. } => "duration-unit",
            Self::ParrotLevels { .. } => "parrot-levels",
        }
    }

    pub(crate) fn captured_arguments(&self) -> BTreeMap<String, MessageArgument> {
        let mut captured = BTreeMap::new();
        self.write_arguments(BuiltInArguments(|name: &'static str, value| {
            let argument = match value {
                BuiltInArgument::Text(value) => {
                    let value = value.into_owned();
                    MessageArgument::Forms(MessageForms {
                        text: value.clone(),
                        tts: value.clone(),
                        morse: value,
                    })
                }
                BuiltInArgument::Number(value) => MessageArgument::Number(value),
            };
            captured.insert(name.into(), argument);
        }));
        captured
    }

    fn write_arguments<'a>(
        &'a self,
        mut args: BuiltInArguments<impl FnMut(&'static str, BuiltInArgument<'a>)>,
    ) {
        match self {
            Self::PhoneDialFailure { status } => {
                args.set(
                    "reason",
                    match status {
                        486 | 600 => "busy",
                        408 | 480 => "unanswered",
                        403 | 603 => "declined",
                        _ => "failed",
                    },
                );
            }
            Self::OperationResult { result } => {
                args.set(
                    "result",
                    match result {
                        OperationResult::Completed => "completed",
                        OperationResult::Unavailable => "unavailable",
                        OperationResult::Failed => "failed",
                        OperationResult::CallerMuted => "muted",
                        OperationResult::CallerUnmuted => "unmuted",
                    },
                );
            }
            Self::VoiceMenu {
                prompt,
                terminator,
                back,
            } => {
                args.set("state", prompt.key());
                args.set("terminator", *terminator);
                args.set("back", *back);
                if let VoicePrompt::Review { send } = prompt {
                    args.set("review_action", if *send { "send" } else { "save" });
                }
                let VoicePrompt::Menu {
                    voice,
                    announcement,
                    phone,
                } = *prompt
                else {
                    return;
                };
                for (key, allowed) in [
                    ("voice", voice),
                    ("announcement", announcement),
                    ("phone", phone),
                ] {
                    args.set(key, if allowed { "shown" } else { "hidden" });
                }
            }
            Self::VoiceAnnouncementChoice {
                name,
                terminator,
                back,
            } => {
                args.set("name", *name);
                args.set("terminator", *terminator);
                args.set("back", *back);
            }
            Self::VoiceUnread { callsign, count } => {
                args.set("callsign", *callsign);
                args.number("count", *count as f64);
            }
            Self::PhoneAuthentication { prompt } => {
                args.set(
                    "state",
                    match prompt {
                        PhoneAuthenticationPrompt::Login => "login",
                        PhoneAuthenticationPrompt::Password => "password",
                        PhoneAuthenticationPrompt::Unavailable => "unavailable",
                        PhoneAuthenticationPrompt::Failed => "failed",
                        PhoneAuthenticationPrompt::Retry => "retry",
                        PhoneAuthenticationPrompt::Authenticated => "authenticated",
                    },
                );
            }
            Self::NoLinks
            | Self::DtmfMacroStopped
            | Self::LastKeyedNone
            | Self::Greeting { .. }
            | Self::RepeaterTimeoutCleared
            | Self::PadTestEmpty
            | Self::PadTestOverflow => {}
            Self::DtmfSymbol { symbol } => {
                args.set("symbol", symbol.to_string());
                args.set(
                    "kind",
                    match symbol {
                        '*' => "star",
                        '#' => "pound",
                        _ => "other",
                    },
                );
            }
            Self::DayOfWeek { day } => args.set(
                "day",
                match day {
                    Weekday::Sunday => "sunday",
                    Weekday::Monday => "monday",
                    Weekday::Tuesday => "tuesday",
                    Weekday::Wednesday => "wednesday",
                    Weekday::Thursday => "thursday",
                    Weekday::Friday => "friday",
                    Weekday::Saturday => "saturday",
                },
            ),
            Self::LinkStatus { count, peer, mode } => {
                args.number("count", (*count as i64) as f64);
                args.set("peer", *peer);
                args.set(
                    "mode",
                    match mode {
                        LinkDisplayMode::Transceive => "transceive",
                        LinkDisplayMode::Monitor => "monitor",
                        LinkDisplayMode::Local => "local",
                    },
                );
            }
            Self::LastKeyed { peer }
            | Self::PeerConnectedLocal { peer }
            | Self::PeerDisconnectedLocal { peer } => args.set("peer", *peer),
            Self::PeerConnectedThirdParty { first, second }
            | Self::PeerDisconnectedThirdParty { first, second } => {
                args.set("first", *first);
                args.set("second", *second);
            }
            Self::TimeAnnouncement {
                greeting_text,
                greeting_tts,
                time,
            } => {
                args.set("greeting_text", *greeting_text);
                args.set("greeting_tts", *greeting_tts);
                args.set("time", *time);
            }
            Self::LoopRejected { node } | Self::RemoteCommandUnsupported { node } => {
                args.set("node", *node)
            }
            Self::PriorityGroupSelected { group, peer } => {
                args.set("group", *group);
                args.set("peer", *peer);
            }
            Self::PriorityGroupUnavailable { group } => args.set("group", *group),
            Self::ScheduledLinkChange {
                target,
                connecting,
                time_remaining,
            } => {
                args.set("target", *target);
                args.set(
                    "direction",
                    if *connecting { "connect" } else { "disconnect" },
                );
                args.set("time_remaining", *time_remaining);
            }
            Self::DurationPart { count, unit } => {
                args.number("count", (*count as i64) as f64);
                args.set("unit", unit.key());
            }
            Self::RepeaterTimedOut { duration } => args.set("duration", *duration),
            Self::ParrotLevels {
                peak_dbfs,
                rms_dbfs,
            } => {
                args.number("peak_dbfs", f64::from(*peak_dbfs));
                args.number("rms_dbfs", f64::from(*rms_dbfs));
            }
        }
    }
}

#[cfg(test)]
#[path = "messages_file_tests.rs"]
mod file_tests;
