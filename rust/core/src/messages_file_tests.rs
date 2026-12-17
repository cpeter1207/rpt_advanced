use super::{InstalledMessageSources, Message, MessageCatalog};
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const ENGLISH: &str = include_str!("../../../messages/en-US.ftl");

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
fn inherited_values_report_unavailable_only_for_the_named_variable() {
    use super::{CandidateText, InheritedArguments, format_candidate_pattern, parse_bundle};

    let layer = parse_bundle(
        "en-US",
        "reference-only = { missing-message }\nwith-sensor = { missing-message } { $sensor }\n",
    )
    .unwrap();
    let inherited = InheritedArguments {
        unavailable: [("sensor".into(), "Temperature".into())].into(),
        ..InheritedArguments::default()
    };
    let args = fluent_bundle::FluentArgs::new();
    let format = |name| {
        let message = layer.bundle.get_message(name).unwrap();
        format_candidate_pattern(
            &layer.bundle,
            message.value().unwrap(),
            &args,
            Some(&inherited),
            |_| true,
        )
    };
    assert!(format("reference-only").is_none());
    assert!(matches!(
        format("with-sensor"),
        Some(CandidateText::Unavailable(label)) if label == "Temperature"
    ));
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
fn composition_catalog_admin_english_is_additive_per_attribute() {
    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.admin().join("en-US.ftl"),
        "no-links =\n    .text = ADMIN\n",
    )
    .unwrap();
    let catalog = MessageCatalog::load_from_catalog_dirs(
        "en-US",
        &[directories.admin()],
        &[directories.package()],
    )
    .unwrap();
    let forms = catalog.format(&Message::NoLinks).unwrap();
    assert_eq!(forms.text, "ADMIN");
    assert_eq!(forms.tts, "No links");
    assert_eq!(
        catalog.format(&Message::LastKeyedNone).unwrap().morse,
        "NO LAST KEYED"
    );
}

#[test]
fn composition_catalog_adds_custom_ids_without_copying_shipped_messages() {
    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.admin().join("en-US.ftl"),
        "site-custom =\n    .text = Battery\n    .tts = Battery voltage\n    .morse = BATTERY\n",
    )
    .unwrap();
    fs::write(
        directories.admin().join("fr.ftl"),
        "site-custom =\n    .tts = Tension\n",
    )
    .unwrap();
    let catalog =
        MessageCatalog::load_from_catalog_dirs("fr", &[directories.admin()], &[]).unwrap();
    let custom = catalog
        .format_named("site-custom", &Default::default())
        .unwrap();
    assert_eq!(custom.tts, "Tension");
    assert_eq!(custom.morse, "BATTERY");
    assert!(catalog.format(&Message::NoLinks).is_ok());
    assert!(catalog.translation_warnings().is_empty());
}

#[test]
fn composition_catalog_admin_translation_keeps_package_attributes() {
    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.admin().join("fr-CA.ftl"),
        "no-links =\n    .text = ADMIN\n    .tts = { $invalid }\n",
    )
    .unwrap();
    fs::write(
        directories.package().join("fr-CA.ftl"),
        "no-links =\n    .tts = PACKAGE\n",
    )
    .unwrap();
    let catalog = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[directories.admin()],
        &[directories.package()],
    )
    .unwrap();
    assert_eq!(catalog.format(&Message::NoLinks).unwrap().tts, "PACKAGE");
    let (projected, _) = catalog
        .project_locales(&"fr-CA".parse().unwrap(), &Default::default())
        .unwrap();
    assert_eq!(projected.format(&Message::NoLinks).unwrap().tts, "PACKAGE");
}

#[test]
fn unavailable_prompt_falls_back_only_for_speech_with_a_nul() {
    use super::PhoneAuthenticationPrompt;

    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.admin().join("fr-CA.ftl"),
        r#"phone-authentication =
    .text = Service indisponible
    .tts = { $state ->
        [unavailable] { "\u0000" }
       *[other] Entrez votre numéro de boîte vocale.
    }
    .morse = SERVICE INDISPONIBLE
"#,
    )
    .unwrap();
    let catalog =
        MessageCatalog::load_from_catalog_dirs("fr-CA", &[directories.admin()], &[]).unwrap();
    let login = catalog
        .format(&Message::PhoneAuthentication {
            prompt: PhoneAuthenticationPrompt::Login,
        })
        .unwrap();
    assert_eq!(login.tts, "Entrez votre numéro de boîte vocale.");
    let unavailable = catalog
        .format(&Message::PhoneAuthentication {
            prompt: PhoneAuthenticationPrompt::Unavailable,
        })
        .unwrap();
    assert_eq!(unavailable.text, "Service indisponible");
    assert_eq!(unavailable.tts, "Requested operation is unavailable");
    assert_eq!(unavailable.morse, "SERVICE INDISPONIBLE");
}

