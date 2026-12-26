use super::*;
use crate::config::resources::candidate::{ResourceKind, ResourceScope};
use crate::station_fixture::{PORT, configuration, projected_telemetry};
use crate::{
    media::{FileRequest, SpeechRequest},
    schedule::Weekday,
};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

struct StreamReader {
    samples: Vec<f32>,
    offset: usize,
    started: Arc<AtomicBool>,
}
impl crate::audio::PcmStreamReader for StreamReader {
    fn start(&mut self) {
        self.started.store(true, Ordering::Release);
    }
    fn render(&mut self, output: &mut [f32]) -> crate::audio::PcmRead {
        let count = output
            .len()
            .min(self.samples.len().saturating_sub(self.offset));
        if count == 0 {
            return crate::audio::PcmRead::Finished;
        }
        output[..count].copy_from_slice(&self.samples[self.offset..self.offset + count]);
        self.offset += count;
        if self.offset == self.samples.len() {
            crate::audio::PcmRead::FinalSamples(count)
        } else {
            crate::audio::PcmRead::Samples(count)
        }
    }
}

struct Session {
    sources: Arc<Mutex<Vec<MediaSource>>>,
    one_shot: Arc<Mutex<Vec<bool>>>,
    started: Arc<AtomicBool>,
    fail_register: bool,
    fail_start: bool,
}
impl StationMediaSession for Session {
    fn register_program(
        &mut self,
        program: crate::media::MediaProgram,
        one_shot: bool,
    ) -> Result<Box<dyn crate::audio::PcmStreamReader>, MediaError> {
        if self.fail_register {
            return Err(MediaError::Io);
        }
        if !one_shot {
            assert!(!self.started.load(Ordering::Acquire));
        }
        self.one_shot.lock().unwrap().push(one_shot);
        self.sources.lock().unwrap().extend(program.primary);
        Ok(Box::new(StreamReader {
            samples: vec![0.5, 0.25],
            offset: 0,
            started: Arc::clone(&self.started),
        }))
    }
    fn register_prepared(
        &mut self,
        audio: PreparedAudio,
    ) -> Result<Box<dyn crate::audio::PcmStreamReader>, MediaError> {
        Ok(Box::new(StreamReader {
            samples: audio.samples().to_vec(),
            offset: 0,
            started: Arc::clone(&self.started),
        }))
    }
    fn start(&mut self) -> Result<(), MediaError> {
        if self.fail_start {
            return Err(MediaError::Io);
        }
        self.started.store(true, Ordering::Release);
        Ok(())
    }
}

struct Media {
    sources: Arc<Mutex<Vec<MediaSource>>>,
    one_shot: Arc<Mutex<Vec<bool>>>,
    started: Arc<AtomicBool>,
    fail_register: bool,
    fail_start: bool,
}
impl NativeFilePreparer for Media {
    fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}
impl NativeSpeechPreparer for Media {
    fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}
impl NativeMediaPreparer for Media {
    fn station(
        &self,
        node: &str,
        generation: u64,
    ) -> Result<Box<dyn StationMediaSession>, MediaError> {
        assert_eq!(node, PORT);
        assert_eq!(generation, 7);
        Ok(Box::new(Session {
            sources: Arc::clone(&self.sources),
            one_shot: Arc::clone(&self.one_shot),
            started: Arc::clone(&self.started),
            fail_register: self.fail_register,
            fail_start: self.fail_start,
        }))
    }
}
fn media(fail_register: bool, fail_start: bool) -> Media {
    Media {
        sources: Arc::new(Mutex::new(Vec::new())),
        one_shot: Arc::new(Mutex::new(Vec::new())),
        started: Arc::new(AtomicBool::new(false)),
        fail_register,
        fail_start,
    }
}
fn settings() -> ResolvedIdentifierSettings {
    let config = configuration(&[(PORT, "radio")], &[]);
    let id = PORT.parse().unwrap();
    modular_controller(
        &config,
        id,
        &config.station_settings(id).unwrap(),
        &media(false, false),
        7,
        None,
    )
    .unwrap()
    .2
}
#[test]
fn timeout_notices_are_reusable_sources_prepared_before_station_start() {
    let config = configuration(
        &[(PORT, "radio")],
        &[
            (
                PORT,
                ResourceKind::TxSignaling,
                "",
                json!({"ptt":{"timing":{"timeout_ms":180001}}}),
            ),
            (
                PORT,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"timeout.onnx","timing":{"speed_percent":125},"level_db":-9},"morse":{"timing":{"speed_wpm":17},"frequency_hz":725,"level_db":-12}}),
            ),
        ],
    );
    let node = PORT.parse().unwrap();
    let resolved = config.station_settings(node).unwrap();
    let media = media(false, false);
    modular_controller(&config, node, &resolved, &media, 7, None).unwrap();

    assert!(media.started.load(Ordering::Acquire));
    assert_eq!(*media.one_shot.lock().unwrap(), [false, false]);
    let sources = media.sources.lock().unwrap();
    assert_eq!(sources.len(), 2);
    for (source, speech_text, morse_text) in [
        (
            &sources[0],
            "Repeater timed out after 3 minutes, and 1 second.",
            "REPEATER TIMED OUT AFTER 3M 1S",
        ),
        (
            &sources[1],
            "Repeater timeout cleared.",
            "REPEATER TIMEOUT CLEARED",
        ),
    ] {
        let speech = source.speech.as_ref().unwrap();
        assert_eq!(speech.text, speech_text);
        assert_eq!(speech.model, std::path::Path::new("timeout.onnx"));
        assert_eq!(speech.speed_percent, 125);
        assert_eq!(speech.level_db, -9);
        let morse = source.morse.as_ref().unwrap();
        assert_eq!(morse.text, morse_text);
        assert_eq!(morse.speed_wpm, 17);
        assert_eq!(morse.frequency_hz, 725.0);
        assert_eq!(morse.level_db, -12);
        assert!(source.file.is_none());
        assert!(source.tone.is_none());
        assert_eq!(source.provider_gain_db, 0);
    }
}

