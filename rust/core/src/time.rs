//! Deterministic local-time announcement formatting.

use crate::messages::{Daypart, Message, MessageArgument, MessageCatalog, MessageForms};
use std::{collections::BTreeMap, fmt};

const COMPONENT_BOUNDARY: &str = "\u{2063}";

/// Supported clock-display modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeFormat {
    /// Twelve-hour clock with an AM or PM suffix.
    TwelveHour,
    /// Zero-padded twenty-four-hour clock.
    TwentyFourHour,
}

/// A complete speech announcement and its matching Morse clock text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeAnnouncement {
    text: String,
    speech: String,
    morse: String,
}

/// A time-announcement input failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeAnnouncementError {
    /// The numeric clock-format selector is neither 12 nor 24.
    InvalidFormat,
    /// The supplied hour or minute is outside civil-time bounds.
    InvalidTime,
}

impl fmt::Display for TimeAnnouncementError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidFormat => "invalid time announcement format",
            Self::InvalidTime => "invalid civil time",
        })
    }
}

impl std::error::Error for TimeAnnouncementError {}

impl TryFrom<u64> for TimeFormat {
    type Error = TimeAnnouncementError;

    /// Convert the configured numeric mode into a typed clock format.
    fn try_from(value: u64) -> Result<Self, Self::Error> {
        match value {
            12 => Ok(Self::TwelveHour),
            24 => Ok(Self::TwentyFourHour),
            _ => Err(TimeAnnouncementError::InvalidFormat),
        }
    }
}

impl TimeFormat {
    /// Format a clock value without adding greeting/announcement wording or reading host time.
    pub fn clock(self, hour: i32, minute: i32) -> Result<String, TimeAnnouncementError> {
        self.written_clock(hour, minute, None)
    }

    /// Format a clock value for display, speech, and Morse in the current locale.
    /// Passing seconds requests an explicit seconds component.
    pub fn forms(
        self,
        hour: i32,
        minute: i32,
        seconds: Option<i32>,
        catalog: &MessageCatalog,
    ) -> Result<MessageForms, TimeAnnouncementError> {
        self.clock_forms(hour, minute, seconds, catalog, " ")
    }

    /// Keep locale-ordered boundaries between clock components for controller speech assembly.
    pub(crate) fn fragment_forms(
        self,
        hour: i32,
        minute: i32,
        seconds: Option<i32>,
        catalog: &MessageCatalog,
    ) -> Result<MessageForms, TimeAnnouncementError> {
        let mut forms = self.clock_forms(hour, minute, seconds, catalog, COMPONENT_BOUNDARY)?;
        let start = if seconds.is_some() {
            '\u{2068}'
        } else {
            '\u{2067}'
        };
        forms.tts.insert(0, start);
        forms.tts.push('\u{2069}');
        Ok(forms)
    }

    fn display_hour(self, hour: i32) -> i32 {
        match self {
            Self::TwelveHour => (hour + 11) % 12 + 1,
            Self::TwentyFourHour => hour,
        }
    }

    fn written_clock(
        self,
        hour: i32,
        minute: i32,
        seconds: Option<i32>,
    ) -> Result<String, TimeAnnouncementError> {
        if !(0..=23).contains(&hour)
            || !(0..=59).contains(&minute)
            || seconds.is_some_and(|second| !(0..=59).contains(&second))
        {
            return Err(TimeAnnouncementError::InvalidTime);
        }
        let second = seconds.map_or_else(String::new, |second| format!(":{second:02}"));
        let clock_hour = self.display_hour(hour);
        let period = if hour < 12 { "AM" } else { "PM" };
        Ok(match self {
            Self::TwelveHour => format!("{clock_hour}:{minute:02}{second} {period}"),
            Self::TwentyFourHour => format!("{clock_hour:02}:{minute:02}{second}"),
        })
    }

