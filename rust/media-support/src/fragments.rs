//! Text boundaries that let Piper produce complete, separately reusable frames.

use crate::numbers;
use std::borrow::Cow;

const CLOCK_CUE: &str = "The time is";
const MAX_FRAGMENTS: usize = 24;
const BREAKS: [char; 6] = ['.', '!', '?', ',', ';', ':'];

pub(crate) enum Fragment<'a> {
    Text(Cow<'a, str>),
    Pause,
}

/// Separate clauses and recognizable numeric values while preserving unknown tokens.
pub(crate) fn split(text: &str, english: bool) -> Vec<Fragment<'_>> {
    let mut fragments = Vec::new();
    let mut start = 0;
    for (index, mark) in text.char_indices() {
        if !BREAKS.contains(&mark) {
            continue;
        }
        let boundary = index + mark.len_utf8();
        let following = &text[boundary..];
        let next = following.trim_start();
        let before = &text[start..index];
        if next.len() == following.len()
            || next.is_empty()
            || mark == '.' && ends_in_abbreviation(before)
            || mark == ',' && numeric_comma(before, next)
        {
            continue;
        }
        let clause = split_clause(text[start..boundary].trim(), english);
        let pause = english
            && clause
                .last()
                .is_some_and(|text| numbers::compact_clip(text));
        if fragments.len() + clause.len() + usize::from(pause) >= MAX_FRAGMENTS {
            break;
        }
        fragments.extend(clause.into_iter().map(Fragment::Text));
        if pause {
            fragments.push(Fragment::Pause);
        }
        start = boundary;
    }
    let remainder = text[start..].trim();
    let remainder = if remainder.is_empty() {
        text
    } else {
        remainder
    };
    let tail = split_clause(remainder, english);
    if fragments.len() + tail.len() <= MAX_FRAGMENTS {
        fragments.extend(tail.into_iter().map(Fragment::Text));
    } else {
        fragments.push(Fragment::Text(if english {
            transliterate(remainder)
        } else {
            Cow::Borrowed(remainder)
        }));
    }
    fragments
}

/// Render comma-marked spellings in one-shot English Piper requests.
pub(crate) fn transliterate(text: &str) -> Cow<'_, str> {
    if !text.contains(',') {
        return Cow::Borrowed(text);
    }
    let mut spoken = String::new();
    for segment in text.split_inclusive(char::is_whitespace) {
        let word = segment.trim_end();
        let token = word.trim_end_matches(BREAKS);
        let Some((label, names)) = numbers::spelling(token) else {
            spoken.push_str(segment);
            continue;
        };
        if label != 0 {
            spoken.push_str(&token[..label]);
            spoken.push(' ');
        }
        spoken.push_str(&names.join(" "));
        spoken.push_str(&segment[token.len()..]);
    }
    Cow::Owned(spoken)
}

fn split_clause(text: &str, english: bool) -> Vec<Cow<'_, str>> {
    if let Some(tail) = text
        .strip_prefix(CLOCK_CUE)
        .and_then(|rest| rest.strip_prefix(' '))
        && let Some(time) = numbers::clock(tail)
    {
        let mut fragments = vec![Cow::Borrowed(CLOCK_CUE)];
        if english {
            fragments.extend(time);
        } else {
            fragments.push(Cow::Borrowed(tail));
        }
        return fragments;
    }
    if !english {
        return vec![Cow::Borrowed(text)];
    }
    let mut fragments = Vec::new();
    let mut prefix = 0;
    let mut remaining = text.trim_start();
    while !remaining.is_empty() {
        let offset = text.len() - remaining.len();
        let length = remaining
            .find(char::is_whitespace)
            .unwrap_or(remaining.len());
        let token = remaining[..length].trim_end_matches(BREAKS);
        remaining = remaining[length..].trim_start();
        let Some((label, values)) = numeric_token(token, remaining) else {
            continue;
        };
        if fragments.len() + values.len() + 1 >= MAX_FRAGMENTS {
            fragments.push(transliterate(text[prefix..].trim()));
            return fragments;
        }
        push_text(&mut fragments, &text[prefix..offset + label]);
        fragments.extend(values);
        prefix = offset + length;
    }
    if fragments.is_empty() {
        fragments.push(Cow::Borrowed(text));
    } else {
        push_text(&mut fragments, &text[prefix..]);
    }
    fragments
}