#[test]
fn disabled_timeout_registers_no_protection_sources() {
    let config = configuration(
        &[(PORT, "radio")],
        &[(
            PORT,
            ResourceKind::TxSignaling,
            "",
            json!({"ptt":{"timing":{"timeout_ms":0}}}),
        )],
    );
    let node = PORT.parse().unwrap();
    let resolved = config.station_settings(node).unwrap();
    let media = media(false, false);
    modular_controller(&config, node, &resolved, &media, 7, None).unwrap();
    assert!(media.started.load(Ordering::Acquire));
    assert!(media.sources.lock().unwrap().is_empty());
    assert!(media.one_shot.lock().unwrap().is_empty());
}

#[test]
fn prepared_timeout_sources_reach_the_controller_priority_playback() {
    let config = configuration(
        &[(PORT, "radio")],
        &[
            (
                PORT,
                ResourceKind::TxSignaling,
                "",
                json!({"ptt":{"timing":{"timeout_ms":1}}}),
            ),
            (PORT, ResourceKind::Radio, "", json!({"duplex_mode":"full"})),
        ],
    );
    let node = PORT.parse().unwrap();
    let resolved = config.station_settings(node).unwrap();
    let media = media(false, false);
    let (mut controller, _, _, _station, _, _) =
        modular_controller(&config, node, &resolved, &media, 7, None).unwrap();
    controller.process_audio(true, false, &[], &mut [0.8; 48]);
    let mut notice = [0.8; 2];
    controller.process_audio(true, false, &[], &mut notice);
    assert_eq!(notice, [0.5, 0.25]);
    let mut cleared = [0.8; 2];
    controller.process_audio(false, false, &[], &mut cleared);
    assert_eq!(cleared, [0.5, 0.25]);
}

#[test]
fn timeout_media_registration_and_start_failure_reject_preparation() {
    let config = configuration(
        &[(PORT, "radio")],
        &[(
            PORT,
            ResourceKind::TxSignaling,
            "",
            json!({"ptt":{"timing":{"timeout_ms":60000}}}),
        )],
    );
    let node = PORT.parse().unwrap();
    let resolved = config.station_settings(node).unwrap();
    for (fail_register, fail_start) in [(true, false), (false, true)] {
        let media = media(fail_register, fail_start);
        assert!(matches!(
            modular_controller(&config, node, &resolved, &media, 7, None,),
            Err(RuntimeError::Preparation)
        ));
        assert!(!media.started.load(Ordering::Acquire));
    }
}

#[test]
fn timeout_milliseconds_round_up_to_the_reported_second() {
    for (milliseconds, speech, morse) in [
        (1, "1 second", "1S"),
        (1000, "1 second", "1S"),
        (1001, "2 seconds", "2S"),
        (60_000, "1 minute", "1M"),
        (60_001, "1 minute, and 1 second", "1M 1S"),
    ] {
        let config = configuration(
            &[(PORT, "radio")],
            &[(
                PORT,
                ResourceKind::TxSignaling,
                "",
                json!({"ptt":{"timing":{"timeout_ms":milliseconds}}}),
            )],
        );
        let node = PORT.parse().unwrap();
        let resolved = config.station_settings(node).unwrap();
        let media = media(false, false);
        modular_controller(&config, node, &resolved, &media, 7, None).unwrap();
        let sources = media.sources.lock().unwrap();
        assert_eq!(
            sources[0].speech.as_ref().unwrap().text,
            format!("Repeater timed out after {speech}.")
        );
        assert_eq!(
            sources[0].morse.as_ref().unwrap().text,
            format!("REPEATER TIMED OUT AFTER {morse}")
        );
    }
}

#[test]
fn timeout_duration_uses_the_captured_calendar_with_a_no_clock_fallback() {
    let config = configuration(
        &[(PORT, "radio")],
        &[(
            PORT,
            ResourceKind::TxSignaling,
            "",
            json!({"ptt":{"timing":{"timeout_ms":2419200000u32}}}),
        )],
    );
    let node = PORT.parse().unwrap();
    let resolved = config.station_settings(node).unwrap();
    for (civil, speech, morse) in [
        (None, "4 weeks", "4W"),
        (
            Some(CivilTime::new(2026, 2, 1, Weekday::Sunday, 0, 0).unwrap()),
            "1 month",
            "1M",
        ),
    ] {
        let media = media(false, false);
        modular_controller(&config, node, &resolved, &media, 7, civil).unwrap();
        let sources = media.sources.lock().unwrap();
        assert_eq!(
            sources[0].speech.as_ref().unwrap().text,
            format!("Repeater timed out after {speech}.")
        );
        assert_eq!(
            sources[0].morse.as_ref().unwrap().text,
            format!("REPEATER TIMED OUT AFTER {morse}")
        );
    }
}