    fn clock_forms(
        self,
        hour: i32,
        minute: i32,
        seconds: Option<i32>,
        catalog: &MessageCatalog,
        join: &str,
    ) -> Result<MessageForms, TimeAnnouncementError> {
        let written = self.written_clock(hour, minute, seconds)?;
        let clock_hour = self.display_hour(hour);
        let exact_hour = minute == 0 && seconds.unwrap_or_default() == 0;
        let twelve_hour = self == Self::TwelveHour;
        let read = |value, padded| clock_number(catalog, value, padded, join);
        let second = seconds.unwrap_or_default();
        catalog
            .format_named(
                match self {
                    Self::TwelveHour => "clock-twelve-hour",
                    Self::TwentyFourHour => "clock-twenty-four-hour",
                },
                &BTreeMap::from([
                    ("clock".into(), literal(&written)),
                    ("join".into(), literal(join)),
                    (
                        "hour".into(),
                        literal(&read(clock_hour, !twelve_hour && hour > 0)?),
                    ),
                    ("minute".into(), literal(&read(minute, true)?)),
                    ("second".into(), literal(&read(second, twelve_hour)?)),
                    (
                        "second_number".into(),
                        MessageArgument::Number(second.into()),
                    ),
                    ("exact_hour".into(), yes_no(exact_hour)),
                    (
                        "include_seconds".into(),
                        yes_no(seconds.is_some() && !exact_hour),
                    ),
                    (
                        "period".into(),
                        literal(if hour < 12 { "am" } else { "pm" }),
                    ),
                ]),
            )
            .map_err(|_| TimeAnnouncementError::InvalidFormat)
    }
}

fn literal(text: &str) -> MessageArgument {
    MessageArgument::Forms(MessageForms {
        text: text.into(),
        tts: text.into(),
        morse: text.into(),
    })
}

fn yes_no(value: bool) -> MessageArgument {
    literal(if value { "yes" } else { "no" })
}

fn clock_number(
    catalog: &MessageCatalog,
    number: i32,
    pad: bool,
    join: &str,
) -> Result<String, TimeAnnouncementError> {
    catalog
        .format_named(
            if pad && number < 10 {
                "clock-padded"
            } else {
                "clock-cardinal"
            },
            &BTreeMap::from([
                ("number".into(), MessageArgument::Number(number.into())),
                ("join".into(), literal(join)),
            ]),
        )
        .map(|forms| forms.tts)
        .map_err(|_| TimeAnnouncementError::InvalidFormat)
}

/// Warm the localized cardinal words shared by time, duration, and quantity speech.
pub(crate) fn clock_cardinals(catalog: &MessageCatalog) -> impl Iterator<Item = String> + '_ {
    (0..60).filter_map(move |number| clock_number(catalog, number, false, " ").ok())
}

impl TimeAnnouncement {
    /// Format a supplied local civil time without reading a system clock.
    pub fn format(
        hour: i32,
        minute: i32,
        format: TimeFormat,
        catalog: &MessageCatalog,
    ) -> Result<Self, TimeAnnouncementError> {
        Self::format_with_seconds(hour, minute, None, format, catalog)
    }

    /// Format local civil time, optionally including explicit seconds.
    pub fn format_with_seconds(
        hour: i32,
        minute: i32,
        seconds: Option<i32>,
        format: TimeFormat,
        catalog: &MessageCatalog,
    ) -> Result<Self, TimeAnnouncementError> {
        Self::announce(hour, format.forms(hour, minute, seconds, catalog)?, catalog)
    }

    /// Keep localized clock component boundaries for assembling the prepared speech.
    pub(crate) fn format_with_fragments(
        hour: i32,
        minute: i32,
        format: TimeFormat,
        catalog: &MessageCatalog,
    ) -> Result<Self, TimeAnnouncementError> {
        Self::announce(
            hour,
            format.fragment_forms(hour, minute, None, catalog)?,
            catalog,
        )
    }

    fn announce(
        hour: i32,
        clock: MessageForms,
        catalog: &MessageCatalog,
    ) -> Result<Self, TimeAnnouncementError> {
        let daypart = match hour {
            0..=11 => Daypart::Morning,
            12..=16 => Daypart::Afternoon,
            _ => Daypart::Evening,
        };
        let greeting = catalog
            .format(&Message::Greeting { daypart })
            .map_err(|_| TimeAnnouncementError::InvalidFormat)?;
        let forms = catalog
            .format_named(
                "time-announcement",
                &BTreeMap::from([
                    ("greeting_text".into(), literal(&greeting.text)),
                    ("greeting_tts".into(), literal(&greeting.tts)),
                    ("time".into(), MessageArgument::Forms(clock)),
                ]),
            )
            .map_err(|_| TimeAnnouncementError::InvalidFormat)?;
        Ok(Self {
            text: forms.text,
            speech: forms.tts,
            morse: forms.morse,
        })
    }

    /// Borrow the text/status form of the announcement.
    pub fn text(&self) -> &str {
        &self.text
    }
    /// Borrow the complete spoken announcement.
    pub fn speech(&self) -> &str {
        &self.speech
    }

    /// Borrow the clock text intended for Morse playback.
    pub fn morse(&self) -> &str {
        &self.morse
    }
}