fn push_text<'a>(fragments: &mut Vec<Cow<'a, str>>, value: &'a str) {
    let value = value.trim();
    if value
        .chars()
        .any(|ch| !ch.is_whitespace() && !BREAKS.contains(&ch))
    {
        fragments.push(Cow::Borrowed(value));
    }
}

fn numeric_token<'a>(token: &'a str, following: &str) -> Option<(usize, Vec<Cow<'a, str>>)> {
    if let Some(spelling) = numbers::spelling(token) {
        return Some(spelling);
    }
    let is_small = token.parse::<u8>().is_ok_and(|value| value < 60);
    let next = following
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_end_matches(BREAKS);
    if is_small || token.contains([',', '.']) || token.starts_with(['+', '-']) || measurement(next)
    {
        return numbers::quantity(token).map(|values| (0, values));
    }
    None
}

fn measurement(word: &str) -> bool {
    [
        "volt",
        "volts",
        "amp",
        "amps",
        "degrees",
        "watt",
        "watts",
        "joule",
        "joules",
        "revolutions",
        "percent",
        "decibels",
        "hertz",
        "kilohertz",
        "megahertz",
        "mhz",
        "second",
        "seconds",
        "minute",
        "minutes",
        "hour",
        "hours",
        "day",
        "days",
    ]
    .iter()
    .any(|unit| word.eq_ignore_ascii_case(unit))
}

fn numeric_comma(before: &str, after: &str) -> bool {
    before.ends_with(|ch: char| ch.is_ascii_digit())
        && after.starts_with(|ch: char| ch.is_ascii_digit())
}