#[test]
fn static_telemetry_is_registered_and_identifiers_request_fresh_attempts() {
    let config = configuration(
        &[(PORT, "radio")],
        &[
            (
                PORT,
                ResourceKind::TxSignaling,
                "",
                json!({"ptt":{"timing":{"timeout_ms":0}}}),
            ),
            (
                PORT,
                ResourceKind::Identifier,
                "id",
                json!({"timing":{"interval_ms":1},"regardless_of_activity":true,"file":"id.wav","speech":{"text":"ID"},"morse":{"text":"ID"}}),
            ),
            (
                PORT,
                ResourceKind::Announcement,
                "news",
                json!({"morse":{"text":"NEWS"}}),
            ),
            (
                PORT,
                ResourceKind::Courtesy,
                "link",
                json!({"input":"link","tone":{"sequence":"500/10"},"morse":{"text":"L"}}),
            ),
        ],
    );
    let id = PORT.parse().unwrap();
    let media = media(false, false);
    let (mut controller, mut control, _, _station, recipes, _) = modular_controller(
        &config,
        id,
        &config.station_settings(id).unwrap(),
        &media,
        7,
        None,
    )
    .unwrap();
    assert!(media.started.load(Ordering::Acquire));
    controller.process_audio(false, false, &[], &mut [0.0; 960]);
    let request = control.take_message_request().unwrap();
    let super::super::composition::MessageRecipe::Composition(recipe) =
        &recipes.items[request.content_index.unwrap()]
    else {
        panic!("identifier composition");
    };
    let source = &recipe.settings_for(None).media;
    assert_eq!(source.file.as_deref(), Some(std::path::Path::new("id.wav")));
    assert_eq!(source.speech.as_ref().unwrap().text, "ID");
    assert_eq!(source.morse.as_ref().unwrap().text, "ID");
    let prepared =
        &config.scopes[&crate::config::resources::candidate::ResourceScope::Port(id)].media;
    let news = &prepared.recipes[&("announcements", "news".into())]
        .settings_for(None)
        .media;
    assert_eq!(news.morse.as_ref().unwrap().text, "NEWS");
    let link = &prepared.recipes[&("courtesies", "link".into())]
        .settings_for(None)
        .media;
    assert_eq!(link.tone.as_ref().unwrap().sequence, "500/10");
    assert_eq!(link.morse.as_ref().unwrap().text, "L");
}

#[test]
fn empty_sources_are_skipped_and_receiver_and_peer_courtesy_are_owned() {
    let (_, _, p) = projected_telemetry(&[
        (ResourceKind::Identifier, "empty", json!({})),
        (ResourceKind::Announcement, "empty", json!({})),
        (
            ResourceKind::Announcement,
            "recorded",
            json!({"file":"news.wav"}),
        ),
        (ResourceKind::Courtesy, "empty", json!({"input":"link"})),
        (
            ResourceKind::Courtesy,
            "receiver",
            json!({"input":"receiver","morse":{"text":"R"}}),
        ),
        (
            ResourceKind::Courtesy,
            "peer",
            json!({"input":"link","remote_node":"2000","morse":{"text":"P"}}),
        ),
    ])
    .unwrap();
    assert_eq!(p.recipes.len(), 3);
    assert_eq!(p.announcements["recorded"].sound_file, "news.wav");
    assert_eq!(p.courtesies["receiver"].morse_text, "R");
    assert_eq!(p.courtesies["peer"].remote_node, "2000");
    assert_eq!(p.courtesies["peer"].morse_text, "P");
}

#[test]
fn empty_telemetry_keeps_the_playable_recurring_member_scheduled() {
    for (kind, on_release, playable) in [
        (
            ResourceKind::Identifier,
            false,
            json!({"timing":{"interval_ms":1},"regardless_of_activity":true,"morse":{"text":"ID"}}),
        ),
        (
            ResourceKind::Announcement,
            false,
            json!({"timing":{"interval_ms":1},"morse":{"text":"NET"}}),
        ),
        (ResourceKind::Tail, true, json!({"morse":{"text":"TAIL"}})),
    ] {
        let config = configuration(
            &[(PORT, "radio")],
            &[
                (PORT, ResourceKind::Radio, "", json!({"duplex_mode":"full"})),
                (
                    PORT,
                    ResourceKind::TxSignaling,
                    "",
                    json!({"ptt":{"timing":{"hang_ms":0}}}),
                ),
                (
                    PORT,
                    ResourceKind::RxSignaling,
                    "",
                    json!({"timing":{"kerchunk_max_ms":0}}),
                ),
                (
                    PORT,
                    ResourceKind::TelemetrySettings,
                    "",
                    json!({"courtesy_tone":{"sequence":""}}),
                ),
                (PORT, kind, "empty", json!({})),
                (PORT, kind, "ready", playable),
            ],
        );
        assert!(matches!(
            config.prepare_station_controller(PORT.parse().unwrap(), 0, |_, _, _| panic!(
                "a zero generation cannot register playback"
            )),
            Err(RuntimeError::Preparation)
        ));
        let mut registered = Vec::new();
        let (mut station, mut control) = config
            .prepare_station_controller(PORT.parse().unwrap(), 7, |_, name, _| {
                registered.push(name.to_owned());
                Ok(registered.len() - 1)
            })
            .unwrap();
        assert_eq!(registered, ["ready"], "{kind:?}");

        if on_release {
            station.process_audio(true, false, &[], &mut [0.25; 960]);
            assert!(control.take_message_request().is_none());
        }
        station.process_audio(false, false, &[], &mut [0.0; 960]);
        let request = control.take_message_request().expect("playable member");
        assert_eq!(request.content_index, Some(0), "{kind:?}");
        assert_eq!(request.attempt.generation, 7);
        assert!(control.take_message_request().is_none());
    }
}

