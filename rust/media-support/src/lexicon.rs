//! Stable English pronunciations for the speech-engine frontends.
// Sherpa accepts a voice's documented lexicon file. Use these English forms
// consistently with either that frontend or its documented external phonemizer.
pub(crate) fn lexicalize(text: &str) -> String {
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
    const DIGITS: [&str; 10] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    match text.trim().as_bytes() {
        [letter @ b'A'..=b'Z'] => return LETTERS[(letter - b'A') as usize].into(),
        [digit @ b'0'..=b'9'] => return DIGITS[(digit - b'0') as usize].into(),
        _ => {}
    }
    match text.trim() {
        "AM" | "A.M." => return "eigh em".into(),
        "PM" | "P.M." => return "pee em".into(),
        _ => {}
    }
    const LEXICON: &[(&str, &str)] = &[
        ("allstarlink", "All Star Link"),
        ("echolink", "Echo Link"),
        ("phonepatch", "phone patch"),
        ("dtmf", "dee tee em eff"),
        ("webrtc", "web ar tee see"),
        ("ctcss", "see tee see ess ess"),
        ("dcs", "dee see ess"),
        ("ptt", "pee tee tee"),
        ("lufs", "luffs"),
        ("rms", "ar em ess"),
        ("rssi", "ar ess ess eye"),
        ("cos", "see oh ess"),
        ("vad", "vee ay dee"),
    ];
    let mut output = String::new();
    let mut previous = 0;
    for (start, character) in text.char_indices() {
        if !character.is_alphanumeric() {
            append_word(&mut output, &text[previous..start], LEXICON);
            output.push(character);
            previous = start + character.len_utf8();
        }
    }
    append_word(&mut output, &text[previous..], LEXICON);
    output
}

fn append_word(output: &mut String, word: &str, lexicon: &[(&str, &str)]) {
    let pronunciation = lexicon
        .iter()
        .find_map(|(known, pronunciation)| {
            known.eq_ignore_ascii_case(word).then_some(*pronunciation)
        })
        .unwrap_or(word);
    output.push_str(pronunciation);
}

#[cfg(test)]
mod tests {
    use super::lexicalize;

    #[test]
    fn distinguishes_english_letter_names_digits_and_speech_words() {
        for (input, expected) in [
            ("A", "eigh"),
            ("0", "zero"),
            ("oh", "oh"),
            ("AM", "eigh em"),
            ("PM", "pee em"),
            ("open PTT, EchoLink", "open pee tee tee, Echo Link"),
            ("a", "a"),
            ("Echolinks", "Echolinks"),
        ] {
            assert_eq!(lexicalize(input), expected);
        }
    }
}
