//! Sentence boundaries shared by the Sherpa trial and its startup prewarm.

/// Borrow complete sentences from rendered text, with outer whitespace removed.
pub fn split(text: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut start = 0;
    for (index, mark) in text.char_indices() {
        if !end_mark(mark) {
            continue;
        }
        let following = &text[index + mark.len_utf8()..];
        if following.starts_with(end_mark) {
            continue;
        }
        let following = following.trim_start_matches(['"', '\'', '”', '’', ')', ']', '»']);
        let attached = !following.starts_with(char::is_whitespace) && !following.is_empty();
        if attached && !matches!(mark, '。' | '！' | '？') {
            continue;
        }
        if mark == '.' && abbreviation(&text[start..index], following.trim_start()) {
            continue;
        }
        let end = text.len() - following.len();
        let sentence = text[start..end].trim();
        if !sentence.is_empty() {
            sentences.push(sentence);
        }
        start = end;
    }
    let remainder = text[start..].trim();
    if !remainder.is_empty() {
        sentences.push(remainder);
    }
    sentences
}

fn end_mark(mark: char) -> bool {
    matches!(mark, '.' | '!' | '?' | '…' | '。' | '！' | '？')
}

fn abbreviation(before: &str, following: &str) -> bool {
    let word = before
        .split_whitespace()
        .next_back()
        .unwrap_or_default()
        .trim_start_matches(|ch: char| !ch.is_ascii_alphanumeric());
    if word.eq_ignore_ascii_case("No") {
        return following.starts_with(|ch: char| ch.is_ascii_digit());
    }
    if [
        "Mr", "Mrs", "Ms", "Dr", "Prof", "St", "Jr", "Sr", "Rev", "Capt", "Lt", "Col", "Gen",
        "etc", "vs",
    ]
    .iter()
    .any(|title| word.eq_ignore_ascii_case(title))
    {
        return true;
    }
    if word.contains('.') {
        return word
            .split('.')
            .all(|part| part.len() == 1 && part.as_bytes()[0].is_ascii_alphabetic());
    }
    word != "I" && word.len() == 1 && word.as_bytes()[0].is_ascii_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_abbreviations_decimal_points_and_call_signs() {
        assert_eq!(
            split("  Dr. A. Lee checked W1.XYZ at 445.975 MHz.  Node 524951 is ready. "),
            [
                "Dr. A. Lee checked W1.XYZ at 445.975 MHz.",
                "Node 524951 is ready."
            ]
        );
        assert_eq!(
            split(
                "Read the U.S. band plan, e.g. the FM section. Host is 192.168.0.102. Available."
            ),
            [
                "Read the U.S. band plan, e.g. the FM section.",
                "Host is 192.168.0.102.",
                "Available."
            ]
        );
    }

    #[test]
    fn preserves_punctuation_and_avoids_empty_sentences() {
        assert_eq!(
            split("  “Ready?”  Wait!\r\n Continue...\n  No links"),
            ["“Ready?”", "Wait!", "Continue...", "No links"]
        );
        assert!(split(" \t\n  ").is_empty());
        assert_eq!(split("No. Let No. 5 speak."), ["No.", "Let No. 5 speak."]);
        assert_eq!(
            split("准备好了吗？！请发送。"),
            ["准备好了吗？！", "请发送。"]
        );
        assert_eq!(
            split("I did, and so did I. We are finished."),
            ["I did, and so did I.", "We are finished."]
        );
    }
}