#[test]
fn prepared_station_requests_the_courtesy_for_the_released_source() {
    let courtesy = |key, body| (PORT, ResourceKind::Courtesy, key, body);
    let config = configuration(
        &[(PORT, "radio")],
        &[
            (
                PORT,
                ResourceKind::RxSignaling,
                "",
                json!({"timing":{"kerchunk_max_ms":0}}),
            ),
            (
                PORT,
                ResourceKind::TelemetrySettings,
                "",
                json!({"timing":{"courtesy_delay_ms":1}}),
            ),
            courtesy("local", json!({"input":"receiver","morse":{"text":"R"}})),
            courtesy("browser", json!({"input":"webrtc","morse":{"text":"W"}})),
            courtesy("telephone", json!({"input":"phone","morse":{"text":"T"}})),
            courtesy("generic", json!({"input":"link","morse":{"text":"L"}})),
            courtesy(
                "named",
                json!({"input":"link","remote_node":"2000","morse":{"text":"P"}}),
            ),
            courtesy("empty", json!({"input":"link","remote_node":"3000"})),
        ],
    );
    for (source, expected) in [
        ("receiver", Some("local")),
        ("webrtc", Some("browser")),
        ("phone", Some("telephone")),
        ("2000", Some("named")),
        ("3000", None),
        ("4000", Some("generic")),
    ] {
        let mut recipes = Vec::new();
        let (mut station, mut control) = config
            .prepare_station_controller(PORT.parse().unwrap(), 1, |_, key, _| {
                recipes.push(key.to_owned());
                Ok(recipes.len() - 1)
            })
            .unwrap();
        match source {
            "receiver" => {
                station.process_audio(true, false, &[], &mut [0.25; 48]);
            }
            "webrtc" => {
                let session = uuid::Uuid::from_u128(1);
                station.update_webrtc_courtesy(session, false);
                station.update_webrtc_courtesy(session, true);
            }
            "phone" => {
                station.phone_voice_edge(7, true);
                station.phone_voice_edge(7, false);
            }
            peer => {
                station.link_keyed(peer);
                station.link_unkeyed(peer, "", false);
            }
        }
        station.process_audio(false, false, &[], &mut [0.0; 96]);
        let actual = control
            .take_message_request()
            .map(|request| recipes[request.content_index.unwrap()].as_str());
        assert_eq!(actual, expected, "{source}");
    }
}

#[test]
fn prepared_station_uses_general_courtesy_only_for_unassigned_sources() {
    let factory = Some(("330/50, 500/50, 660/50", -24));
    let cases = [
        (json!({}), factory, &[][..]),
        (
            json!({"courtesy_tone":{"sequence":"770/40"},"courtesy_level_db":-27}),
            Some(("770/40", -27)),
            &[][..],
        ),
        (
            json!({"courtesy_tone":{"sequence":"unsupported"},"courtesy_level_db":-27}),
            Some(("330/50, 500/50, 660/50", -27)),
            &[][..],
        ),
        (json!({"courtesy_tone":{"sequence":""}}), None, &[][..]),
        (json!({}), factory, &["phone"][..]),
        (json!({}), factory, &["receiver"][..]),
        (json!({}), factory, &["receiver", "link"][..]),
        (json!({}), factory, &["receiver", "link", "phone"][..]),
    ];
    for (mut settings, expected, assigned) in cases {
        settings["timing"] = json!({"courtesy_delay_ms":1});
        let mut members = vec![
            (
                PORT,
                ResourceKind::RxSignaling,
                "",
                json!({"timing":{"kerchunk_max_ms":0}}),
            ),
            (PORT, ResourceKind::TelemetrySettings, "", settings),
            (
                PORT,
                ResourceKind::Courtesy,
                "silent-peer",
                json!({"input":"link","remote_node":"2000"}),
            ),
        ];
        members.extend(assigned.iter().map(|input| {
            (
                PORT,
                ResourceKind::Courtesy,
                *input,
                json!({"input":input,"tone":{"sequence":"550/30"}}),
            )
        }));
        let config = configuration(&[(PORT, "radio")], &members);
        for (source, input) in [
            ("receiver", Some("receiver")),
            ("1000", Some("link")),
            ("phone", Some("phone")),
            ("2000", None),
            ("webrtc", None),
        ] {
            let mut registered = Vec::new();
            let (mut station, mut control) = config
                .prepare_station_controller(PORT.parse().unwrap(), 1, |_, name, recipe| {
                    let tone = recipe.settings_for(None).media.tone.as_ref().unwrap();
                    registered.push((name.to_owned(), tone.sequence.clone(), tone.level_db));
                    Ok(registered.len() - 1)
                })
                .unwrap();
            assert_eq!(
                registered
                    .iter()
                    .any(|(name, _, _)| name == "default-courtesy"),
                expected.is_some() && assigned.len() < 3,
                "registered recipes with {assigned:?} assigned"
            );
            match source {
                "receiver" => {
                    station.process_audio(true, false, &[], &mut [0.25; 48]);
                }
                "phone" => {
                    station.phone_voice_edge(7, true);
                    station.phone_voice_edge(7, false);
                }
                "webrtc" => {
                    let session = uuid::Uuid::from_u128(1);
                    station.update_webrtc_courtesy(session, false);
                    station.update_webrtc_courtesy(session, true);
                }
                peer => {
                    station.link_keyed(peer);
                    station.link_unkeyed(peer, "", false);
                }
            }
            station.process_audio(false, false, &[], &mut [0.0; 96]);
            let recipe = control.take_message_request().map(|request| {
                let (_, sequence, level) = &registered[request.content_index.unwrap()];
                (sequence.as_str(), *level)
            });
            let expected = input.and_then(|input| {
                if assigned.contains(&input) {
                    Some(("550/30", -24))
                } else {
                    expected
                }
            });
            assert_eq!(recipe, expected, "{source} with {assigned:?} assigned");
        }
    }
}

