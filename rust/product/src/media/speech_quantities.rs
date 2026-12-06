//! Reusable English cardinal and decimal fragments for numeric meter readings.
use std::borrow::Cow;

const NUMBERS: [&str; 60] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "10", "11",
    "12", "13", "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27",
    "28", "29", "30", "31", "32", "33", "34", "35", "36", "37", "38", "39", "40", "41", "42", "43",
    "44", "45", "46", "47", "48", "49", "50", "51", "52", "53", "54", "55", "56", "57", "58", "59",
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

#[cfg(test)]
mod tests {
    use super::quantity;

    #[test]
    fn signed_readings_use_cached_cardinals_and_decimal_digits() {
        for (input, expected) in [
            ("+0.05", &["plus", "zero", "point", "zero", "five"][..]),
            (
                "-1,060.7",
                &["minus", "one", "thousand", "60", "point", "seven"][..],
            ),
            (
                "307,802",
                &[
                    "three", "hundred", "seven", "thousand", "eight", "hundred", "two",
                ][..],
            ),
            (
                "700,094",
                &["seven", "hundred", "thousand", "90", "four"][..],
            ),
            ("0", &["zero"][..]),
        ] {
            let parts = quantity(input).unwrap();
            let spoken: Vec<_> = parts.iter().map(|part| part.as_ref()).collect();
            assert_eq!(spoken, expected, "{input}");
        }
    }

    #[test]
    fn identifiers_and_malformed_readings_remain_opaque() {
        for input in [
            "", "+", "-", "01", "0,123", "1234,000", "1,20", "1,2a0", "1,,200", "1.", ".1",
            "1.2.3", "1e5", "NaN", "−2", "١٥",
        ] {
            assert!(quantity(input).is_none(), "{input}");
        }
    }

    #[test]
    fn grouped_readings_respect_the_same_unsigned_limit() {
        let maximum = quantity("18,446,744,073,709,551,615").unwrap();
        assert_eq!(quantity("18446744073709551615").unwrap(), maximum);
        assert_eq!(&maximum[..2], &["18", "quintillion"]);
        assert_eq!(&maximum[maximum.len() - 3..], &["six", "hundred", "15"]);
        for overflow in [
            "18446744073709551616",
            "18,446,744,073,709,551,616",
            "19,000,000,000,000,000,000",
        ] {
            assert!(quantity(overflow).is_none(), "{overflow}");
        }
    }
}
