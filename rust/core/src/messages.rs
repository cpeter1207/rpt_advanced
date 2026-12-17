//! Fluent-backed bounded messages, prepared on control for their explicit audience.

/// Native Fluent parsing and composition boundaries for modular configuration.
pub mod patterns;
mod prewarm;
/// Configuration preparation of native Fluent locale overlays.
pub mod projection;

use crate::schedule::{CivilTime, Weekday};
use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use unic_langid::LanguageIdentifier;

const ENGLISH: &str = include_str!("../../../messages/en-US.ftl");
const VERSIONED_PACKAGE_DIR: &str = "/usr/share/rpt-advanced/messages/v1";
const PACKAGE_DIRS: [&str; 2] = [
    "/usr/share/rpt-advanced/messages",
    "/usr/share/asterisk/rpt_advanced/messages",
];
const ADMIN_DIRS: [&str; 2] = [
    "/etc/rpt_advanced/messages",
    "/etc/asterisk/rpt_advanced/messages",
];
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
const REQUIRED_IDS: &[&str] = &[
    "remote-applied",
    "remote-error",
    "remote-value",
    "remote-state",
    "remote-field",
    "remote-field-name",
    "remote-field-value",
    "remote-entry",
    "remote-capability",
    "remote-choice",
    "remote-empty",
    "remote-unit",
    "remote-setting-name",
    "no-links",
    "link-status",
    "last-keyed-none",
    "last-keyed",
    "peer-connected-local",
    "peer-disconnected-local",
    "peer-connected-third-party",
    "peer-disconnected-third-party",
    "day-of-week",
    "greeting-morning",
    "greeting-afternoon",
    "greeting-evening",
    "time-announcement",
    "loop-rejected",
    "remote-command-unsupported",
    "dtmf-macro-stopped",
    "phone-authentication",
    "voice-menu",
    "voice-announcement-choice",
    "voice-unread",
    "operation-result",
    "phone-dial-failure",
    "echo-peer-identity",
    "priority-group-selected",
    "priority-group-unavailable",
    "scheduled-link-change",
    "repeater-timed-out",
    "repeater-timeout-cleared",
    "duration-unit",
    "duration-join",
    "parrot-levels",
    "pad-test-empty",
    "pad-test-overflow",
    "dtmf-symbol",
    "incoming-text",
];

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
    /// The required English catalog is invalid or incomplete.
    InvalidEnglish,
    /// A formatted RF message exceeds the 127-byte telemetry bound.
    OutputTooLong,
    /// A configured message, attribute, or required argument could not be resolved.
    InvalidMessage,
}

type Bundle = FluentBundle<Arc<FluentResource>>;

#[derive(Default)]
pub(crate) struct InheritedArguments {
    pub(crate) available: BTreeMap<String, MessageArgument>,
    pub(crate) unavailable: BTreeMap<String, String>,
}

enum CandidateText {
    Form(String),
    Unavailable(String),
}

struct CatalogLayer {
    bundle: Bundle,
    resource: Arc<FluentResource>,
    dependencies: std::sync::OnceLock<projection::Dependencies>,
    // Complete lower same-language snapshots for argument-dependent per-form fallback.
    lower: Vec<CatalogLayer>,
    inherited: bool,
}

/// Immutable installed Fluent source layers in package/administrator precedence order.
/// Each preparation gets a separate bundle based on these same pristine sources.
pub struct InstalledMessageSources {
    english: Result<Option<String>, CatalogError>,
    layers: BTreeMap<String, Vec<String>>,
    versioned_locales: Vec<String>,
}

impl InstalledMessageSources {
    /// Capture the installed locale files once on the management/bootstrap thread.
    /// Missing optional translations use the same built-in English fallback as the runtime.
    pub fn capture() -> Self {
        Self::capture_with_versioned(
            &ADMIN_DIRS.map(Path::new),
            &PACKAGE_DIRS.map(Path::new),
            Path::new(VERSIONED_PACKAGE_DIR),
        )
    }