struct TemporaryCatalogs(PathBuf);

impl TemporaryCatalogs {
    fn new() -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("rptadv-messages-{unique}"));
        fs::create_dir_all(path.join("admin")).unwrap();
        fs::create_dir_all(path.join("package")).unwrap();
        fs::create_dir_all(path.join("standalone")).unwrap();
        Self(path)
    }

    fn admin(&self) -> PathBuf {
        self.0.join("admin")
    }

    fn package(&self) -> PathBuf {
        self.0.join("package")
    }

    fn standalone(&self) -> PathBuf {
        self.0.join("standalone")
    }
}

#[test]
fn standalone_catalog_precedes_asterisk_package_catalog_and_falls_back_to_it() {
    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.standalone().join("fr-CA.ftl"),
        "no-links =\n    .text = STANDALONE\n",
    )
    .unwrap();
    fs::write(
        directories.package().join("fr-CA.ftl"),
        "no-links =\n    .text = ASTERISK\n",
    )
    .unwrap();

    let catalog = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[],
        &[directories.standalone(), directories.package()],
    )
    .unwrap();
    assert_eq!(
        catalog.format(&Message::NoLinks).unwrap().text,
        "STANDALONE"
    );

    fs::remove_file(directories.standalone().join("fr-CA.ftl")).unwrap();
    let catalog = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[],
        &[directories.standalone(), directories.package()],
    )
    .unwrap();
    assert_eq!(catalog.format(&Message::NoLinks).unwrap().text, "ASTERISK");
}

impl Drop for TemporaryCatalogs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn catalog_loader_prefers_admin_translation_and_uses_package_fallback() {
    let directories = TemporaryCatalogs::new();
    fs::write(directories.admin().join("en-US.ftl"), ENGLISH).unwrap();
    fs::write(directories.package().join("en-US.ftl"), ENGLISH).unwrap();
    fs::write(
        directories.admin().join("fr-CA.ftl"),
        "no-links =\n    .text = ADMIN\n",
    )
    .unwrap();
    fs::write(
        directories.package().join("fr-CA.ftl"),
        "no-links =\n    .text = PACKAGE\n",
    )
    .unwrap();

    let admin = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[directories.admin()],
        &[directories.package()],
    )
    .unwrap();
    assert_eq!(admin.format(&Message::NoLinks).unwrap().text, "ADMIN");

    fs::remove_file(directories.admin().join("fr-CA.ftl")).unwrap();
    let package = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[directories.admin()],
        &[directories.package()],
    )
    .unwrap();
    assert_eq!(package.format(&Message::NoLinks).unwrap().text, "PACKAGE");
}

#[test]
fn installed_catalog_snapshot_keeps_package_and_admin_layers_after_files_change() {
    let directories = TemporaryCatalogs::new();
    let admin = directories.admin();
    let package = directories.package();
    let admin_locale = admin.join("fr-CA.ftl");
    fs::write(&admin_locale, "no-links =\n    .text = ADMIN\n").unwrap();
    fs::write(
        package.join("fr-CA.ftl"),
        "no-links =\n    .tts = PACKAGE\n",
    )
    .unwrap();
    fs::write(admin.join("fr-CA.txt"), "not a catalog").unwrap();
    fs::write(admin.join("bad locale.ftl"), "not a locale").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let filename = std::ffi::OsStr::from_bytes(b"\xff.ftl");
        fs::write(admin.join(filename), "no-links = IGNORED").unwrap();
    }
    fs::create_dir(admin.join("en-US.ftl")).unwrap();
    let missing = admin.join("absent");
    let captured = InstalledMessageSources::capture_from_catalog_dirs(
        &[admin.as_path(), missing.as_path()],
        &[package.as_path()],
    );
    assert_eq!(
        captured
            .layers
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["fr-CA"]
    );

    fs::remove_file(admin_locale).unwrap();
    let forms = captured
        .catalog("fr-CA")
        .unwrap()
        .format(&Message::NoLinks)
        .unwrap();
    assert_eq!(
        (forms.text.as_str(), forms.tts.as_str()),
        ("ADMIN", "PACKAGE")
    );
}

#[test]
fn catalog_loader_uses_embedded_english_when_no_catalog_files_exist() {
    let directories = TemporaryCatalogs::new();
    let catalog = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[directories.admin()],
        &[directories.package()],
    )
    .unwrap();
    assert_eq!(catalog.format(&Message::NoLinks).unwrap().text, "NO LINKS");
    assert_eq!(catalog.translation_warnings(), &["catalog unavailable"]);
}