#[test]
fn unresolved_recurring_content_cannot_publish_and_a_valid_tail_prepares() {
    let good = (
        ResourceKind::Tail,
        "recorded",
        json!({"file":"tail.wav","morse":{"text":"TAIL"}}),
    );
    assert!(
        projected_telemetry(&[
            good.clone(),
            (
                ResourceKind::Identifier,
                "broken",
                json!({"content":"{ missing }"})
            )
        ])
        .is_err()
    );
    let (_, _, prepared) = projected_telemetry(&[good]).unwrap();
    assert_eq!(
        prepared.tails["recorded"].message.media.file.as_deref(),
        Some(std::path::Path::new("tail.wav"))
    );
}

#[test]
fn tails_allow_file_or_speech_without_relaxing_identifier_morse_requirements() {
    for body in [
        json!({"file":"tail.wav"}),
        json!({"speech":{"text":"Tail message"}}),
    ] {
        assert!(
            projected_telemetry(&[(ResourceKind::Identifier, "recorded", body.clone())]).is_err()
        );
        let (_, _, p) = projected_telemetry(&[(ResourceKind::Tail, "recorded", body)]).unwrap();
        assert!(p.recipes.contains_key(&("tails", "recorded".into())));
    }
}

#[test]
fn manual_message_selectors_share_the_identifier_and_tail_namespace() {
    for (id, tail, valid) in [
        ("2", "3", true),
        ("1", "3", false),
        ("2", "1", false),
        ("2", "2", false),
    ] {
        let result = projected_telemetry(&[
            (
                ResourceKind::Message,
                "report",
                json!({"content":"Ready","dtmf_id":"1"}),
            ),
            (
                ResourceKind::Identifier,
                "id",
                json!({"morse":{"text":"ID"},"dtmf_id":id}),
            ),
            (
                ResourceKind::Tail,
                "tail",
                json!({"morse":{"text":"TAIL"},"dtmf_id":tail}),
            ),
        ]);
        assert_eq!(result.is_ok(), valid, "ID={id}, tail={tail}");
        if let Ok((_, messages, prepared)) = result {
            assert_eq!(
                messages.recipes["report"]
                    .settings_for(None)
                    .dtmf_id
                    .as_deref(),
                Some("1")
            );
            assert_eq!(prepared.identifiers["id"].dtmf_id.as_deref(), Some("2"));
            assert_eq!(prepared.tails["tail"].message.dtmf_id.as_deref(), Some("3"));
        }
    }
}

#[test]
fn status_speech_and_morse_are_registered_as_one_producer_owned_chain() {
    let media = media(false, false);
    streamed_status(
        &mut *media.station(PORT, 7).unwrap(),
        &settings(),
        "L",
        "Connected",
    )
    .unwrap();
    let source = media.sources.lock().unwrap().pop().unwrap();
    assert_eq!(source.speech.unwrap().text, "Connected");
    assert_eq!(source.morse.unwrap().text, "L");
}

#[test]
fn parrot_recording_is_prepared_without_a_spoken_report() {
    let media = media(false, false);
    let mut station = media.station(PORT, 7).unwrap();
    let playback = streamed_parrot(
        &mut *station,
        &settings(),
        "",
        PreparedAudio::new(48_000, vec![0.5, 0.25]).unwrap(),
    );
    assert!(playback.is_ok());
    assert!(media.sources.lock().unwrap().is_empty());
}

#[test]
fn parrot_report_is_omitted_when_no_speech_model_is_configured() {
    let mut settings = settings();
    settings.speech_model.clear();
    let media = media(false, false);
    let mut station = media.station(PORT, 7).unwrap();

    let playback = streamed_parrot(
        &mut *station,
        &settings,
        "Peak level -3 dBFS",
        PreparedAudio::new(48_000, vec![0.5, 0.25]).unwrap(),
    );

    assert!(playback.is_ok());
    assert!(media.sources.lock().unwrap().is_empty());
}

#[test]
fn config_failures_convert_to_the_runtime_error_boundary() {
    use crate::config::NodeId;

    let maximum = "a".repeat(63);
    for value in ["radio-a", maximum.as_str()] {
        assert_eq!(NodeId::new(value).unwrap().as_str(), value);
    }
    let overlong = "a".repeat(64);
    for value in ["", "radio a", "[radio]", overlong.as_str()] {
        let error = NodeId::new(value).unwrap_err();
        assert!(error.to_string().contains("invalid node identity"));
        assert_eq!(
            RuntimeError::from(error.clone()),
            RuntimeError::Config(error)
        );
    }
}

