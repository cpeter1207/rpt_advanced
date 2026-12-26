use super::*;

#[test]
fn fragment_plan_restores_contextual_pauses_and_keeps_units_reusable() {
    let parts = fragments(
        "Ready. Node \u{2066}5,0,6,3,1,5\u{2069} at \u{2066}oh one\u{2063}oh five\u{2069}.",
    );
    let heard: Vec<_> = parts
        .iter()
        .map(|part| (part.text.as_str(), part.pause_ms))
        .collect();
    assert_eq!(
        heard,
        [
            ("Ready.", 0),
            ("Node", 200),
            ("5", 50),
            ("0", 100),
            ("6", 100),
            ("3", 100),
            ("1", 100),
            ("5", 100),
            ("at", 50),
            ("oh one", 50),
            ("oh five", 100),
        ]
    );
    assert_eq!(pause_samples(16_000, 200, 100), 3_200);
    assert!(pause_samples(16_000, 200, 75) > 3_200);
    assert!(pause_samples(16_000, 200, 125) < 3_200);
}

#[test]
fn clock_component_pauses_are_independent_of_time_cache_validity() {
    let components = "nine\u{2063}oh\u{2063}seven\u{2063}AM";
    for (text, period) in [
        (components.to_owned(), None),
        (format!("\u{2067}{components}\u{2069}"), Some(60)),
        (format!("\u{2068}{components}\u{2069}"), Some(1)),
    ] {
        let parts = fragments(&text);
        assert_eq!(
            parts
                .iter()
                .map(|p| (p.text.as_str(), p.pause_ms, p.period))
                .collect::<Vec<_>>(),
            [
                ("nine", 0, period),
                ("oh", 100, period),
                ("seven", 100, period),
                ("AM", 100, period)
            ]
        );
    }
    let plain = fragments("nine oh seven AM");
    assert_eq!(plain.len(), 1);
    assert_eq!(
        (plain[0].text.as_str(), plain[0].pause_ms, plain[0].period),
        ("nine oh seven AM", 0, None)
    );
}

#[test]
fn clock_audio_expires_at_the_wall_clock_boundary() {
    let valid_from = 120;
    let valid_until = 180;
    assert!(!valid_at(Some((valid_from, valid_until)), 119));
    assert!(valid_at(Some((valid_from, valid_until)), 120));
    assert!(valid_at(Some((valid_from, valid_until)), 179));
    assert!(!valid_at(Some((valid_from, valid_until)), 180));
    assert!(valid_at(None, i64::MAX));
}

#[test]
fn trims_cached_speech_without_modifying_internal_silence() {
    let trimmed = trim(vec![0.0, 0.001, 0.15, 0.0, -0.18, 0.0]);
    assert_eq!(trimmed, [0.15, 0.0, -0.18]);

    // An all-quiet clip still owns its original timing.
    let quiet = vec![0.0, 0.001, -0.002, 0.0];
    assert_eq!(trim(quiet.clone()), quiet);
}

#[test]
fn numeric_meter_uses_static_cardinals_and_decimal_digits() {
    let parts = fragments("Battery. \u{2062}-123.09\u{2069} volts.");
    let names: Vec<_> = parts.iter().map(|part| part.text.as_str()).collect();
    assert_eq!(
        names,
        [
            "Battery.", "minus", "one", "hundred", "23", "point", "zero", "nine", "volts."
        ]
    );
}

#[test]
fn a_finite_meter_value_outside_the_cardinal_range_remains_one_speech_fragment() {
    // This valid finite reading is exactly representable in f64 but exceeds the u64 cardinal table.
    let reading = format!("{:.0}", 2.0_f64.powi(64));
    let parts = fragments(&format!("Meter \u{2062}{reading}\u{2069} counts."));
    assert_eq!(
        parts
            .iter()
            .map(|p| (p.text.as_str(), p.pause_ms, p.period))
            .collect::<Vec<_>>(),
        [
            ("Meter", 0, None),
            ("18446744073709551616", 50, None),
            ("counts.", 50, None)
        ]
    );
}

