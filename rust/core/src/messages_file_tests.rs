use super::{CatalogError, ENGLISH, InstalledMessageSources, Message, MessageCatalog};

#[test]
fn a_compiled_fragment_is_bound_to_its_original_catalog_generation() {
    use super::patterns::NativePattern;

    let prepare = || {
        MessageCatalog::from_sources("en-US", ENGLISH, None)
            .unwrap()
            .project_locales(&"en-US".parse().unwrap(), &Default::default())
            .unwrap()
            .0
    };
    let first = prepare();
    let second = prepare();
    let compile = |catalog: &MessageCatalog| {
        catalog
            .compile_text(
                NativePattern::parse("Local prompt.").unwrap(),
                &Default::default(),
                &Default::default(),
            )
            .unwrap()
    };
    let text = compile(&first);
    assert_eq!(text, compile(&second));
    assert_eq!(
        first.format_text(&text, &Default::default()).unwrap().tts,
        "Local prompt."
    );
    assert_eq!(first.experimental_static_fragment(&text), ["Local prompt."]);
    drop(first);
    assert_eq!(
        second.format_text(&text, &Default::default()),
        Err(CatalogError::InvalidMessage)
    );
    assert!(second.experimental_static_fragment(&text).is_empty());
}

#[test]
fn echo_identity_changes_only_the_matching_peer_and_spells_only_speech() {
    use crate::config::EchoLinkAnnouncement;
    let catalog = MessageCatalog::from_sources("en-US", ENGLISH, None).unwrap();
    let render = |second| {
        catalog
            .format_echo_peer(
                EchoLinkAnnouncement::Both,
                "2000",
                "K1ABC",
                &Message::PeerConnectedThirdParty {
                    first: "3002000",
                    second,
                },
            )
            .unwrap()
            .unwrap()
    };
    let forms = render("1234");
    assert_eq!(forms.text, "node 2000 K1ABC CONNECTED TO 1234");
    assert_eq!(forms.tts, "node 2,0,0,0 K,1,A,B,C connected to 1234");
    assert_eq!(forms.morse, "NODE 2000 K1ABC CONNECTED TO 1234");
    assert_eq!(
        render("3002001").text,
        "node 2000 K1ABC CONNECTED TO 3002001"
    );
    assert_eq!(
        catalog.format_echo_peer(
            EchoLinkAnnouncement::Callsign,
            "2000",
            &"A".repeat(65),
            &Message::PeerConnectedLocal { peer: "3002000" },
        ),
        Err(CatalogError::OutputTooLong)
    );
}

#[test]
fn captured_builtin_arguments_keep_the_direct_catalog_rendering() {
    let catalog = MessageCatalog::from_sources("en-US", ENGLISH, None).unwrap();
    for message in [
        Message::DtmfSymbol { symbol: '#' },
        Message::VoiceUnread {
            callsign: "K0ABC",
            count: 2,
        },
        Message::VoiceAnnouncementChoice {
            name: "Net reminder",
            terminator: "pound",
            back: "zero",
        },
        Message::PhoneAuthentication {
            prompt: super::PhoneAuthenticationPrompt::Failed,
        },
        Message::ParrotLevels {
            peak_dbfs: -3,
            rms_dbfs: -18,
        },
    ] {
        assert_eq!(
            catalog
                .format_named(message.id(), &message.captured_arguments())
                .unwrap(),
            catalog.format(&message).unwrap()
        );
    }
}

#[test]
fn a_broken_keypad_label_skips_only_the_unrenderable_menu_warmup() {
    // English validation samples the star variant. The pound variant is
    // first needed when the station prepares prompts for the default keypad.
    let english = ENGLISH.replacen("[pound] pound", "[pound] { missing-keypad-label }", 1);
    let catalog = MessageCatalog::from_sources("en-US", &english, None).unwrap();
    assert!(catalog.voice_menu_keys('#').is_err());
    assert!(catalog.voice_menu_warmup('#').is_empty());
    assert!(catalog.voice_menu_keys('A').is_ok());
    assert!(!catalog.voice_menu_warmup('A').is_empty());
}