#[test]
fn station_registration_and_start_fail_before_publishing_controller_state() {
    let config = configuration(
        &[(PORT, "radio")],
        &[(
            PORT,
            ResourceKind::TxSignaling,
            "",
            json!({"ptt":{"timing":{"timeout_ms":1000}}}),
        )],
    );
    let node = PORT.parse().unwrap();
    let resolved = config.station_settings(node).unwrap();
    assert!(matches!(
        modular_controller(&config, node, &resolved, &media(true, false), 7, None,),
        Err(RuntimeError::Preparation)
    ));
    assert!(matches!(
        modular_controller(&config, node, &resolved, &media(false, true), 7, None,),
        Err(RuntimeError::Preparation)
    ));
}

#[test]
fn status_clock_conversion_is_still_sample_rate_independent() {
    let civil = crate::schedule::CivilTime::new(2026, 9, 15, Weekday::Tuesday, 9, 7).unwrap();
    assert_eq!(civil.components().4, 9);
}

#[test]
fn speech_prewarm_keeps_only_resolved_speech_for_enabled_ports() {
    use crate::station_fixture::{SECOND, SITE, THIRD};

    let config = configuration(
        &[(PORT, "radio"), (SECOND, "dormant"), (THIRD, "other")],
        &[
            (
                SITE,
                ResourceKind::TelemetrySettings,
                "",
                json!({
                    "speech":{"voice":"site.onnx","timing":{"speed_percent":90},"level_db":-5}
                }),
            ),
            (SECOND, ResourceKind::Metadata, "", json!({"enabled":false})),
            (
                SECOND,
                ResourceKind::Message,
                "dormant",
                json!({"content":"Dormant only."}),
            ),
            (
                PORT,
                ResourceKind::Identifier,
                "id",
                json!({
                    "speech":{"text":"Station identification ready.","model":"id.onnx",
                              "timing":{"speed_percent":75},"level_db":-9},
                    "morse":{"text":"ID"}
                }),
            ),
            (
                SITE,
                ResourceKind::Message,
                "shared",
                json!({"content":"Saved message."}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "dynamic",
                json!({"content":"Current time { $time }."}),
            ),
            (
                PORT,
                ResourceKind::Tail,
                "tail",
                json!({"content":"{ shared } Tail notice."}),
            ),
            (
                PORT,
                ResourceKind::Announcement,
                "news",
                json!({
                    "speech":{"text":"Local announcement."}
                }),
            ),
            (
                PORT,
                ResourceKind::Macro,
                "speak-inline",
                json!({"actions":[{"action":"message","destination":"local","message":"Macro notice. At { $time }."}]}),
            ),
            (
                PORT,
                ResourceKind::Courtesy,
                "link",
                json!({
                    "input":"link", "speech":{"text":"Courtesy only."}
                }),
            ),
        ],
    );
    let selected =
        |id: &str| config.scopes[&ResourceScope::Port(id.parse().unwrap())].speech_selectors();
    let site = std::ffi::OsStr::new("site.onnx");
    let id = std::ffi::OsStr::new("id.onnx");
    assert!(selected(PORT).into_iter().eq([id, site]));
    assert!(selected(THIRD).into_iter().eq([site]));
    assert!(selected(SECOND).is_empty());
    assert!(
        config.scopes[&ResourceScope::Site(SITE.parse().unwrap())]
            .speech_selectors()
            .is_empty()
    );
    let requests = config.speech_prewarm();
    let scoped = config.scoped_speech_prewarm();
    assert!(scoped.iter().map(|item| &item.source).eq(requests.iter()));
    assert_eq!(scoped[0].origins, vec![(PORT.parse().unwrap(), -9)]);
    let shared = scoped
        .iter()
        .find(|item| item.source.text == "Saved message.")
        .unwrap();
    assert_eq!(shared.origins.len(), 2);
    assert!(shared.origins.contains(&(PORT.parse().unwrap(), -5)));
    assert!(shared.origins.contains(&(THIRD.parse().unwrap(), -5)));
    assert!(scoped.iter().all(|item| {
        !item
            .origins
            .iter()
            .any(|(port, _)| *port == SECOND.parse().unwrap())
    }));
    let texts: Vec<_> = requests
        .iter()
        .map(|request| request.text.as_str())
        .collect();
    assert_eq!(
        texts.first().copied(),
        Some("Station identification ready.")
    );
    assert_eq!(requests[0].model, std::path::Path::new("id.onnx"));
    assert_eq!((requests[0].speed_percent, requests[0].level_db), (75, -9));
    for expected in [
        "Saved message.",
        "Tail notice.",
        "Local announcement.",
        "Courtesy only.",
        "Macro notice.",
        "No links",
        "Good Morning.",
        "Good Afternoon.",
        "Good Evening.",
        "The time is",
        "0",
        "59",
        "90",
        "thousand",
        "point",
        "AM",
    ] {
        assert_eq!(
            requests
                .iter()
                .filter(|request| {
                    request.model == std::path::Path::new("site.onnx") && request.text == expected
                })
                .count(),
            1,
            "{expected}"
        );
    }
    let fluent = texts.iter().position(|text| *text == "No links").unwrap();
    for model in ["id.onnx", "site.onnx"] {
        for atom in ["0", "5", "A", "slash", "node"] {
            let queued = requests.iter().position(|request| {
                request.text == atom && request.model == std::path::Path::new(model)
            });
            assert!(
                queued.is_some_and(|index| (1..fluent).contains(&index)),
                "{model}: {atom} should follow station IDs and precede the Fluent catalog"
            );
        }
    }
    assert_eq!(requests[1].model, std::path::Path::new("site.onnx"));
    assert_eq!((requests[1].speed_percent, requests[1].level_db), (100, -5));
    assert!(
        !texts.iter().any(|text| matches!(*text, "Dormant only."))
            && texts.contains(&"Current time")
    );
}

#[test]
fn speech_selectors_follow_effective_segments_even_without_static_text() {
    use crate::station_fixture::SITE;
    use std::{collections::BTreeSet, ffi::OsStr};

    let config = configuration(
        &[(PORT, "ridge")],
        &[
            (
                SITE,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"site.onnx"}}),
            ),
            (
                SITE,
                ResourceKind::Message,
                "clock",
                json!({"content":"{ $time }","speech":{"model":"replaced.onnx"}}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "clock",
                json!({"speech":{"model":"voices/./clock.onnx"}}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "bulletin",
                json!({
                    "locales":{"en-US":{"text":"Stand by","tts":"Stand by","morse":"WAIT"}},
                    "speech":{"model":"voices/clock.onnx"}
                }),
            ),
            (
                PORT,
                ResourceKind::Tail,
                "summary",
                json!({"content":"{ clock }","speech":{"model":"unused-wrapper.onnx"}}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "beep",
                json!({"tone":{"sequence":"500/10"},"speech":{"model":"unused-tone.onnx"}}),
            ),
            (
                PORT,
                ResourceKind::Announcement,
                "news",
                json!({
                    "file":"clip.wav",
                    "speech":{"text":"Backup.","model":"voice.part.onnx"}
                }),
            ),
        ],
    );
    let scope = &config.scopes[&ResourceScope::Port(PORT.parse().unwrap())];
    assert_eq!(
        scope.speech_selectors(),
        BTreeSet::from([
            OsStr::new("site.onnx"),
            OsStr::new("voices/./clock.onnx"),
            OsStr::new("voices/clock.onnx"),
            OsStr::new("voice.part.onnx"),
        ])
    );
}

#[test]
fn speech_prewarm_skips_a_station_with_only_morse_telemetry() {
    let config = configuration(
        &[(PORT, "morse")],
        &[
            (
                PORT,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":""}}),
            ),
            (
                PORT,
                ResourceKind::Identifier,
                "id",
                json!({"morse":{"text":"N0CALL"}}),
            ),
        ],
    );
    assert!(config.speech_prewarm().is_empty());
    assert!(
        config.scopes[&ResourceScope::Port(PORT.parse().unwrap())]
            .speech_selectors()
            .is_empty()
    );
}

#[test]
fn speech_prewarm_uses_resolved_identities_and_remote_catalog() {
    use crate::station_fixture::SECOND;

    let long_name = "é".repeat(63);

    let config = configuration(
        &[(PORT, "radio"), (SECOND, "dormant")],
        &[
            (
                PORT,
                ResourceKind::Metadata,
                "",
                json!({"name":"Hilltop","callsign":"KG0BP"}),
            ),
            (
                PORT,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"site.onnx","timing":{"speed":"slow"}}}),
            ),
            (
                PORT,
                ResourceKind::Allstarlink,
                "",
                json!({"node_number":524950,"callsign":"K0TEST"}),
            ),
            (
                PORT,
                ResourceKind::PermanentGroup,
                "Coffee",
                json!({"remote_node":["51018"],"group_name":"Coffee Break"}),
            ),
            (
                PORT,
                ResourceKind::PermanentGroup,
                long_name.as_str(),
                json!({"remote_node":["51019"]}),
            ),
            (
                PORT,
                ResourceKind::Identifier,
                "id",
                json!({"speech":{"text":"Station { $node-callsign }.","model":"id.onnx","timing":{"speed":"fast"}},"morse":{"text":"ID"}}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "name",
                json!({"content":"From { $node-name }."}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "time-and-node",
                json!({"content":"Node { $allstarlink-node-number }. Time { $time }."}),
            ),
            (
                PORT,
                ResourceKind::Memories,
                "",
                json!({"entries":[{
                    "frequency":445.975, "mode":"FM",
                    "offset":{"enabled":false,"direction":"plus","frequency":0},
                    "rx_ctcss":{"enabled":false,"frequency":100},
                    "tx_ctcss":{"enabled":false,"frequency":100}
                }]}),
            ),
            (
                PORT,
                ResourceKind::ScanLists,
                "",
                json!({"RidgeScan":{"selector":21,"members":[1]}, (long_name.as_str()):{"selector":22,"members":[1]}}),
            ),
            (
                SECOND,
                ResourceKind::Metadata,
                "",
                json!({"name":"Dormant Summit","enabled":false}),
            ),
            (
                SECOND,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"dormant.onnx"}}),
            ),
        ],
    );
    let requests = config.speech_prewarm();
    let for_voice = |model: &str, speed, text: &str| {
        assert!(
            requests
                .iter()
                .any(|request| request.model == std::path::Path::new(model)
                    && request.speed_percent == speed
                    && request.text == text),
            "missing {text:?} for {model} at {speed}"
        );
    };
    for_voice("id.onnx", 125, "Station \u{2066}K,G,0,B,P\u{2069}.");
    for expected in [
        "From \u{2066}Hilltop\u{2069}.",
        "\u{2066}5,2,4,9,5,0\u{2069}",
        "Memory 1, 1.",
        "Scan list 21, RidgeScan.",
        "Selector 21, choice 1.",
        "Selector 22, choice 1.",
    ] {
        for_voice("site.onnx", 75, expected);
    }
    let id = PORT.parse().unwrap();
    assert!(
        config
            .radio
            .port(id)
            .unwrap()
            .scan_lists
            .contains_key(&long_name)
    );
    assert!(
        config.scopes[&crate::config::resources::candidate::ResourceScope::Port(id)]
            .permanent
            .effective
            .contains_key(long_name.as_str())
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.text.contains(&long_name))
    );
    assert!(
        requests
            .iter()
            .any(|request| request.text.contains("node,5,1,0,1,9"))
    );
    assert!(
        requests
            .iter()
            .any(|request| request.text.contains("Coffee Break")
                && request.text.contains("node,5,1,0,1,8"))
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.text.contains("Dormant Summit")
                || request.model == std::path::Path::new("dormant.onnx")
                || request.text.contains(['\u{2067}', '\u{2068}']))
    );
    // The radio projection can come from a generation without the speaking port.
    let mut mixed = Arc::into_inner(config).unwrap();
    mixed.radio = Arc::into_inner(configuration(&[(SECOND, "dormant")], &[]))
        .unwrap()
        .radio;
    assert!(mixed.radio.port(PORT.parse().unwrap()).is_none());
    let requests = mixed.speech_prewarm();
    assert!(
        requests
            .iter()
            .any(|request| request.text == "From \u{2066}Hilltop\u{2069}."
                && request.model == std::path::Path::new("site.onnx")
                && request.speed_percent == 75)
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.text.contains("RidgeScan"))
    );
}