#[test]
fn warmed_clock_entry_is_reused_through_validity_then_physically_retired() {
    let cache = SpeechCache::default();
    let model = Path::new("voice.onnx");
    let clip = Clip {
        rate: 16000,
        samples: Arc::from([0.2, 0.3]),
    };
    let voice = DiskCache::voice_key(model);
    let timed = Key::new(voice, 100, "next minute", Some((120, 180)));
    let permanent = Key::new(voice, 100, "one", None);
    cache.insert(timed, clip.clone());
    cache.insert(permanent, clip.clone());
    // Idle warmup can reuse a timed fragment before its presentation window opens.
    assert_eq!(cache.lookup(timed, 119).unwrap().samples, clip.samples);
    assert!(cache.lookup(timed, 120).is_some());
    assert!(cache.lookup(timed, 180).is_none());
    cache.expire(180);
    cache.expire(180); // Repeated control turns can observe the same clock tick.
    assert!(
        cache
            .entries
            .lock()
            .unwrap()
            .pcm
            .keys()
            .all(|key| key.1.is_none())
    );
    assert!(cache.lookup(permanent, i64::MAX).is_some());
}

#[test]
fn speech_cache_rejects_unusable_clips_and_keeps_recent_pcm_within_its_budget() {
    let cache = SpeechCache::default();
    let voice = [3; 32];
    let stable = |text| Key::new(voice, 100, text, None);
    let clip = |samples| Clip {
        rate: 16_000,
        samples: vec![0.25; samples].into(),
    };
    let now = 180;
    cache.expire(now);
    let expired = Key::new(voice, 100, "elapsed clock", Some((120, now)));
    cache.insert(expired, clip(2));
    cache.insert(stable("long announcement"), clip(MAX_SAMPLES + 1));
    assert!(cache.entries.lock().unwrap().pcm.is_empty());

    let first = stable("station name");
    let second = stable("site name");
    let third = stable("announcement");
    let half = clip(MAX_SAMPLES / 2);
    cache.insert(first, half.clone());
    cache.insert(second, half.clone());
    assert!(cache.lookup(first, now).is_some());
    cache.insert(third, half);
    assert!(cache.lookup(second, now).is_none());
    assert!(cache.lookup(first, now).is_some());

    let last = stable("time announcement");
    let short = Clip {
        rate: 16_000,
        samples: Arc::from([-0.25, 0.25]),
    };
    cache.insert(first, short.clone());
    cache.insert(last, clip(MAX_SAMPLES / 2 - short.samples.len()));
    assert_eq!(cache.lookup(first, now).unwrap().samples, short.samples);
    assert!(cache.lookup(third, now).is_some());
    assert!(cache.lookup(last, now).is_some());

    let almost_full = stable("longer recording");
    cache.insert(almost_full, clip(MAX_SAMPLES - 1));
    let entries = cache.entries.lock().unwrap();
    assert_eq!(entries.samples, MAX_SAMPLES - 1);
    assert_eq!(entries.pcm.len(), 1);
    assert!(entries.pcm.contains_key(&almost_full));
}

#[test]
fn configured_station_identifiers_share_the_static_letter_and_digit_clips() {
    let parts = |value: &str| {
        fragments(value)
            .into_iter()
            .map(|part| part.text)
            .collect::<Vec<_>>()
    };
    assert_eq!(parts("K G zero B P"), ["K", "G", "0", "B", "P"]);
    assert_eq!(parts("K G 0 B P"), ["K", "G", "0", "B", "P"]);
    assert_eq!(parts("KG0BP"), ["K", "G", "0", "B", "P"]);
    assert_eq!(
        parts("K,G,0,B,P,/,R"),
        ["K", "G", "0", "B", "P", "slash", "R"]
    );
}