#[test]
fn installed_snapshot_serves_independent_generations() {
    let sources = InstalledMessageSources::capture();
    let english = sources.catalog("en-US").unwrap();
    let other = sources.catalog("zz").unwrap();
    drop(sources);
    assert!(english.speech_is_english());
    assert!(english.translation_warnings().is_empty());
    assert_eq!(other.translation_warnings(), &["catalog unavailable"]);
    assert_eq!(
        english.format(&Message::NoLinks),
        other.format(&Message::NoLinks)
    );
}

#[test]
fn absent_optional_locale_still_reports_the_english_fallback() {
    let catalog = MessageCatalog::from_sources("fr-CA", ENGLISH, None).unwrap();
    assert_eq!(catalog.format(&Message::NoLinks).unwrap().text, "NO LINKS");
    assert_eq!(catalog.translation_warnings(), &["catalog unavailable"]);
}

#[test]
fn malformed_catalog_overlay_falls_back_with_one_useful_warning() {
    let catalog = MessageCatalog::from_sources("fr-CA", ENGLISH, Some("no-links = {\n")).unwrap();
    assert_eq!(catalog.format(&Message::NoLinks).unwrap().text, "NO LINKS");
    assert_eq!(catalog.translation_warnings(), &["catalog is malformed"]);
}

#[test]
fn localized_notice_cannot_conflate_independently_bound_sensor_readings() {
    use super::{
        CatalogError, MessageArgument, patterns::NativePattern, projection::LocalizedMessage,
    };
    use crate::config::BindingSource;
    use std::collections::BTreeMap;
    use unic_langid::LanguageIdentifier;

    let english: LanguageIdentifier = "en-US".parse().unwrap();
    let french: LanguageIdentifier = "fr-CA".parse().unwrap();
    let patterns = |[text, tts, morse]: [&str; 3]| {
        [("text", text), ("tts", tts), ("morse", morse)]
            .map(|(form, input)| (form.into(), NativePattern::parse(input).unwrap()))
            .into()
    };
    let sensor = |source: &str| LocalizedMessage {
        bindings: [("reading".into(), BindingSource::Sensor(source.into()))].into(),
        locales: [
            (
                english.clone(),
                patterns(["{ $reading }", "{ $reading }", "TEMP"]),
            ),
            (
                french.clone(),
                patterns(["{ $reading }", "{ $reading }", "TEMP"]),
            ),
        ]
        .into(),
    };
    let collision = "{ intake.text } / { exhaust.text }";
    let mut definitions = BTreeMap::from([
        ("intake".into(), sensor("rack-inlet")),
        ("exhaust".into(), sensor("rack-outlet")),
        (
            "rack-notice".into(),
            LocalizedMessage {
                locales: [
                    (
                        english.clone(),
                        patterns(["Rack report", "Rack report", "RACK"]),
                    ),
                    (
                        french.clone(),
                        patterns([collision, "État de la baie", "RACK"]),
                    ),
                ]
                .into(),
                ..Default::default()
            },
        ),
    ]);
    let prior = BTreeMap::from([(
        "rack-notice".into(),
        LocalizedMessage {
            locales: [(
                french.clone(),
                patterns(["Rapport de la baie", "Rapport", "BAIE"]),
            )]
            .into(),
            ..Default::default()
        },
    )]);
    let installed = || MessageCatalog::from_sources("en-US", ENGLISH, None).unwrap();
    let (catalog, bindings, rejected) = installed()
        .project_message_sources(&french, &definitions, &Default::default(), &prior)
        .unwrap();
    let [rejected] = rejected.as_slice() else {
        panic!("only the conflicting translated attribute falls back");
    };
    assert_eq!(
        (
            rejected.name.as_str(),
            &rejected.language,
            rejected.form.as_str(),
            rejected.inherited
        ),
        ("rack-notice", &french, "text", true)
    );
    let notice = catalog
        .format_named("rack-notice", &Default::default())
        .unwrap();
    assert_eq!(notice.text, "Rapport de la baie");
    assert_eq!(notice.tts, "État de la baie");

    for (name, source, value) in [
        ("intake", "rack-inlet", 14.0),
        ("exhaust", "rack-outlet", 31.0),
    ] {
        assert_eq!(
            bindings[name]["reading"],
            BindingSource::Sensor(source.into())
        );
        let args = BTreeMap::from([("reading".into(), MessageArgument::Number(value))]);
        assert!(
            catalog
                .format_named(name, &args)
                .unwrap()
                .text
                .contains(&value.to_string())
        );
    }

    definitions
        .get_mut("rack-notice")
        .unwrap()
        .locales
        .insert(english, patterns([collision, "Rack report", "RACK"]));
    assert!(matches!(
        installed().project_locales(&french, &definitions),
        Err(CatalogError::InvalidEnglish)
    ));
}