    #[cfg(test)]
    fn capture_from_catalog_dirs(admin_dirs: &[&Path], package_dirs: &[&Path]) -> Self {
        Self::capture_layers(admin_dirs, package_dirs, None)
    }

    fn capture_with_versioned(
        admin_dirs: &[&Path],
        package_dirs: &[&Path],
        versioned: &Path,
    ) -> Self {
        Self::capture_layers(admin_dirs, package_dirs, Some(versioned))
    }

    fn capture_layers(
        admin_dirs: &[&Path],
        package_dirs: &[&Path],
        versioned: Option<&Path>,
    ) -> Self {
        let english = match versioned.map(|dir| fs::read_to_string(catalog_path(dir, "en-US"))) {
            Some(Ok(source)) => Ok(Some(source)),
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(CatalogError::InvalidEnglish)
            }
            _ => Ok(None),
        };
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Source {
            Legacy,
            Versioned,
            Admin,
        }
        let mut versioned_locales = Vec::new();
        let mut layers = BTreeMap::<String, Vec<String>>::new();
        for (directory, kind) in package_dirs
            .iter()
            .rev()
            .map(|dir| (*dir, Source::Legacy))
            .chain(versioned.into_iter().map(|dir| (dir, Source::Versioned)))
            .chain(admin_dirs.iter().rev().map(|dir| (*dir, Source::Admin)))
        {
            let Ok(entries) = fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("ftl") {
                    continue;
                }
                let Some(language) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Ok(tag) = language.parse::<LanguageIdentifier>()
                    && let Some(source) = read_optional(&path)
                {
                    if language == "en-US"
                        && (kind == Source::Versioned
                            || kind == Source::Legacy && matches!(english, Ok(Some(_))))
                    {
                        continue;
                    }
                    if kind == Source::Versioned {
                        let canonical = tag.to_string();
                        if canonical != language {
                            continue;
                        }
                        if parse_bundle(language, &source)
                            .is_ok_and(|layer| validate_translation(&layer.bundle, true).is_empty())
                        {
                            versioned_locales.push(canonical);
                        }
                    }
                    layers.entry(language.into()).or_default().push(source);
                }
            }
        }
        versioned_locales.sort();
        Self {
            english,
            layers,
            versioned_locales,
        }
    }

    /// Return canonical, fully validated installed pack tags plus the baseline.
    pub fn locales(&self) -> Result<Vec<String>, CatalogError> {
        self.catalog("en-US")?;
        let mut locales = self.versioned_locales.clone();
        locales.push("en-US".into());
        locales.sort();
        Ok(locales)
    }
    /// Build a fresh installed-only catalog without filesystem access.
    pub fn catalog(&self, language: &str) -> Result<MessageCatalog, CatalogError> {
        let english = self
            .english
            .as_ref()
            .map_err(|error| *error)?
            .as_deref()
            .unwrap_or(ENGLISH);
        MessageCatalog::from_installed(language, english, |language, catalog| {
            if let Some(layers) = self.layers.get(language) {
                for layer in layers {
                    catalog.add_overlay(language, layer);
                }
            }
        })
    }
}
/// One configuration generation's validated Fluent catalog.
pub struct MessageCatalog {
    english: CatalogLayer,
    // Low-to-high precedence; lookup falls back separately for each attribute.
    overlays: Vec<CatalogLayer>,
    translation_warnings: Vec<String>,
    pub(crate) fallback_bindings: projection::MessageBindings,
    pub(crate) inherited_bindings: projection::MessageBindings,
    inherited_definitions: BTreeMap<String, projection::LocalizedMessage>,
}