#[test]
fn countdown_uses_the_same_cardinal_clips_as_warm_static_speech() {
    let parts = fragments("Warning in \u{2068}1 minute, and 50 seconds\u{2069}.");
    let heard: Vec<_> = parts
        .iter()
        .map(|part| (part.text.as_str(), part.period))
        .collect();
    assert_eq!(
        heard,
        [
            ("Warning in", None),
            ("1", Some(1)),
            ("minute", Some(1)),
            ("and", Some(1)),
            ("50", Some(1)),
            ("seconds", Some(1))
        ]
    );
}

#[test]
fn speech_fragments_preserve_initial_countdown_and_legacy_node_digits() {
    let timed = fragments("\u{2068}5 seconds; 4 seconds\u{2069}");
    assert_eq!(
        timed
            .iter()
            .map(|part| (part.text.as_str(), part.pause_ms, part.period))
            .collect::<Vec<_>>(),
        [
            ("5", 0, Some(1)),
            ("seconds", 50, Some(1)),
            ("4", 50, Some(1)),
            ("seconds", 50, Some(1)),
        ]
    );

    let node = fragments("Connecting to node,5,0,6,3,1,5.");
    assert_eq!(
        node.iter()
            .map(|part| (part.text.as_str(), part.pause_ms))
            .collect::<Vec<_>>(),
        [
            ("Connecting to", 0),
            ("node", 0),
            ("5", 50),
            ("0", 100),
            ("6", 100),
            ("3", 100),
            ("1", 100),
            ("5", 100),
        ]
    );
}

#[test]
fn restart_reuses_configured_pcm_and_leaves_transient_audio_in_memory() {
    let root = std::env::temp_dir().join(format!("rptadv-layered-speech-{}", std::process::id()));
    let cache = SpeechCache::default();
    cache.use_disk(root.clone());
    let model = Path::new("test-configured-model.onnx");
    let voice = DiskCache::voice_key(model);
    let configured = Key::new(voice, 100, "configured station name", None);
    let clock = Key::new(voice, 100, "this minute only", Some((120, 180)));
    let live = Key::new(voice, 100, "transient operator response", None);
    let clip = Clip {
        rate: 16_000,
        samples: Arc::from([0.25, -0.3]),
    };
    for key in [configured, clock, live] {
        cache.insert(key, clip.clone());
    }
    cache.persist(configured, model, voice, &clip);
    cache.persist(clock, model, voice, &clip);
    assert!(cache.lookup(clock, 120).is_some());
    assert!(cache.lookup(live, 120).is_some());

    let reopened = SpeechCache::default();
    reopened.use_disk(root.clone());
    let retained = reopened.lookup(configured, 121).unwrap();
    let record_key = DiskCache::key(voice, 100, "configured station name");
    let encoded =
        crate::voice_storage::encode_cache(clip.rate, &clip.samples, &record_key).unwrap();
    let expected = crate::voice_storage::decode_cache(&encoded, 960, &record_key).unwrap();
    assert_eq!(retained.rate, expected.rate);
    assert_eq!(&*retained.samples, expected.samples.as_slice());
    assert!(reopened.lookup(clock, 121).is_none());
    assert!(reopened.lookup(live, 121).is_none());

    // A catalog update can change the wording without changing the voice.
    let revised = Key::new(voice, 100, "revised station name", None);
    assert!(cache.lookup(revised, 121).is_none());
    assert!(reopened.lookup(revised, 121).is_none());

    let model = root.join("configured-voice.onnx");
    std::fs::write(&model, b"first voice").unwrap();
    let original = DiskCache::voice_key(&model);
    let interrupted = Key::new(original, 100, "new station ID", None);
    std::fs::write(&model, b"replacement voice").unwrap();
    let replacement = DiskCache::voice_key(&model);
    assert_ne!(original, replacement);
    cache.persist(interrupted, &model, original, &clip);
    assert!(reopened.lookup(interrupted, 121).is_none());
    let current = Key::new(replacement, 100, "new station ID", None);
    cache.persist(current, &model, replacement, &clip);
    assert_eq!(reopened.lookup(current, 121).unwrap().samples.len(), 2);

    std::fs::remove_dir_all(root).unwrap();
}
