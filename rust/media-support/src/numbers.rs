//! Conservative reusable cardinal, digit and clock phrases for English Piper voices.
use std::borrow::Cow;

const NUMBERS: [&str; 60] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "10", "11",
    "12", "13", "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27",
    "28", "29", "30", "31", "32", "33", "34", "35", "36", "37", "38", "39", "40", "41", "42", "43",
    "44", "45", "46", "47", "48", "49", "50", "51", "52", "53", "54", "55", "56", "57", "58", "59",
];

// Spellings verified against the English Piper phonemizer. "ay" and "eff"
// sound like I and E-F-F in its en-us dictionary.
const LETTERS: [&str; 26] = [
    "eigh",
    "bee",
    "see",
    "dee",
    "ee",
    "ef",
    "gee",
    "aitch",
    "eye",
    "jay",
    "kay",
    "ell",
    "em",
    "en",
    "oh",
    "pee",
    "cue",
    "ar",
    "ess",
    "tee",
    "yoo",
    "vee",
    "double yoo",
    "ex",
    "why",
    "zee",
];
const TENS: [&str; 4] = ["60", "70", "80", "90"];

const MAGNITUDES: [(u64, &str); 6] = [
    (1_000_000_000_000_000_000, "quintillion"),
    (1_000_000_000_000_000, "quadrillion"),
    (1_000_000_000_000, "trillion"),
    (1_000_000_000, "billion"),
    (1_000_000, "million"),
    (1_000, "thousand"),
];

/// Detect the actual English phonemizer selection, falling back to the model's language tag.
pub(crate) fn is_english_model(config: &serde_json::Value) -> bool {
    config
        .pointer("/espeak/voice")
        .and_then(serde_json::Value::as_str)
        .filter(|voice| !voice.is_empty())
        .or_else(|| {
            config
                .pointer("/language/code")
                .and_then(serde_json::Value::as_str)
        })
        .and_then(|tag| tag.split(['-', '_']).next())
        .is_some_and(|language| language.eq_ignore_ascii_case("en"))
}

fn ascii_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn integer(text: &str) -> Option<u64> {
    let mut groups = text.split(',');
    let first = groups.next()?;
    let grouped = text.contains(',');
    if !ascii_digits(first)
        || (first.starts_with('0') && (grouped || first.len() > 1))
        || (grouped && first.len() > 3)
    {
        return None;
    }
    let mut number = first.parse::<u64>().ok()?;
    for group in groups {
        if group.len() != 3 || !ascii_digits(group) {
            return None;
        }
        number = number
            .checked_mul(1_000)?
            .checked_add(group.parse().ok()?)?;
    }
    Some(number)
}

fn group<'a>(value: u64, parts: &mut Vec<Cow<'a, str>>) {
    let hundreds = value / 100;
    let remainder = value % 100;
    if hundreds > 0 {
        parts.push(Cow::Borrowed(NUMBERS[hundreds as usize]));
        parts.push(Cow::Borrowed("hundred"));
    }
    if let Some(number) = NUMBERS.get(remainder as usize) {
        if remainder > 0 || hundreds == 0 {
            parts.push(Cow::Borrowed(number));
        }
    } else {
        parts.push(Cow::Borrowed(TENS[(remainder / 10 - 6) as usize]));
        if remainder % 10 != 0 {
            parts.push(Cow::Borrowed(NUMBERS[(remainder % 10) as usize]));
        }
    }
}