impl MessageCatalog {
    pub(crate) fn speech_is_english(&self) -> bool {
        self.overlays
            .last()
            .unwrap_or(&self.english)
            .bundle
            .locales
            .first()
            .is_some_and(|locale| locale.language.as_str() == "en")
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

    #[cfg(test)]
    fn load_from_catalog_dirs(
        locale: &str,
        admin_dirs: &[PathBuf],
        package_dirs: &[PathBuf],
    ) -> Result<Self, CatalogError> {
        Self::from_installed(locale, ENGLISH, |language, catalog| {
            for directory in package_dirs.iter().rev().chain(admin_dirs.iter().rev()) {
                if let Some(source) = read_optional(&catalog_path(directory, language)) {
                    catalog.add_overlay(language, &source);
                }
            }
        })
    }

    fn from_installed(
        locale: &str,
        english: &str,
        mut layers: impl FnMut(&str, &mut Self),
    ) -> Result<Self, CatalogError> {
        let mut catalog = Self::from_sources("en-US", english, None)?;
        for language in std::iter::once("en-US").chain((locale != "en-US").then_some(locale)) {
            let before = catalog.overlays.len();
            layers(language, &mut catalog);
            if language != "en-US"
                && before == catalog.overlays.len()
                && catalog.translation_warnings.is_empty()
            {
                catalog
                    .translation_warnings
                    .push("catalog unavailable".into());
            }
        }
        Ok(catalog)
    }

    /// Validate an English source and add a best-effort optional locale overlay.
    pub fn from_sources(
        locale: &str,
        english: &str,
        translation: Option<&str>,
    ) -> Result<Self, CatalogError> {
        let english = parse_bundle("en-US", english).map_err(|_| CatalogError::InvalidEnglish)?;
        validate_english(&english.bundle)?;
        let (translated, translation_warnings) = if locale == "en-US" {
            (None, Vec::new())
        } else {
            match translation {
                None => (None, vec!["catalog unavailable".into()]),
                Some(source) => match parse_bundle(locale, source) {
                    Err(()) => (None, vec!["catalog is malformed".into()]),
                    Ok(bundle) => {
                        let warnings = validate_translation(&bundle.bundle, true);
                        (Some(bundle), warnings)
                    }
                },
            }
        };
        Ok(Self {
            english,
            overlays: translated.into_iter().collect(),
            translation_warnings,
            fallback_bindings: Default::default(),
            inherited_bindings: Default::default(),
            inherited_definitions: Default::default(),
        })
    }

    fn add_overlay(&mut self, locale: &str, source: &str) {
        match parse_bundle(locale, source) {
            Ok(bundle) => {
                self.translation_warnings
                    .extend(validate_translation(&bundle.bundle, false));
                self.overlays.push(bundle);
            }
            Err(()) => self
                .translation_warnings
                .push("catalog is malformed".into()),
        }
    }

    /// Format three RF variants, falling back independently to English per attribute.
    pub fn format(&self, message: &Message<'_>) -> Result<MessageForms, CatalogError> {
        self.format_attributes(message.id(), |_| message.args())
    }

    /// Spell the callsign in speech while preserving its ordinary spelling in Morse and text.
    pub(crate) fn format_voice_unread(
        &self,
        callsign: &str,
        spoken_callsign: &str,
        count: usize,
    ) -> Result<MessageForms, CatalogError> {
        self.format_attributes("voice-unread", |attribute| {
            let mut args = FluentArgs::new();
            args.set(
                "callsign",
                if attribute == "tts" {
                    spoken_callsign
                } else {
                    callsign
                },
            );
            args.set("count", count);
            args
        })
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
        let identity = self.format_attributes("echo-peer-identity", |attribute| {
            let mut args = FluentArgs::new();
            args.set("mode", mode);
            args.set(
                "node",
                if attribute == "tts" {
                    &spoken_node
                } else {
                    node
                },
            );
            args.set(
                "callsign",
                if attribute == "tts" {
                    &spoken_callsign
                } else {
                    callsign
                },
            );
            args
        })?;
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
        self.format_attributes(message.id(), |attribute| {
            let mut args = message.args();
            for (key, value) in &fields {
                if crate::link::PeerIdentity::from_operator(value).is_ok_and(|id| {
                    id.protocol() == crate::link::ProtocolId::EchoLink && id.node() == Some(node)
                }) {
                    args.set(*key, identity.attribute(attribute));
                }
            }
            args
        })
        .map(Some)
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
        self.format_bounded_attributes(
            "incoming-text",
            |attribute| {
                let mut args = FluentArgs::new();
                args.set(
                    "source",
                    if attribute == "tts" {
                        spoken.as_str()
                    } else {
                        source
                    },
                );
                args.set(
                    "kind",
                    if source.bytes().all(|byte| byte.is_ascii_digit()) {
                        "node"
                    } else {
                        "callsign"
                    },
                );
                args.set("body", body);
                args
            },
            |_| MAX_MESSAGE_BYTES + spoken.len() + body.len(),
        )
    }

    /// Use the real built-in contract during static validation for structural packaged parts.
    pub(crate) fn validate_named(
        &self,
        id: &str,
        args: &BTreeMap<String, MessageArgument>,
    ) -> Result<MessageForms, CatalogError> {
        self.format_attributes(id, |attribute| {
            let mut values = required_sample_args(id);
            set_named_arguments(&mut values, args, attribute);
            values
        })
    }

    /// Format a validated configuration-selected ID; arguments are data, never content tokens.
    pub fn format_named(
        &self,
        id: &str,
        args: &BTreeMap<String, MessageArgument>,
    ) -> Result<MessageForms, CatalogError> {
        self.format_attributes(id, |attribute| named_arguments(args, attribute))
    }

    /// Format each candidate with the arguments supplied by its own declaration scope.
    pub(crate) fn format_named_scoped(
        &self,
        id: &str,
        current: &BTreeMap<String, MessageArgument>,
        inherited: &InheritedArguments,
    ) -> Result<MessageForms, CatalogError> {
        self.format_candidates(
            false,
            |_| MAX_MESSAGE_BYTES,
            |layer, attr| {
                let message = layer.bundle.get_message(id)?;
                let pattern = message.get_attribute(attr)?.value();
                let args = named_arguments(
                    if layer.inherited {
                        &inherited.available
                    } else {
                        current
                    },
                    attr,
                );
                format_candidate_pattern(
                    &layer.bundle,
                    pattern,
                    &args,
                    layer.inherited.then_some(inherited),
                    |text| {
                        attr != "morse"
                            || crate::runtime::morse_text(text).is_some()
                            || (id == "remote-unit" && text.is_empty())
                    },
                )
            },
        )
    }

    fn format_attributes<'a>(
        &self,
        id: &str,
        arguments: impl Fn(&str) -> FluentArgs<'a>,
    ) -> Result<MessageForms, CatalogError> {
        self.format_bounded_attributes(id, arguments, |_| MAX_MESSAGE_BYTES)
    }