#[test]
fn malformed_catalog_overlay_falls_back_with_one_useful_warning() {
    let directories = TemporaryCatalogs::new();
    fs::write(directories.admin().join("fr-CA.ftl"), "no-links = {\n").unwrap();
    let catalog = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[directories.admin()],
        &[directories.package()],
    )
    .unwrap();
    assert_eq!(catalog.format(&Message::NoLinks).unwrap().text, "NO LINKS");
    assert_eq!(catalog.translation_warnings(), &["catalog is malformed"]);
}

#[test]
fn configured_text_uses_installed_term_with_english_fallback() {
    use super::patterns::NativePattern;

    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.admin().join("en-US.ftl"),
        "-relay-band = { $band }\nrelay-label =\n    .text = { -relay-band(band: \"UHF\") }\n",
    )
    .unwrap();
    fs::write(
        directories.admin().join("fr-CA.ftl"),
        "no-links =\n    .text = AUCUN LIEN\n",
    )
    .unwrap();
    let definitions = Default::default();
    let (catalog, _) = MessageCatalog::load_from_catalog_dirs("fr-CA", &[directories.admin()], &[])
        .unwrap()
        .project_locales(&"fr-CA".parse().unwrap(), &definitions)
        .unwrap();
    let fragment = catalog
        .compile_text(
            NativePattern::parse("Relay { relay-label.text }").unwrap(),
            &Default::default(),
            &definitions,
        )
        .unwrap();
    assert!(fragment.bindings.is_empty());
    let forms = catalog.format_text(&fragment, &Default::default()).unwrap();
    assert_eq!(forms.text, "Relay UHF");
    assert_eq!(forms.tts, "Relay UHF");
    assert_eq!(forms.morse, "Relay UHF");
    assert_eq!(
        catalog.format(&Message::NoLinks).unwrap().text,
        "AUCUN LIEN"
    );
}

#[test]
fn projected_empty_translation_can_silence_text_and_speech_while_preserving_morse() {
    use super::{patterns::NativePattern, projection::LocalizedMessage};

    let locale = "fr-CA".parse::<unic_langid::LanguageIdentifier>().unwrap();
    let forms =
        ["text", "tts", "morse"].map(|name| (name.to_owned(), NativePattern::parse("").unwrap()));
    let message = LocalizedMessage {
        locales: [(locale.clone(), forms.into())].into(),
        bindings: Default::default(),
    };
    let (catalog, _) = MessageCatalog::load_from_catalog_dirs("fr-CA", &[], &[])
        .unwrap()
        .project_locales(&locale, &[("no-links".to_owned(), message)].into())
        .unwrap();
    let forms = catalog.format(&Message::NoLinks).unwrap();
    assert_eq!(forms.text, "");
    assert_eq!(forms.tts, "");
    assert_eq!(forms.morse, "NO LINKS");
}

#[test]
fn translated_announcement_renders_both_references_to_a_shared_label() {
    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.admin().join("fr-CA.ftl"),
        "relay = RELAIS\neast = EST { relay }\nwest = OUEST { relay }\nno-links =\n    .text = { east } / { west }\n",
    )
    .unwrap();
    let (catalog, _) = MessageCatalog::load_from_catalog_dirs("fr-CA", &[directories.admin()], &[])
        .unwrap()
        .project_locales(&"fr-CA".parse().unwrap(), &Default::default())
        .unwrap();
    let forms = catalog.format(&Message::NoLinks).unwrap();
    assert_eq!(forms.text, "EST RELAIS / OUEST RELAIS");
    assert_eq!(forms.tts, "No links");
    assert_eq!(forms.morse, "NO LINKS");
}

#[test]
fn unsupported_translation_function_restores_only_the_affected_package_form() {
    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.package().join("fr-CA.ftl"),
        "no-links =\n    .text = AUCUN\n    .tts = Aucun lien\n",
    )
    .unwrap();
    fs::write(
        directories.admin().join("fr-CA.ftl"),
        "no-links =\n    .text = AUCUN LIEN ACTIF\n    .tts = { DATETIME(0) }\n",
    )
    .unwrap();
    let (catalog, _) = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[directories.admin()],
        &[directories.package()],
    )
    .unwrap()
    .project_locales(&"fr-CA".parse().unwrap(), &Default::default())
    .unwrap();
    let forms = catalog.format(&Message::NoLinks).unwrap();
    assert_eq!(forms.text, "AUCUN LIEN ACTIF");
    assert_eq!(forms.tts, "Aucun lien");
    assert_eq!(forms.morse, "NO LINKS");
}