/// Split a strict ASCII cardinal quantity with a possible sign, grouping, or decimal point.
/// Leading-zero integers and malformed or overflowing magnitudes remain opaque.
pub(crate) fn quantity(token: &str) -> Option<Vec<Cow<'_, str>>> {
    let (sign, magnitude) = if let Some(rest) = token.strip_prefix('-') {
        (Some("minus"), rest)
    } else if let Some(rest) = token.strip_prefix('+') {
        (Some("plus"), rest)
    } else {
        (None, token)
    };
    let (whole, fraction) = match magnitude.split_once('.') {
        Some((whole, fraction)) if ascii_digits(fraction) => (whole, Some(fraction)),
        Some(_) => return None,
        None => (magnitude, None),
    };
    let mut value = integer(whole)?;
    let mut parts = Vec::new();
    if let Some(sign) = sign {
        parts.push(Cow::Borrowed(sign));
    }
    if value == 0 {
        parts.push(Cow::Borrowed(NUMBERS[0]));
    }
    for (scale, word) in MAGNITUDES {
        if value >= scale {
            group(value / scale, &mut parts);
            parts.push(Cow::Borrowed(word));
            value %= scale;
        }
    }
    if value > 0 {
        group(value, &mut parts);
    }
    if let Some(fraction) = fraction {
        parts.push(Cow::Borrowed("point"));
        parts.extend(
            fraction
                .bytes()
                .map(|digit| Cow::Borrowed(NUMBERS[(digit - b'0') as usize])),
        );
    }
    Some(parts)
}