    /// Compose already-bounded fragments without applying the single-fragment limit twice.
    /// Each audience's budget includes its inputs and at most one catalog-sized literal.
    fn format_bounded_attributes<'a>(
        &self,
        id: &str,
        arguments: impl Fn(&str) -> FluentArgs<'a>,
        maximum: impl Fn(&str) -> usize,
    ) -> Result<MessageForms, CatalogError> {
        self.format_checked(arguments, maximum, |bundle, attribute, args| {
            let output = format_attribute(bundle, id, attribute, args)?;
            // Named playback checks projected Morse per candidate, including lower same-locale forms.
            let require = self.english.dependencies.get().is_some()
                && attribute == "morse"
                && !(id == "remote-unit" && output.is_empty());
            (!require || crate::runtime::morse_text(&output).is_some()).then_some(output)
        })
    }

    fn format_checked<'a>(
        &self,
        arguments: impl Fn(&str) -> FluentArgs<'a>,
        maximum: impl Fn(&str) -> usize,
        format: impl Fn(&Bundle, &str, &FluentArgs<'_>) -> Option<String>,
    ) -> Result<MessageForms, CatalogError> {
        self.format_candidates(false, maximum, |layer, attr| {
            format(&layer.bundle, attr, &arguments(attr)).map(CandidateText::Form)
        })
    }

    fn format_candidates(
        &self,
        english_only: bool,
        maximum: impl Fn(&str) -> usize,
        format: impl Fn(&CatalogLayer, &str) -> Option<CandidateText>,
    ) -> Result<MessageForms, CatalogError> {
        let mut output = Vec::with_capacity(3);
        for attribute in ATTRIBUTES {
            let mut too_long = false;
            let text = self
                .overlays
                .iter()
                .rev()
                .chain(std::iter::once(&self.english))
                .flat_map(|layer| std::iter::once(layer).chain(layer.lower.iter().rev()))
                .find_map(|bundle| {
                    if english_only && !std::ptr::eq(bundle, &self.english) {
                        return None;
                    }
                    let candidate = format(bundle, attribute)?;
                    let CandidateText::Form(text) = candidate else {
                        return Some(candidate);
                    };
                    if text.contains('\0') {
                        return None;
                    }
                    let length = if attribute == "tts" {
                        speech_text_bytes(&text)
                    } else {
                        text.len()
                    };
                    if length > maximum(attribute) {
                        too_long = true;
                        None
                    } else {
                        Some(CandidateText::Form(text))
                    }
                })
                .ok_or(if too_long {
                    CatalogError::OutputTooLong
                } else {
                    CatalogError::InvalidMessage
                })?;
            match text {
                CandidateText::Form(text) => output.push(text),
                CandidateText::Unavailable(label) => {
                    let argument = MessageArgument::Forms(MessageForms {
                        text: label.clone(),
                        tts: label.clone(),
                        morse: label,
                    });
                    return self.format_named(
                        "site-value-unavailable",
                        &BTreeMap::from([("label".into(), argument)]),
                    );
                }
            }
        }
        let mut output = output.into_iter();
        Ok(MessageForms {
            text: output.next().expect("three requested attributes"),
            tts: output.next().expect("three requested attributes"),
            morse: output.next().expect("three requested attributes"),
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
            forms = self.format_bounded_attributes(
                "duration-join",
                |attribute| {
                    let mut args = FluentArgs::new();
                    args.set("head", forms.attribute(attribute));
                    args.set("tail", part.attribute(attribute));
                    args.set(
                        "position",
                        if index + 1 == parts.len() {
                            "last"
                        } else {
                            "more"
                        },
                    );
                    args
                },
                |attribute| {
                    MAX_MESSAGE_BYTES
                        + forms.attribute(attribute).len()
                        + part.attribute(attribute).len()
                },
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
        self.format_bounded_attributes(
            "repeater-timed-out",
            |attribute| {
                let mut args = FluentArgs::new();
                args.set("duration", duration.attribute(attribute));
                args
            },
            |attribute| MAX_MESSAGE_BYTES + duration.attribute(attribute).len(),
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
        self.format_bounded_attributes(
            "scheduled-link-change",
            |attribute| {
                let mut args = warning.args();
                args.set("target", target.attribute(attribute));
                args.set("time_remaining", duration.attribute(attribute));
                args
            },
            |attribute| {
                MAX_MESSAGE_BYTES
                    + target.attribute(attribute).len()
                    + duration.attribute(attribute).len()
            },
        )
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
            for (target, part) in [
                (&mut forms.text, fragment.text),
                (&mut forms.tts, fragment.tts),
                (&mut forms.morse, fragment.morse),
            ] {
                if !target.is_empty() {
                    target.push(' ');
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

    fn args(&self) -> FluentArgs<'_> {
        let mut args = FluentArgs::new();
        self.write_arguments(BuiltInArguments(|name, value| match value {
            BuiltInArgument::Text(value) => args.set(name, value),
            BuiltInArgument::Number(value) => args.set(name, value),
        }));
        args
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

fn named_arguments<'a>(
    args: &'a BTreeMap<String, MessageArgument>,
    attribute: &str,
) -> FluentArgs<'a> {
    let mut values = FluentArgs::new();
    set_named_arguments(&mut values, args, attribute);
    values
}

fn set_named_arguments<'a>(
    values: &mut FluentArgs<'a>,
    args: &'a BTreeMap<String, MessageArgument>,
    attribute: &str,
) {
    for (name, value) in args {
        match value {
            MessageArgument::Number(value) => values.set(name, *value),
            MessageArgument::Forms(forms) => values.set(name, forms.attribute(attribute)),
        }
    }
}

fn parse_bundle(locale: &str, source: &str) -> Result<CatalogLayer, ()> {
    let locale: LanguageIdentifier = locale.parse().map_err(|_| ())?;
    let resource = Arc::new(FluentResource::try_new(source.to_owned()).map_err(|_| ())?);
    let mut bundle = FluentBundle::new_concurrent(vec![locale]);
    bundle.set_use_isolating(false);
    bundle.add_builtins().map_err(|_| ())?;
    bundle.add_resource(resource.clone()).map_err(|_| ())?;
    Ok(CatalogLayer {
        bundle,
        resource,
        dependencies: Default::default(),
        lower: Vec::new(),
        inherited: false,
    })
}

fn validate_english(bundle: &Bundle) -> Result<(), CatalogError> {
    for id in REQUIRED_IDS {
        let Some(message) = bundle.get_message(id) else {
            return Err(CatalogError::InvalidEnglish);
        };
        let args = required_sample_args(id);
        for attribute in ATTRIBUTES {
            let Some(pattern) = message.get_attribute(attribute).map(|value| value.value()) else {
                return Err(CatalogError::InvalidEnglish);
            };
            let mut errors = Vec::new();
            let output = bundle.format_pattern(pattern, Some(&args), &mut errors);
            if !errors.is_empty() || output.len() > MAX_MESSAGE_BYTES {
                return Err(CatalogError::InvalidEnglish);
            }
        }
    }
    Ok(())
}

fn validate_translation(bundle: &Bundle, require_builtin_attributes: bool) -> Vec<String> {
    let mut warnings = Vec::new();
    for id in REQUIRED_IDS {
        let args = required_sample_args(id);
        for attribute in ATTRIBUTES {
            if !require_builtin_attributes
                && bundle
                    .get_message(id)
                    .and_then(|message| message.get_attribute(attribute))
                    .is_none()
            {
                continue;
            }
            if format_attribute(bundle, id, attribute, &args)
                .is_none_or(|text| text.len() > MAX_MESSAGE_BYTES)
            {
                warnings.push(format!("{id}.{attribute} falls back to English"));
            }
        }
    }
    warnings
}

fn required_sample_args(id: &str) -> FluentArgs<'static> {
    let mut args = FluentArgs::new();
    if id.starts_with("remote-") && id != "remote-command-unsupported" {
        for (name, value) in [
            ("reason", "busy"),
            ("value", "146520000"),
            ("field", "rx_hz"),
            ("state", "applied"),
            ("catalog", "memories"),
            ("name", "local repeater"),
        ] {
            args.set(name, value);
        }
        for (name, value) in [
            ("code", 0),
            ("selector", 1),
            ("units", 1),
            ("available", 1),
            ("enum", 1),
            ("read", 1),
            ("write", 1),
            ("minimum", 0),
            ("maximum", 48000),
            ("places", 0),
        ] {
            args.set(name, value);
        }
        return args;
    }
    match id {
        "phone-dial-failure" => args.set("reason", "busy"),
        "operation-result" => args.set("result", "failed"),
        "phone-authentication" => {
            args.set("state", "login");
        }
        "voice-menu" => {
            args.set("state", "menu");
            args.set("voice", "shown");
            args.set("phone", "shown");
            args.set("announcement", "shown");
            args.set("terminator", "pound");
            args.set("back", "star");
            args.set("review_action", "send");
        }
        "voice-announcement-choice" => {
            args.set("name", "Test announcement");
            args.set("terminator", "pound");
            args.set("back", "star");
        }
        "voice-unread" => {
            args.set("callsign", "K1ABC");
            args.set("count", 2);
        }
        "echo-peer-identity" => {
            args.set("mode", "both");
            args.set("node", "123456");
            args.set("callsign", "W1XYZ-R");
        }
        "incoming-text" => {
            args.set("source", "2000");
            args.set("kind", "node");
            args.set("body", "test message");
        }
        "dtmf-symbol" => {
            args.set("symbol", "*");
            args.set("kind", "star");
        }
        "link-status" => {
            args.set("count", 2);
            args.set("peer", "2000");
            args.set("mode", "transceive");
        }
        "last-keyed" | "peer-connected-local" | "peer-disconnected-local" => {
            args.set("peer", "2000");
        }
        "peer-connected-third-party" | "peer-disconnected-third-party" => {
            args.set("first", "1000");
            args.set("second", "2000");
        }
        "day-of-week" => args.set("day", "friday"),
        "time-announcement" => {
            args.set("greeting_text", "Good Morning");
            args.set("greeting_tts", "Good morning");
            args.set("time", "12:00 AM");
        }
        "loop-rejected" | "remote-command-unsupported" => args.set("node", "2000"),
        "priority-group-selected" => {
            args.set("group", "test group");
            args.set("peer", "2000");
        }
        "priority-group-unavailable" => args.set("group", "test group"),
        "scheduled-link-change" => {
            args.set("target", "test group");
            args.set("direction", "connect");
            args.set("time_remaining", "1 minute");
        }
        "repeater-timed-out" => args.set("duration", "3 minutes"),
        "duration-unit" => {
            args.set("unit", "second");
            args.set("count", 60);
        }
        "duration-join" => {
            args.set("head", "1 minute");
            args.set("tail", "30 seconds");
            args.set("position", "last");
        }
        "parrot-levels" => {
            args.set("peak_dbfs", -3);
            args.set("rms_dbfs", -18);
        }
        _ => {}
    }
    args
}

// Resolve first so only variables the chosen Fluent branch actually reads can replace the segment.
fn format_candidate_pattern(
    bundle: &Bundle,
    pattern: &fluent_syntax::ast::Pattern<&str>,
    args: &FluentArgs<'_>,
    inherited: Option<&InheritedArguments>,
    valid: impl FnOnce(&str) -> bool,
) -> Option<CandidateText> {
    use fluent_bundle::{
        FluentError,
        resolver::{ResolverError, errors::ReferenceKind},
    };
    let mut errors = Vec::new();
    let rendered = bundle.format_pattern(pattern, Some(args), &mut errors);
    if errors.is_empty() {
        return valid(&rendered).then(|| CandidateText::Form(rendered.into_owned()));
    }
    let inherited = inherited?;
    errors.iter().find_map(|error| {
        let FluentError::ResolverError(ResolverError::Reference(ReferenceKind::Variable { id })) =
            error
        else {
            return None;
        };
        inherited
            .unavailable
            .get(id)
            .cloned()
            .map(CandidateText::Unavailable)
    })
}

fn format_attribute(
    bundle: &Bundle,
    id: &str,
    attribute: &str,
    args: &FluentArgs<'_>,
) -> Option<String> {
    let message = bundle.get_message(id)?;
    let pattern = message.get_attribute(attribute)?.value();
    let mut errors = Vec::new();
    let rendered = bundle.format_pattern(pattern, Some(args), &mut errors);
    errors.is_empty().then(|| rendered.into_owned())
}

fn catalog_path(directory: &Path, locale: &str) -> PathBuf {
    directory.join(format!("{locale}.ftl"))
}

fn read_optional(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

#[cfg(test)]
#[path = "messages_file_tests.rs"]
mod file_tests;