#[test]
fn inline_reading_distinguishes_rebound_sensors_and_installed_fallback_arguments() {
    use super::{
        MessageArgument, MessageForms, patterns::NativePattern, projection::LocalizedMessage,
    };
    use crate::config::BindingSource;
    use std::collections::BTreeMap;
    use unic_langid::LanguageIdentifier;

    let english: LanguageIdentifier = "en-US".parse().unwrap();
    let prepare = |sensor: &str, fallback: &str| {
        let source = format!("{ENGLISH}\nroom-reading =\n    .text = {fallback}\n");
        let forms = ["text", "tts", "morse"]
            .map(|form| (form.into(), NativePattern::parse("{ $reading }").unwrap()));
        let definitions = BTreeMap::from([(
            "room-reading".into(),
            LocalizedMessage {
                locales: [(english.clone(), forms.into())].into(),
                bindings: [("reading".into(), BindingSource::Sensor(sensor.into()))].into(),
            },
        )]);
        let (catalog, _) = MessageCatalog::from_sources("en-US", &source, None)
            .unwrap()
            .project_locales(&english, &definitions)
            .unwrap();
        let fragment = catalog
            .compile_text(
                NativePattern::parse("{ room-reading.text }").unwrap(),
                &BTreeMap::new(),
                &definitions,
            )
            .unwrap();
        (catalog, fragment)
    };

    let (original, room) = prepare("room", "UNAVAILABLE");
    let (_, rack) = prepare("rack", "UNAVAILABLE");
    assert_ne!(room, rack);
    assert_eq!(
        rack.bindings["reading"],
        BindingSource::Sensor("rack".into())
    );
    let reading = BTreeMap::from([("reading".into(), MessageArgument::Number(23.0))]);
    assert_eq!(original.format_text(&room, &reading).unwrap().text, "23");

    let (updated, located) = prepare("room", "{ $node-name }");
    assert_ne!(room, located);
    let name = MessageForms {
        text: "North".into(),
        tts: "North repeater".into(),
        morse: "N".into(),
    };
    let station = BTreeMap::from([("node-name".into(), MessageArgument::Forms(name.clone()))]);
    assert_eq!(
        original.format_text(&room, &station).unwrap().text,
        "UNAVAILABLE"
    );
    assert_eq!(updated.format_text(&located, &station).unwrap(), name);
}

#[test]
fn unread_mailbox_announcements_select_plural_forms_in_each_language() {
    let catalog=MessageCatalog::from_sources("fr-CA",ENGLISH,Some(
        "voice-unread =\n    .text = { $count ->\n        [one] { $callsign } a un message.\n       *[other] { $callsign } a { $count } messages.\n        }\n",
    )).unwrap();
    for (count, text, spoken) in [
        (1, "K1ABC a un message.", "K1ABC has one new message."),
        (3, "K1ABC a 3 messages.", "K1ABC has 3 new messages."),
    ] {
        let forms = catalog
            .format(&Message::VoiceUnread {
                callsign: "K1ABC",
                count,
            })
            .unwrap();
        assert_eq!(forms.text, text);
        assert_eq!(forms.tts, spoken);
        assert_eq!(forms.morse, spoken);
        let spelled = catalog
            .format_voice_unread("K1ABC", "K,1,A,B,C", count)
            .unwrap();
        assert_eq!(spelled.text, text);
        assert_eq!(spelled.tts, spoken.replace("K1ABC", "K,1,A,B,C"));
        assert_eq!(spelled.morse, spoken);
    }
}