/// Recognize comma-marked spellings from radio identities and spoken digit sequences.
pub(crate) fn spelling(token: &str) -> Option<(usize, Vec<Cow<'_, str>>)> {
    let (prefix, rest) = token.split_once(',')?;
    let (label, glyphs) = if prefix.eq_ignore_ascii_case("node") {
        (prefix.len(), rest)
    } else {
        (0, token)
    };
    let words = glyphs
        .split(',')
        .map(str::trim_ascii)
        .map(|glyph| {
            let &[letter] = glyph.as_bytes() else {
                return None;
            };
            let name = match letter.to_ascii_uppercase() {
                letter @ b'A'..=b'Z' => LETTERS[(letter - b'A') as usize],
                b'0'..=b'9' => NUMBERS[(letter - b'0') as usize],
                b'-' => "dash",
                b'/' => "slash",
                _ => return None,
            };
            Some(Cow::Borrowed(name))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((label, words))
}

/// Isolated labels need a short join when played in sequence.
pub(crate) fn compact_clip(text: &str) -> bool {
    NUMBERS.contains(&text)
        || LETTERS.contains(&text)
        || TENS.contains(&text)
        || MAGNITUDES.iter().any(|(_, word)| *word == text)
        || matches!(
            text,
            "point"
                | "minus"
                | "plus"
                | "hundred"
                | "dash"
                | "slash"
                | "A.M."
                | "P.M."
                | "A.M"
                | "P.M"
        )
}

/// Split a stock English clock value while preserving its audible leading minute zeros.
/// Punctuated letter names keep the same AM/PM pronunciation when synthesized alone.
pub(crate) fn clock(tail: &str) -> Option<Vec<Cow<'_, str>>> {
    let (value, final_period) = tail
        .strip_suffix('.')
        .map_or((tail, false), |bare| (bare, true));
    let (time, suffix) = if let Some((time, suffix)) = value.split_once(' ') {
        let phonemes = match (suffix, final_period) {
            ("AM", true) => "A.M.",
            ("AM", false) => "A.M",
            ("PM", true) => "P.M.",
            ("PM", false) => "P.M",
            _ => return None,
        };
        (time, Some(phonemes))
    } else {
        (value, None)
    };
    let (hour, minute) = time.split_once(':')?;
    if !(1..=2).contains(&hour.len())
        || minute.len() != 2
        || !ascii_digits(hour)
        || !ascii_digits(minute)
    {
        return None;
    }
    let hour = hour.parse::<usize>().ok()?;
    let minute = minute.parse::<usize>().ok()?;
    if hour >= 24 || minute >= 60 || (suffix.is_some() && !(1..=12).contains(&hour)) {
        return None;
    }
    let mut parts = vec![Cow::Borrowed(NUMBERS[hour])];
    if minute < 10 {
        parts.push(Cow::Borrowed(NUMBERS[0]));
    }
    parts.push(Cow::Borrowed(NUMBERS[minute]));
    if let Some(suffix) = suffix {
        parts.push(Cow::Borrowed(suffix));
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalized_cardinals_reuse_small_numbers_and_magnitude_words() {
        assert_eq!(quantity("0").unwrap(), ["zero"]);
        assert_eq!(quantity("59").unwrap(), ["59"]);
        assert_eq!(quantity("60").unwrap(), ["60"]);
        assert_eq!(quantity("93").unwrap(), ["90", "three"]);
        assert_eq!(quantity("100").unwrap(), ["one", "hundred"]);
        assert_eq!(quantity("9,000").unwrap(), ["nine", "thousand"]);
        assert_eq!(
            quantity("1,002,345").unwrap(),
            [
                "one", "million", "two", "thousand", "three", "hundred", "45"
            ]
        );
        assert_eq!(
            quantity("-0.05").unwrap(),
            ["minus", "zero", "point", "zero", "five"]
        );
        assert_eq!(
            quantity("+1,234.90").unwrap(),
            [
                "plus", "one", "thousand", "two", "hundred", "34", "point", "nine", "zero"
            ]
        );
        assert_eq!(
            quantity("1,000,000,000,000,000,000").unwrap(),
            ["one", "quintillion"]
        );
    }

    #[test]
    fn quantities_do_not_guess_at_identifiers_or_malformed_numbers() {
        for token in [
            "",
            "−1",
            "+",
            "+01",
            "--2",
            "01",
            "0,125",
            "12,34",
            "1200,000",
            "2,345,",
            ".5",
            "1.",
            "1.2.3",
            "1.2,3",
            "2e1",
            "２０",
            "2026-12-02",
            "524951A",
            "N0CALL",
            "18,446,744,073,709,551,616",
        ] {
            assert_eq!(quantity(token), None, "{token:?}");
        }
    }

    #[test]
    fn only_comma_marked_single_glyphs_form_spelled_sequences() {
        assert_eq!(
            spelling("5,2,4,9,5,1").unwrap(),
            (
                0,
                ["five", "two", "four", "nine", "five", "one"]
                    .map(Cow::Borrowed)
                    .into()
            )
        );
        assert_eq!(
            spelling("node,0").unwrap(),
            (4, vec![Cow::Borrowed("zero")])
        );
        assert_eq!(
            spelling("A, 4, z").unwrap(),
            (0, ["eigh", "four", "zee"].map(Cow::Borrowed).into())
        );
        for text in ["5", "1,000", "1,,2", "1,2,", "node,", "+5,2", "5,02"] {
            assert_eq!(spelling(text), None, "{text:?}");
        }
    }

    #[test]
    fn clock_preserves_spoken_zeros_and_letter_names() {
        assert_eq!(
            clock("5:08 AM.").unwrap(),
            ["five", "zero", "eight", "A.M."]
        );
        assert_eq!(clock("12:05 PM.").unwrap(), ["12", "zero", "five", "P.M."]);
        assert_eq!(clock("5:51 AM").unwrap(), ["five", "51", "A.M"]);
        assert_eq!(clock("23:01.").unwrap(), ["23", "zero", "one"]);
        assert_eq!(clock("05:00.").unwrap(), ["five", "zero", "zero"]);
        assert_eq!(clock("00:00.").unwrap(), ["zero", "zero", "zero"]);
        for text in [
            "5:+8 AM.",
            "5:8 AM.",
            "13:08 AM.",
            "0:01 AM.",
            "24:00.",
            "23:60.",
            "12:05 PM please.",
            "5:30 am.",
            "5:30 AM..",
            "05:30:01.",
            "5:30 AM?",
        ] {
            assert_eq!(clock(text), None, "{text:?}");
        }
    }

    #[test]
    fn locale_gate_prefers_the_model_phonemizer() {
        assert!(is_english_model(&json!({"espeak":{"voice":"en-us"}})));
        assert!(is_english_model(&json!({"language":{"code":"en_US"}})));
        assert!(is_english_model(&json!({"espeak":{"voice":"en-GB-x-rp"}})));
        assert!(!is_english_model(
            &json!({"espeak":{"voice":"fr"},"language":{"code":"en_US"}})
        ));
        assert!(!is_english_model(&json!({"language":{"code":"fr_FR"}})));
        assert!(!is_english_model(&json!({})));
    }
}