#[test]
fn experimental_speech_warmup_uses_static_sentences_and_preserves_inherited_voice_settings() {
    use crate::station_fixture::{SECOND, SITE};

    let config = configuration(
        &[(PORT, "radio"), (SECOND, "dormant")],
        &[
            (
                SITE,
                ResourceKind::TelemetrySettings,
                "",
                json!({
                    "speech":{"voice":"site.sherpa.onnx","timing":{"speed_percent":90},"level_db":-5}
                }),
            ),
            (SECOND, ResourceKind::Metadata, "", json!({"enabled":false})),
            (
                SITE,
                ResourceKind::Message,
                "shared",
                json!({"content":"First saved sentence. Current time { $time }. Second saved sentence."}),
            ),
            (
                PORT,
                ResourceKind::Identifier,
                "id",
                json!({
                    "speech":{"text":"Welcome. The time is { $time }. Station ready.","model":"id.sherpa.onnx",
                              "timing":{"speed_percent":75},"level_db":-9},
                    "morse":{"text":"ID"}
                }),
            ),
            (
                PORT,
                ResourceKind::Tail,
                "tail",
                json!({"content":"{ shared } Goodbye."}),
            ),
            (
                PORT,
                ResourceKind::Announcement,
                "news",
                json!({"speech":{"text":"News bulletin."}}),
            ),
            (
                SECOND,
                ResourceKind::Message,
                "dormant",
                json!({"content":"Dormant only."}),
            ),
        ],
    );
    let requests = config.speech_prewarm();
    let request_for = |text| {
        let mut matching = requests.iter().filter(|request| {
            request.text == text
                && if matches!(text, "Welcome." | "Station ready." | "The time is") {
                    request.model == std::path::Path::new("id.sherpa.onnx")
                } else {
                    request.model == std::path::Path::new("site.sherpa.onnx")
                }
        });
        let first = matching
            .next()
            .unwrap_or_else(|| panic!("missing {text:?}"));
        assert!(matching.next().is_none(), "duplicated {text:?}");
        first
    };
    for text in ["Welcome.", "Station ready."] {
        let selected = request_for(text);
        assert_eq!(selected.model, std::path::Path::new("id.sherpa.onnx"));
        assert_eq!((selected.speed_percent, selected.level_db), (75, -9));
    }
    for text in [
        "First saved sentence.",
        "Current time",
        "Second saved sentence.",
        "Goodbye.",
        "News bulletin.",
        "No links",
    ] {
        let selected = request_for(text);
        assert_eq!(selected.model, std::path::Path::new("site.sherpa.onnx"));
        assert_eq!((selected.speed_percent, selected.level_db), (100, -5));
    }
    assert!(
        !requests
            .iter()
            .any(|request| request.text.contains(['\u{2067}', '\u{2068}'])
                || request.text == "Dormant only.")
    );
}

#[test]
fn speech_prewarm_keeps_exact_voice_names_and_their_own_ports() {
    use crate::station_fixture::SECOND;
    use std::ffi::OsStr;

    let voices = [(PORT, "voices/main.onnx"), (SECOND, "voices/./main.onnx")];
    let settings = voices.map(|(port, voice)| {
        (
            port,
            ResourceKind::TelemetrySettings,
            "",
            json!({"speech":{"voice":voice}}),
        )
    });
    let config = configuration(&[(PORT, "one"), (SECOND, "two")], &settings);
    let warm = config.scoped_speech_prewarm();
    for (port, voice) in voices {
        let entry = warm
            .iter()
            .find(|item| {
                item.source.model.as_os_str() == OsStr::new(voice) && item.source.text == "0"
            })
            .unwrap();
        assert_eq!(entry.origins, [(port.parse().unwrap(), 0)]);
    }
}