fn ends_in_abbreviation(before: &str) -> bool {
    let Some(word) = before.split_whitespace().next_back() else {
        return true;
    };
    let word =
        word.trim_matches(|character: char| !character.is_alphanumeric() && character != '.');
    word.chars().count() <= 1
        || word.contains('.')
        || [
            "Mr", "Mrs", "Ms", "Dr", "St", "Jr", "Sr", "Prof", "Rev", "Capt", "Lt", "Col", "Gen",
            "etc", "vs", "No",
        ]
        .iter()
        .any(|short| word.eq_ignore_ascii_case(short))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str, english: bool) -> Vec<Cow<'_, str>> {
        super::split(text, english)
            .into_iter()
            .map(|part| match part {
                Fragment::Text(value) => value,
                Fragment::Pause => Cow::Borrowed("<pause>"),
            })
            .collect()
    }

    #[test]
    fn splits_clock_into_reusable_values_only_for_an_english_voice() {
        assert_eq!(
            split("Good Morning. The time is 5:50 AM.", true),
            ["Good Morning.", "The time is", "five", "50", "A.M."]
        );
        assert_eq!(
            split("The time is 23:01.", true),
            ["The time is", "23", "zero", "one"]
        );
        assert_eq!(
            split("The time is 23:01.", false),
            ["The time is", "23:01."]
        );
        assert_eq!(
            split("The time is normally 6:00.", true),
            ["The time is normally 6:00."]
        );
    }

    #[test]
    fn preserves_identifiers_abbreviations_and_utf8_clause_boundaries() {
        assert_eq!(
            split(
                "Dr. García will call from N0CALL/P at 445.975 MHz. Please stand by.",
                false
            ),
            [
                "Dr. García will call from N0CALL/P at 445.975 MHz.",
                "Please stand by."
            ]
        );
        assert_eq!(
            split("Contact A. B. Smith.", true),
            ["Contact A. B. Smith."]
        );
        assert_eq!(
            split("Status: ready; node 524951, standby.", true),
            ["Status:", "ready;", "node 524951,", "standby."]
        );
        assert_eq!(
            split("Bonjour! Écoutez la station.", false),
            ["Bonjour!", "Écoutez la station."]
        );
        assert_eq!(
            split("Station W1XYZ-R at 192.168.0.102.", true),
            ["Station W1XYZ-R at 192.168.0.102."]
        );
        assert_eq!(split("Node 001234, wait.", true), ["Node 001234,", "wait."]);
    }

    #[test]
    fn separates_reusable_numbers_from_surrounding_meter_phrases() {
        assert_eq!(
            split(
                "Voltage is -4.25 volts, temperature is 13.80 degrees Celsius.",
                true
            ),
            [
                "Voltage is",
                "minus",
                "four",
                "point",
                "two",
                "five",
                "volts,",
                "temperature is",
                "13",
                "point",
                "eight",
                "zero",
                "degrees Celsius."
            ]
        );
        assert_eq!(
            split("Counter is 1234567 revolutions per minute.", true),
            [
                "Counter is",
                "one",
                "million",
                "two",
                "hundred",
                "34",
                "thousand",
                "five",
                "hundred",
                "60",
                "seven",
                "revolutions per minute."
            ]
        );
        assert_eq!(
            split("Remote node,5,2,4,9,5,1 is ready.", true),
            [
                "Remote node",
                "five",
                "two",
                "four",
                "nine",
                "five",
                "one",
                "is ready."
            ]
        );
        assert_eq!(
            split("Pressure is 1, 2, 3.", true),
            ["Pressure is", "one", "two", "three"]
        );
        assert_eq!(
            split("Voltage is 12.5 volts.", false),
            ["Voltage is 12.5 volts."]
        );
    }

    #[test]
    fn marked_identifiers_use_fixed_letter_and_digit_names() {
        assert_eq!(
            split("Testing A,F,0,L,R,U,W,Z,-,/,9.", true),
            [
                "Testing",
                "eigh",
                "ef",
                "zero",
                "ell",
                "ar",
                "yoo",
                "double yoo",
                "zee",
                "dash",
                "slash",
                "nine"
            ]
        );
        assert_eq!(
            split("Connecting to node,5,0,6,3,1,5.", true),
            [
                "Connecting to node",
                "five",
                "zero",
                "six",
                "three",
                "one",
                "five"
            ]
        );
        assert_eq!(
            split("Repeater K,G,0,B,P. Stand by.", true),
            [
                "Repeater",
                "kay",
                "gee",
                "zero",
                "bee",
                "pee",
                "<pause>",
                "Stand by."
            ]
        );
        assert_eq!(split("Status for A,F,0.", false), ["Status for A,F,0."]);
        assert_eq!(
            split("I see a curious bird. W1XYZ-R is listening.", true),
            ["I see a curious bird.", "W1XYZ-R is listening."]
        );
    }

    #[test]
    fn one_shot_translates_marked_spellings_and_retains_source_punctuation() {
        assert_eq!(
            transliterate(
                "He is A,F,0.
Node node,5,2,4 saves 1,234 samples."
            ),
            "He is eigh ef zero.
Node node five two four saves 1,234 samples."
        );
    }

    #[test]
    fn long_marked_spellings_use_one_spoken_frame_within_the_bound() {
        assert_eq!(
            split(
                "Repeat A,B,C,D,E,F,G,H,I,J,K,L,M,N,O,P,Q,R,S,T,U,V,W,X,Y,Z.",
                true
            ),
            [
                "Repeat eigh bee see dee ee ef gee aitch eye jay kay ell em en oh pee cue ar ess tee yoo vee double yoo ex why zee."
            ]
        );
    }

    #[test]
    fn oversized_fragment_plans_keep_the_unprocessed_text() {
        let prompt = "Test, ".repeat(33) + "final phrase.";
        let fragments = split(&prompt, true);
        assert!(fragments.len() <= MAX_FRAGMENTS);
        assert!(fragments.last().unwrap().ends_with("final phrase."));
        assert_eq!(fragments.join(" "), prompt);
    }
}