#[test]
fn installed_translation_repairs_an_indirect_helper_cycle_and_keeps_other_overrides() {
    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.package().join("fr-CA.ftl"),
        "label-a = BALISE\nlabel-b = BALISE\nroute-label = ANCIEN\nno-links =\n    .text = { route-label }\n",
    )
    .unwrap();
    fs::write(
        directories.admin().join("fr-CA.ftl"),
        "route-label = ACTIF { label-a }\nlabel-a = { label-b }\nlabel-b = { label-a }\nno-links =\n    .tts = Aucun lien actif\n",
    )
    .unwrap();
    let (catalog, _) = MessageCatalog::load_from_catalog_dirs(
        "fr-CA",
        &[directories.admin()],
        &[directories.package()],
    )
    .unwrap()
    .project_locales(&"fr-CA".parse().unwrap(), &Default::default())
    .unwrap();
    let actual = catalog.format(&Message::NoLinks).unwrap();
    assert_eq!(actual.text, "ACTIF BALISE");
    assert_eq!(actual.tts, "Aucun lien actif");
    assert_eq!(actual.morse, "NO LINKS");
    assert!(!catalog.translation_warnings().is_empty());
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

    let directories = TemporaryCatalogs::new();
    let english: LanguageIdentifier = "en-US".parse().unwrap();
    let prepare = |sensor: &str, fallback: &str| {
        fs::write(
            directories.package().join("en-US.ftl"),
            format!("room-reading =\n    .text = {fallback}\n"),
        )
        .unwrap();
        let forms = ["text", "tts", "morse"]
            .map(|form| (form.into(), NativePattern::parse("{ $reading }").unwrap()));
        let definitions = BTreeMap::from([(
            "room-reading".into(),
            LocalizedMessage {
                locales: [(english.clone(), forms.into())].into(),
                bindings: [("reading".into(), BindingSource::Sensor(sensor.into()))].into(),
            },
        )]);
        let (catalog, _) =
            MessageCatalog::load_from_catalog_dirs("en-US", &[], &[directories.package()])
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
    let directories = TemporaryCatalogs::new();
    fs::write(
        directories.admin().join("fr-CA.ftl"),
        "voice-unread =\n    .text = { $count ->\n        [one] { $callsign } a un message.\n       *[other] { $callsign } a { $count } messages.\n        }\n",
    )
    .unwrap();
    let catalog =
        MessageCatalog::load_from_catalog_dirs("fr-CA", &[directories.admin()], &[]).unwrap();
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
    }
}

#[test]
fn versioned_english_is_validated_before_any_overlay() {
    let directories = TemporaryCatalogs::new();
    let versioned = directories.package().join("v1");
    fs::create_dir(&versioned).unwrap();
    fs::write(versioned.join("en-US.ftl"), "incomplete = English").unwrap();
    let snapshot = InstalledMessageSources::capture_with_versioned(
        &[&directories.admin()],
        &[&directories.package()],
        &versioned,
    );
    assert!(matches!(
        snapshot.catalog("es"),
        Err(super::CatalogError::InvalidEnglish)
    ));
}

#[test]
fn versioned_packs_keep_admin_precedence_and_advertise_only_valid_canonical_tags() {
    let directories = TemporaryCatalogs::new();
    let versioned = directories.package().join("v1");
    fs::create_dir(&versioned).unwrap();
    let english = ENGLISH.replacen(".tts = No links", ".tts = Installed English", 1);
    fs::write(versioned.join("en-US.ftl"), english).unwrap();
    let spanish = ENGLISH.replacen(".tts = No links", ".tts = Sin enlaces", 1);
    fs::write(versioned.join("es.ftl"), &spanish).unwrap();
    fs::write(versioned.join("ES.ftl"), &spanish).unwrap();
    fs::write(versioned.join("fr.ftl"), "incomplete = French").unwrap();
    fs::write(directories.package().join("en-US.ftl"), ENGLISH).unwrap();
    fs::write(
        directories.admin().join("es.ftl"),
        "no-links =\n    .text = ADMIN\n",
    )
    .unwrap();
    let snapshot = InstalledMessageSources::capture_with_versioned(
        &[&directories.admin()],
        &[&directories.package()],
        &versioned,
    );
    assert_eq!(snapshot.locales().unwrap(), ["en-US", "es"]);
    let en = snapshot
        .catalog("en-US")
        .unwrap()
        .format(&Message::NoLinks)
        .unwrap();
    let es = snapshot
        .catalog("es")
        .unwrap()
        .format(&Message::NoLinks)
        .unwrap();
    assert_eq!(en.tts, "Installed English");
    assert_eq!(es.tts, "Sin enlaces");
    assert_eq!(es.text, "ADMIN");

    fs::write(versioned.join("en-US.ftl"), "incomplete = English").unwrap();
    assert_eq!(snapshot.locales().unwrap(), ["en-US", "es"]);
    assert!(
        InstalledMessageSources::capture_with_versioned(&[], &[], &versioned)
            .locales()
            .is_err()
    );
}
