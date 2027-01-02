use crate::config::resources::candidate::ResourceKind;
use crate::station_fixture;
use serde_json::json;
use station_fixture::{FOURTH, PORT, SECOND, SITE, THIRD};

use super::*;
use crate::{
    command::LinkAction,
    config::ResolvedNodeSettings,
    media::{FileRequest, MediaError, PreparedAudio, SpeechRequest, StationMediaSession},
    schedule::{CivilTime, Weekday},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct Media;
struct TestPcm(usize);
impl crate::audio::PcmStreamReader for TestPcm {
    fn render(&mut self, output: &mut [f32]) -> crate::audio::PcmRead {
        let count = output.len().min(20_000_usize.saturating_sub(self.0));
        output[..count].fill(0.25);
        self.0 += count;
        if count == 0 {
            crate::audio::PcmRead::Finished
        } else if self.0 == 20_000 {
            crate::audio::PcmRead::FinalSamples(count)
        } else {
            crate::audio::PcmRead::Samples(count)
        }
    }
}
struct TestStation(Option<Arc<Mutex<Vec<String>>>>);
impl StationMediaSession for TestStation {
    fn register_program(
        &mut self,
        program: crate::media::MediaProgram,
        one_shot: bool,
    ) -> Result<Box<dyn crate::audio::PcmStreamReader>, MediaError> {
        for source in program.primary {
            if let (true, Some(messages), Some(speech)) = (one_shot, &self.0, source.speech) {
                messages.lock().unwrap().push(speech.text);
            }
        }
        Ok(Box::new(TestPcm(0)))
    }
    fn register_prepared(
        &mut self,
        _: PreparedAudio,
    ) -> Result<Box<dyn crate::audio::PcmStreamReader>, MediaError> {
        Ok(Box::new(TestPcm(0)))
    }
    fn start(&mut self) -> Result<(), MediaError> {
        Ok(())
    }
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
    fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
        Ok(Box::new(TestStation(None)))
    }
}
#[derive(Default)]
struct FenceMedia(Mutex<Vec<OrdinaryMediaAuthority>>);

impl FenceMedia {
    fn latest_for(&self, port: &str) -> OrdinaryMediaAuthority {
        let port = port.parse().unwrap();
        self.0
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|owner| owner.port() == port)
            .unwrap()
            .clone()
    }
}

impl NativeFilePreparer for FenceMedia {
    fn file(&self, request: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Media.file(request)
    }
}

impl NativeSpeechPreparer for FenceMedia {
    fn speech(&self, request: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Media.speech(request)
    }
}

impl NativeMediaPreparer for FenceMedia {
    fn station(
        &self,
        node: &str,
        generation: u64,
    ) -> Result<Box<dyn StationMediaSession>, MediaError> {
        Media.station(node, generation)
    }

    fn station_for_scope(
        &self,
        authority: OrdinaryMediaAuthority,
    ) -> Result<Box<dyn StationMediaSession>, MediaError> {
        let session = self.station(&authority.port().to_string(), authority.generation())?;
        self.0.lock().unwrap().push(authority);
        Ok(session)
    }
}

struct CapturingMedia(Arc<Mutex<Vec<String>>>);

#[test]
fn phone_recording_prompt_plays_its_ready_tone_after_speech() {
    use crate::{media::MediaProgram, messages::VoicePrompt};

    struct Captured(Arc<Mutex<Vec<MediaProgram>>>);
    impl StationMediaSession for Captured {
        fn register_program(
            &mut self,
            program: MediaProgram,
            one_shot: bool,
        ) -> Result<Box<dyn crate::audio::PcmStreamReader>, MediaError> {
            if one_shot {
                self.0.lock().unwrap().push(program);
            }
            Ok(Box::new(TestPcm(0)))
        }
        fn start(&mut self) -> Result<(), MediaError> {
            Ok(())
        }
    }
    impl NativeFilePreparer for Captured {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeSpeechPreparer for Captured {
        fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeMediaPreparer for Captured {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Ok(Box::new(Self(Arc::clone(&self.0))))
        }
    }
    let programs = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Captured(Arc::clone(&programs)),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    runtime
        .prepare_voice_menu(PORT, VoicePrompt::RecordPhone)
        .unwrap();
    runtime
        .prepare_voice_menu(PORT, VoicePrompt::RecordRf)
        .unwrap();
    let recorded = programs.lock().unwrap();
    let [phone, rf] = recorded.as_slice() else {
        panic!("expected both source prompts")
    };
    let [spoken, ready] = phone.primary.as_slice() else {
        panic!("phone prompt and its ready tone")
    };
    assert!(
        spoken
            .speech
            .as_ref()
            .unwrap()
            .text
            .contains("after the beep")
    );
    assert!(ready.speech.is_none());
    let tone = ready.tone.as_ref().unwrap();
    assert_eq!(tone.sequence, "1000/140");
    assert!(rf.primary.iter().all(|source| source.tone.is_none()));
    assert!(runtime.stop(0));
}

#[test]
fn private_phone_login_stream_leaves_station_idle_until_public_status_is_queued() {
    use crate::{
        audio::PcmRead,
        link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource},
        messages::PhoneAuthenticationPrompt::Login,
    };
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(PORT, json!({}), &[], &CapturingMedia(spoken.clone()));
    let phone = PeerSignals::for_reverse_phone(
        PhoneSource::new(
            PhoneAccountId::new("telephone").unwrap(),
            1,
            PhoneCallId::new([5; 16]).unwrap(),
            1,
            1,
        )
        .unwrap(),
    );
    let caller = phone.reply_target();
    assert!(matches!(
        runtime.prepare_private_phone_prompt(PORT, Login, &PeerSignals::new().reply_target()),
        Err(RuntimeError::Rejected)
    ));
    let mut login = runtime
        .prepare_private_phone_prompt(PORT, Login, &caller)
        .unwrap();
    let mut output = [0.0; 32];
    assert_eq!(login.render(&mut output), PcmRead::Samples(32));
    assert_eq!(output, [0.25; 32]);
    assert!(!runtime.node(PORT).unwrap().live_media_active());
    phone.end();
    assert!(matches!(
        runtime.prepare_private_phone_prompt(PORT, Login, &caller),
        Err(RuntimeError::Rejected)
    ));
    assert_eq!(
        spoken.lock().unwrap().as_slice(),
        ["Enter your mailbox number followed by pound"]
    );
    runtime
        .queue_status(PORT, LinkAction::Status, None, clock(), None)
        .unwrap();
    assert!(runtime.node(PORT).unwrap().live_media_active());
    drop(login);
    assert!(runtime.stop(0));
}

#[test]
fn station_media_priority_includes_playing_local_media_and_receiving_sources() {
    use crate::{controller::ParrotOutput, link::LocalMedia};
    let mut runtime = command_runtime_media_settings(PORT, true, None, json!({}), &[], &Media);
    let node = runtime.node(PORT).unwrap();
    assert!(!node.live_media_active());
    let (_, mut tx) = node.register_audio().unwrap();
    let mut owner = tx.acquire().unwrap();
    let controller = &mut owner.state().controller;
    let mut rf = [0.0; 4];
    controller.process_audio_with_parrot(
        false,
        false,
        false,
        &[],
        &mut rf,
        ParrotOutput {
            branches: None,
            samples: &mut [0.0; 4],
            active: &mut false,
            replies: None,
            regeneration: None,
            local_media: LocalMedia {
                samples: &[0.25; 4],
                active: true,
            },
        },
    );
    assert!(!node.event_activity().active);
    assert!(node.live_media_active());
    for (receiving, linked) in [(true, false), (false, true)] {
        controller.process_event(receiving, linked);
        assert!(node.event_activity().active);
        assert!(node.live_media_active());
    }
    drop(owner);
    assert!(runtime.stop(0));
}

#[test]
fn phone_diagnostics_prepare_only_for_the_current_authenticated_call() {
    use crate::audio::PcmRead;
    use crate::link::{PhoneAccountId, PhoneSource};
    use crate::messages::OperationResult;
    let messages = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let source = PhoneSource::new(
        PhoneAccountId::new("provider").unwrap(),
        1,
        "aabbccddeeff00112233445566778899".parse().unwrap(),
        2,
        3,
    )
    .unwrap();
    let signals = crate::link::PeerSignals::for_phone(source);
    let reply = signals.reply_target();
    let ordinary_peer = crate::link::PeerSignals::new().reply_target();
    for recipient in [&ordinary_peer, &reply] {
        assert!(matches!(
            runtime.prepare_phone_operation_result(PORT, OperationResult::Completed, recipient),
            Err(RuntimeError::Rejected)
        ));
        assert!(matches!(
            runtime.prepare_phone_link_event(PORT, "2000", true, None, recipient),
            Err(RuntimeError::Rejected)
        ));
    }
    assert!(signals.authenticate_phone());
    let before = messages.lock().unwrap().clone();
    assert!(matches!(
        runtime.prepare_phone_status(PORT, LinkAction::Status, None, clock(), &ordinary_peer,),
        Err(RuntimeError::Rejected)
    ));
    assert_eq!(
        runtime.queue_macro_stopped(PORT, Some(reply.clone())),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(
        runtime.queue_loop_rejected(PORT, "2000", Some(reply.clone())),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(
        runtime.queue_remote_command_unsupported(PORT, "2000", Some(reply.clone())),
        Err(RuntimeError::Rejected)
    );
    for action in [LinkAction::Status, LinkAction::Time] {
        assert_eq!(
            runtime.queue_status(PORT, action, None, clock(), Some(reply.clone())),
            Err(RuntimeError::Rejected)
        );
    }
    assert_eq!(*messages.lock().unwrap(), before);

    let mut status = runtime
        .prepare_phone_status(PORT, LinkAction::Status, None, clock(), &reply)
        .unwrap();
    let mut samples = [0.0; 32];
    assert_eq!(status.render(&mut samples), PcmRead::Samples(32));
    assert_eq!(samples, [0.25; 32]);
    runtime
        .prepare_phone_status(PORT, LinkAction::Time, None, clock(), &reply)
        .unwrap()
        .cancel();
    let without_civil = RuntimeClock {
        civil: None,
        ..clock()
    };
    assert!(matches!(
        runtime.prepare_phone_status(PORT, LinkAction::Time, None, without_civil, &reply),
        Err(RuntimeError::Clock)
    ));
    for connected in [true, false] {
        let mut notice = runtime
            .prepare_phone_link_event(PORT, "2000", connected, None, &reply)
            .unwrap()
            .unwrap();
        assert_eq!(notice.render(&mut samples), PcmRead::Samples(32));
    }
    assert!(matches!(
        runtime.prepare_phone_link_event(PORT, "not-a-link", true, Some("N0TEST"), &reply),
        Err(RuntimeError::Rejected)
    ));
    let spoken = messages.lock().unwrap();
    assert_eq!(
        &spoken[before.len()..],
        &[
            "No links",
            "node,2,0,0,0 connected",
            "node,2,0,0,0 disconnected"
        ]
    );
    drop(spoken);
    let mut result = runtime
        .prepare_phone_operation_result(PORT, OperationResult::Completed, &reply)
        .unwrap();
    samples.fill(0.0);
    assert_eq!(result.render(&mut samples), PcmRead::Samples(32));
    assert_eq!(samples, [0.25; 32]);
    signals.end();
    assert!(matches!(
        runtime.prepare_phone_operation_result(PORT, OperationResult::Completed, &reply),
        Err(RuntimeError::Rejected)
    ));
    assert!(matches!(
        runtime.prepare_phone_status(PORT, LinkAction::Status, None, clock(), &reply),
        Err(RuntimeError::Rejected)
    ));
    assert!(runtime.stop(0));
}

#[test]
fn dtmf_macro_reload_prepares_catalog_and_retires_already_queued_work() {
    use crate::command_language::MacroOutcome;
    use crate::runtime::dtmf::{DigitEvent, DigitOutcome};
    let mut runtime = command_runtime(
        json!({"mappings":{"status-macro":{"command":"*95","protected":false,"action":"call_macro","macro":"status"}}}),
        &[(
            "macro",
            "status",
            json!({"actions":[{"action":"pause","timing":{"duration_ms":25}},{"action":"link_status"}]}),
        )],
    );
    let mut admitted = None;
    for digit in "*95#".chars() {
        if let Some(DigitOutcome::Mapped(input)) = runtime.digit(
            PORT,
            DigitEvent::Digit {
                digit,
                now_ms: 1000,
            },
        ) {
            let links::LinkEffect::CommandQueued(reply) =
                runtime.dispatch_mapping(PORT, input, clock()).unwrap()
            else {
                panic!("macro admission")
            };
            admitted = Some(reply);
        }
    }
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    let reply = admitted.unwrap();
    station_fixture::reload(
        &mut runtime,
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        RuntimeClock {
            now_ms: 1001,
            ..clock()
        },
    )
    .unwrap();
    assert_eq!(reply.outcome(), Some(MacroOutcome::Cancelled));
    assert!(
        runtime
            .advance_commands(
                PORT,
                RuntimeClock {
                    now_ms: 3000,
                    ..clock()
                }
            )
            .unwrap()
            .is_none()
    );
    assert!(runtime.stop(3001));
}

#[test]
fn manually_selected_message_does_not_renew_its_polite_wait_after_source_unkey() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(&[(PORT,"1000")], &[(PORT, ResourceKind::Message, "report", json!({"speech": {"text": "Report"}, "morse": {"text": "E"}, "dtmf_id": "1", "polite": {"timing": {"maximum_wait_ms": 20}, "expiry": "skip"}}))]),
        &CapturingMedia(messages.clone()), adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>), clock(),
    ).unwrap();
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = tx.acquire().unwrap();
    let controller = &mut generation.state().controller;
    controller.process_audio(false, false, &[], &mut [0.0; 12_000]);
    let peer = crate::link::PeerSignals::new();
    peer.set_radio_keyed(true);
    runtime
        .queue_message(PORT, "1", Some(peer.reply_target()))
        .unwrap();
    controller.process_audio(false, false, &[], &mut [0.0; 1920]);
    peer.set_radio_keyed(false);
    controller.process_audio(false, false, &[], &mut [0.0]);
    runtime.prepare_messages(clock());
    let mut output = [0.0; 20_000];
    controller.process_audio(false, false, &[], &mut output);
    assert!(
        output.iter().all(|sample| *sample == 0.0),
        "expired manual content must not play after source unkey"
    );
    assert!(messages.lock().unwrap().is_empty());
    drop(generation);
    assert!(runtime.stop(0));
}

#[test]
fn manual_identifier_and_tail_success_satisfy_their_automatic_opportunity() {
    for kind in [ResourceKind::Identifier, ResourceKind::Tail] {
        let family = kind.as_str();
        let mut fields = json!({"timing":{"interval_ms":1000},"speech":{"text":"Report"},"morse":{"text":"E"},"dtmf_id":"1"});
        if kind == ResourceKind::Identifier {
            fields["regardless_of_activity"] = json!(true);
        }
        let messages = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = station_fixture::start(
            station_fixture::configuration(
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
                    (PORT, kind, "report", fields),
                ],
            ),
            &CapturingMedia(messages.clone()),
            adapter,
            |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
            clock(),
        )
        .unwrap();
        let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut generation = tx.acquire().unwrap();
        let controller = &mut generation.state().controller;
        controller.process_audio(false, false, &[], &mut [0.0; 12_000]);
        runtime.queue_message(PORT, "1", None).unwrap();
        controller.process_audio(false, false, &[], &mut [0.0]);
        runtime.prepare_messages(clock());
        let mut played = [0.0; 20_000];
        controller.process_audio(false, false, &[], &mut played);
        assert_eq!(played, [0.25; 20_000]);
        if family == "tail" {
            controller.process_audio(true, false, &[], &mut [0.0]);
            controller.process_audio(false, false, &[], &mut [0.0; 12_001]);
        } else {
            controller.process_audio(false, false, &[], &mut [0.0; 21_000]);
        }
        runtime.prepare_messages(clock());
        assert_eq!(
            messages.lock().unwrap().len(),
            1,
            "manual {family} must not immediately play again automatically"
        );
        controller.process_audio(false, false, &[], &mut [0.0; 60_000]);
        if family == "tail" {
            controller.process_audio(true, false, &[], &mut [0.0]);
            controller.process_audio(false, false, &[], &mut [0.0]);
        }
        runtime.prepare_messages(clock());
        assert_eq!(
            messages.lock().unwrap().len(),
            2,
            "{family} becomes eligible after its normal interval"
        );
        drop(generation);
        assert!(runtime.stop(0));
    }
}

#[test]
fn staged_event_owner_rejection_preserves_the_station_and_other_fan_claims() {
    use crate::config::resources::candidate::ResourceScope;
    use crate::site::{OutputRequest, SiteCommand, SiteError};

    use ResourceKind::{Event, Fan, Macro, Output};
    let gpio =
        |line: &str| json!({"enabled":true,"source":{"type":"gpiod","device":"board","line":line}});
    let configuration = |aux_output| {
        station_fixture::configuration(
            &[(PORT, "radio")],
            &[
                (PORT, Output, "blower", gpio("1")),
                (
                    PORT,
                    Fan,
                    "cooler",
                    json!({"enabled":true,"output":"blower"}),
                ),
                (PORT, Output, aux_output, gpio("2")),
                (
                    PORT,
                    Fan,
                    "auxiliary",
                    json!({"enabled":true,"output":aux_output}),
                ),
                (
                    SITE,
                    Macro,
                    "notice",
                    json!({"actions":[{"action":"announce_time"}]}),
                ),
                (
                    SITE,
                    Event,
                    "notice",
                    json!({"start":{"at":"every day at 00:02 in UTC","macro":"notice"}}),
                ),
            ],
        )
    };
    let incumbent = configuration("old-relay");
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>)
    };
    let mut runtime =
        station_fixture::start(incumbent.clone(), &Media, adapter, device, clock()).unwrap();
    let port = ResourceScope::Port(PORT.parse().unwrap());
    let site = ResourceScope::Site(SITE.parse().unwrap());
    let old_fan = incumbent.scopes[&port]
        .equipment
        .settings
        .fans
        .iter()
        .find(|fan| fan.name == "auxiliary")
        .unwrap();
    let mut next = configuration("new-relay");
    let scopes = &mut Arc::get_mut(&mut next).unwrap().scopes;
    let site_events = scopes[&site].events.events.clone();
    let target = scopes.get_mut(&port).unwrap();
    assert_eq!(site_events[0].owner, site);
    assert_eq!(target.events.events[0].owner, port);
    let valid_events = std::mem::replace(&mut target.events.events, site_events);
    target
        .equipment
        .settings
        .fans
        .iter_mut()
        .find(|fan| fan.name == "auxiliary")
        .unwrap()
        .clone_from(old_fan);

    assert_eq!(
        station_fixture::reload(&mut runtime, next.clone(), &Media, adapter, device, clock()),
        Err(RuntimeError::Preparation)
    );
    assert!(Arc::ptr_eq(
        runtime.modular_configuration().unwrap(),
        &incumbent
    ));
    assert!(!runtime.reload_pending());

    Arc::get_mut(&mut next)
        .unwrap()
        .scopes
        .get_mut(&port)
        .unwrap()
        .events
        .events = valid_events;
    station_fixture::reload(&mut runtime, next.clone(), &Media, adapter, device, clock()).unwrap();
    assert!(Arc::ptr_eq(runtime.modular_configuration().unwrap(), &next));
    let output = |name: &str| SiteCommand::Output {
        name: name.into(),
        request: OutputRequest::On,
    };
    assert_eq!(
        runtime
            .equipment_command(PORT, output("old-relay"), clock().now_ms)
            .err(),
        Some(SiteError::UnknownName)
    );
    assert_eq!(
        runtime
            .equipment_command(PORT, output("blower"), clock().now_ms)
            .err(),
        Some(SiteError::Unsafe)
    );
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn site_manual_command_publishes_inhibit_without_waiting_for_poll() {
    use crate::site::{SiteCommand, SiteError};

    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Radio,
                "",
                json!({"duplex_mode": "full"}),
            )],
        ),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let site = runtime.equipment_work(SITE).unwrap();
    let port = runtime.equipment_work(PORT).unwrap();
    assert!(site.is_current() && port.is_current());
    assert!(!site.same_owner(&port));
    drop((site, port));
    assert!(runtime.equipment_work(SECOND).is_none());
    assert_eq!(
        runtime.equipment_command(SITE, SiteCommand::Inhibit(true), 0),
        Err(SiteError::Unavailable)
    );
    assert_eq!(
        runtime.equipment_command(SECOND, SiteCommand::Inhibit(true), 0),
        Err(SiteError::UnknownName)
    );
    assert!(
        runtime
            .advance_equipment(SITE, 0, &Default::default(), &Default::default())
            .is_empty()
    );
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut actual = Vec::new();
    for inhibit in [true, false] {
        runtime
            .equipment_command(PORT, SiteCommand::Inhibit(inhibit), 0)
            .unwrap();
        runtime.advance_equipment(PORT, 0, &Default::default(), &Default::default());
        let mut guard = tx.acquire().unwrap();
        let mut audio = [0.25; 48];
        actual.push(
            guard
                .state()
                .controller
                .process_audio(true, false, &[], &mut audio),
        );
    }
    assert!(runtime.stop(0));
    assert_eq!(actual, [false, true]);
}

#[test]
fn site_inhibit_is_seeded_before_reloaded_audio_becomes_available() {
    let document = station_fixture::configuration(
        &[(PORT, "1000")],
        &[(
            PORT,
            ResourceKind::Radio,
            "",
            json!({"duplex_mode": "full"}),
        )],
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        document.clone(),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let node = runtime.node(PORT).unwrap();
    node.site()
        .command(crate::site::SiteCommand::Inhibit(true), 0)
        .unwrap();
    station_fixture::reload(
        &mut runtime,
        document,
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = rx.acquire_pair(&mut tx).unwrap();
    let mut audio = [0.25; 48];
    generation
        .transmit()
        .controller
        .process_audio(true, false, &[], &mut audio);
    let muted = audio.iter().all(|sample| *sample == 0.0);
    drop(generation);
    assert!(runtime.stop(0));
    assert!(
        muted,
        "replacement must start with the retained safety inhibit"
    );
}

#[test]
fn site_runtime_reload_keeps_history_and_original_pulse_deadline() {
    use crate::site::{
        FanOutput, Observation, OutputRequest, ReadingQuality, SiteCommand, SiteObservations,
    };
    let source = |pulse_ms: u64| {
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[
                (
                    PORT,
                    ResourceKind::Sensor,
                    "supply",
                    json!({"enabled":true,"source":{"type":"hwmon","device":"/sys/selected","channel":"in1_input"}}),
                ),
                (
                    PORT,
                    ResourceKind::Output,
                    "relay",
                    json!({"enabled":true,"source":{"type":"gpiod","device":"/dev/gpiochip0","line":"7"},"timing":{"pulse_ms":pulse_ms}}),
                ),
            ],
        )
    };
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let mut runtime =
        station_fixture::start(source(500), &Media, adapter, device, clock()).unwrap();
    let observations = SiteObservations {
        sensors: [(
            "supply".into(),
            Observation {
                value: Some(13.8),
                observed_at_ms: Some(1000),
                quality: ReadingQuality::Valid,
            },
        )]
        .into(),
        outputs: [(
            "relay".into(),
            FanOutput {
                available: true,
                pwm: false,
            },
        )]
        .into(),
        ..Default::default()
    };
    let site = runtime.node(PORT).unwrap().site();
    site.advance(1000, &observations, &Default::default());
    site.command(
        SiteCommand::Output {
            name: "relay".into(),
            request: OutputRequest::Pulse,
        },
        1000,
    )
    .unwrap();
    let mut now = clock();
    now.now_ms = 1200;
    station_fixture::reload(&mut runtime, source(900), &Media, adapter, device, now).unwrap();
    let snapshot = runtime.node(PORT).unwrap().site().snapshot(1200);
    assert_eq!(snapshot.outputs["relay"].pulse_deadline_ms, Some(1500));
    assert_eq!(snapshot.sensors["supply"].minimum.unwrap().value, 13.8);
    assert!(runtime.detached(PORT, 1));
    runtime.reclaim();
    runtime
        .node(PORT)
        .unwrap()
        .site()
        .advance(1500, &observations, &Default::default());
    assert!(!runtime.node(PORT).unwrap().site().snapshot(1500).outputs["relay"].requested_on);
    assert!(runtime.stop(1600));
}

#[test]
fn site_equipment_command_rechecks_account_revision_before_resetting_sensor_extrema() {
    use crate::{
        command_language::{
            CommandAuthorization, CommandSource, InvocationContext, prepare_runtime_action,
        },
        config::resources::candidate::ResourceScope,
        site::{Observation, ReadingQuality, SiteObservations},
    };
    use std::sync::atomic::AtomicU64;

    let settings = station_fixture::configuration(
        &[],
        &[(
            SITE,
            ResourceKind::Sensor,
            "outdoor",
            json!({"enabled": true, "source": {"type": "hwmon", "device": "/sys/selected", "channel": "temp1_input"}}),
        )],
    );
    let mut runtime = station_fixture::start(
        settings,
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let now = clock();
    runtime.advance_equipment(
        SITE,
        now.now_ms,
        &SiteObservations {
            sensors: [(
                "outdoor".into(),
                Observation {
                    value: Some(12.5),
                    observed_at_ms: Some(now.now_ms),
                    quality: ReadingQuality::Valid,
                },
            )]
            .into(),
            ..Default::default()
        },
        &Default::default(),
    );
    let generation = runtime.site_work(SITE).unwrap();
    let revision = Arc::new(AtomicU64::new(1));
    let action =
        prepare_runtime_action(&json!({"action":"reset_extrema","name":"outdoor"})).unwrap();
    let admit = |epoch| {
        action
            .admit(
                &InvocationContext {
                    owner: ResourceScope::Site(SITE.parse().unwrap()),
                    source: CommandSource::Management("operator".into()),
                    generation: generation.clone(),
                    requires_grant: false,
                    authorization: Some(Arc::new(CommandAuthorization::new(
                        revision.clone(),
                        epoch,
                        |action| {
                            matches!(
                                action,
                                crate::command_language::Action::Site(
                                    crate::site::SiteCommand::ResetExtrema(_)
                                )
                            )
                        },
                    ))),
                },
                false,
            )
            .unwrap()
    };
    let old_request = admit(1);
    revision.store(2, Ordering::Release);
    assert!(generation.is_current());
    assert!(matches!(
        runtime.management_invocation(old_request, now),
        Err(RuntimeError::Rejected)
    ));
    let before = runtime.site_controller(SITE).unwrap().snapshot(now.now_ms);
    assert_eq!(before.sensors["outdoor"].maximum.unwrap().value, 12.5);
    let (scope, links::LinkEffect::SiteCommand(command, permit)) =
        runtime.management_invocation(admit(2), now).unwrap()
    else {
        panic!("expected a fresh site equipment command");
    };
    assert_eq!(scope, SITE);
    assert!(permit.current(Some(now.now_ms)));
    runtime
        .equipment_command(&scope, command, now.now_ms)
        .unwrap();
    let after = runtime.site_controller(SITE).unwrap().snapshot(now.now_ms);
    assert_eq!(after.sensors["outdoor"].maximum, None);
    assert_eq!(after.sensors["outdoor"].minimum, None);
    assert_eq!(after.sensors["outdoor"].current.value, Some(12.5));
}

#[test]
fn site_runtime_message_uses_current_measurement_and_reports_stale_as_unavailable() {
    use crate::site::{Observation, ReadingQuality, SiteObservations};
    for (now_ms, expected) in [
        (1000, "Temperature is 12.5."),
        (6000, "outdoor is unavailable."),
    ] {
        let messages = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = station_fixture::start(station_fixture::configuration(&[(PORT,"1000")], &[(PORT, ResourceKind::Sensor, "outdoor", json!({"enabled": true, "source": {"type": "hwmon", "device": "/sys/selected", "channel": "temp1_input"}})), (PORT, ResourceKind::Message, "site-temperature", json!({"bindings": {"temperature": "sensor:outdoor"}, "dtmf_id": "1"}))]), &CapturingMedia(messages.clone()), adapter, |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>), clock()).unwrap();
        runtime.node(PORT).unwrap().site().advance(
            1000,
            &SiteObservations {
                sensors: [(
                    "outdoor".into(),
                    Observation {
                        value: Some(12.5),
                        observed_at_ms: Some(1000),
                        quality: ReadingQuality::Valid,
                    },
                )]
                .into(),
                ..Default::default()
            },
            &Default::default(),
        );
        runtime.queue_message(PORT, "1", None).unwrap();
        let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut generation = rx.acquire_pair(&mut tx).unwrap();
        generation
            .transmit()
            .controller
            .process_audio(false, false, &[], &mut [0.0; 12001]);
        let mut now = clock();
        now.now_ms = now_ms;
        runtime.prepare_messages(now);
        assert_eq!(*messages.lock().unwrap(), [expected]);
        drop(generation);
        assert!(runtime.stop(now_ms));
    }
}

#[test]
fn site_report_captures_after_unkey_and_answers_only_the_requesting_peer() {
    use crate::site::{Observation, ReadingQuality, SiteObservations};
    for (selector, now_ms, expected) in [
        (
            "1",
            1000,
            "Battery at 1,0,0,0 is \u{2062}13.3\u{2069} volts.",
        ),
        ("1", 6000, "Battery at 1,0,0,0 is unavailable."),
        ("2", 1000, "door is inactive."),
        ("99", 1000, "The requested site reading is unavailable."),
    ] {
        let messages = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = station_fixture::start(
            station_fixture::configuration(&[(PORT,"1000")], &[(PORT, ResourceKind::Sensor, "battery", json!({"enabled": true, "source": {"type": "hwmon", "device": "/sys/selected", "channel": "in1_input"}, "unit": "volts", "precision": 1, "dtmf_id": "1", "label": "Battery at { $node-key }"})), (PORT, ResourceKind::Input, "door", json!({"enabled": true, "source": {"type": "gpiod", "device": "/dev/gpiochip0", "line": "3"}, "dtmf_id": "2"}))]),
            &CapturingMedia(messages.clone()), adapter,
            |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>), clock(),
        ).unwrap();
        let peer = crate::link::PeerSignals::new();
        peer.set_radio_keyed(true);
        runtime
            .queue_site_report(PORT, selector, Some(peer.reply_target()))
            .unwrap();
        let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut generation = rx.acquire_pair(&mut tx).unwrap();
        let mut audio = [0.0; 960];
        generation
            .transmit()
            .controller
            .process_audio(false, false, &[], &mut audio);
        runtime.prepare_messages(clock());
        assert!(messages.lock().unwrap().is_empty());
        runtime.node(PORT).unwrap().site().advance(
            1000,
            &SiteObservations {
                sensors: [(
                    "battery".into(),
                    Observation {
                        value: Some(13.26),
                        observed_at_ms: Some(1000),
                        quality: ReadingQuality::Valid,
                    },
                )]
                .into(),
                inputs: [(
                    "door".into(),
                    Observation {
                        value: Some(false),
                        observed_at_ms: Some(1000),
                        quality: ReadingQuality::Valid,
                    },
                )]
                .into(),
                ..Default::default()
            },
            &Default::default(),
        );
        peer.set_radio_keyed(false);
        generation
            .transmit()
            .controller
            .process_audio(false, false, &[], &mut audio);
        runtime.prepare_messages(RuntimeClock { now_ms, ..clock() });
        assert_eq!(*messages.lock().unwrap(), [expected]);
        let mut parrot = [0.0; 960];
        let mut active = false;
        let mut replies = [crate::controller::PeerReplySample::default(); 960];
        generation.transmit().controller.process_audio_with_parrot(
            false,
            false,
            false,
            &[],
            &mut audio,
            crate::controller::ParrotOutput {
                branches: None,
                samples: &mut parrot,
                active: &mut active,
                replies: Some(&mut replies),
                regeneration: None,
                local_media: Default::default(),
            },
        );
        assert!(audio.iter().all(|sample| *sample == 0.0));
        assert!(
            replies
                .iter()
                .any(|sample| sample.sample != 0.0 && sample.target == peer.reply_identity())
        );
        assert_eq!(
            runtime.node(PORT).unwrap().site().snapshot(1000).sensors["battery"]
                .current
                .value,
            Some(13.26),
            "display precision never rounds policy readings"
        );
        drop(generation);
        assert!(runtime.stop(now_ms));
    }
}

#[test]
fn sensor_status_uses_the_associated_port_and_link_snapshot() {
    use crate::config::resources::candidate::ResourceScope;

    let sensor = |label| {
        json!({
            "enabled": true,
            "source": {"type": "hwmon", "device": "/sys/selected", "channel": "in1_input"},
            "label": label
        })
    };
    let configuration = station_fixture::configuration(
        &[(PORT, "ridge")],
        &[
            (SITE, ResourceKind::Sensor, "supply", sensor("Power supply")),
            (
                PORT,
                ResourceKind::Sensor,
                "battery",
                sensor("Port { $node-key }: { $link-status }"),
            ),
        ],
    );
    let mut runtime = station_fixture::start(
        Arc::clone(&configuration),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let site_scope = &configuration.scopes[&ResourceScope::Site(SITE.parse().unwrap())];
    let port_scope = &configuration.scopes[&ResourceScope::Port(PORT.parse().unwrap())];
    let node = runtime.node(PORT).unwrap();
    let snapshot = node.site().snapshot(clock().now_ms);
    assert_eq!(
        site_scope.sensor_display_name::<(), ()>("supply", &snapshot, clock(), None),
        Some("Power supply".into())
    );
    assert_eq!(
        site_scope.sensor_display_name::<(), ()>("missing", &snapshot, clock(), None),
        None
    );
    assert_eq!(
        port_scope.sensor_display_name::<(), ()>("battery", &snapshot, clock(), None),
        None
    );
    let label = port_scope
        .sensor_display_name("battery", &snapshot, clock(), Some(node))
        .unwrap();
    assert!(label.contains("ridge"), "{label}");
    assert!(label.contains("NO LINKS"), "{label}");
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn site_report_rejects_empty_and_noncanonical_selectors_before_admission() {
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    for selector in ["", "0", "01", "unknown"] {
        assert_eq!(
            runtime.queue_site_report(PORT, selector, None),
            Err(RuntimeError::Rejected)
        );
    }
    assert_eq!(
        runtime.queue_site_report("missing", "1", None),
        Err(RuntimeError::MissingNode)
    );
    for _ in 0..4 {
        runtime.queue_site_report(PORT, "99", None).unwrap();
    }
    assert_eq!(
        runtime.queue_site_report(PORT, "99", None),
        Err(RuntimeError::Rejected),
        "invalid selectors must not consume reply capacity"
    );
    assert!(runtime.stop(0));
}

#[test]
fn site_named_notification_retries_after_queue_pressure_and_plays_locally() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                SITE,
                ResourceKind::Message,
                "ready",
                json!({"content": "Ready", "dtmf_id": "1"}),
            )],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    assert_eq!(
        runtime.cancel_message("missing"),
        Err(RuntimeError::MissingNode)
    );
    assert_eq!(
        runtime.queue_named_message("missing", "ready"),
        Err(RuntimeError::MissingNode)
    );
    assert_eq!(
        runtime.queue_named_message(PORT, "missing"),
        Err(RuntimeError::Preparation)
    );
    let peer = crate::link::PeerSignals::new();
    peer.set_radio_keyed(true);
    for _ in 0..4 {
        runtime
            .queue_message(PORT, "1", Some(peer.reply_target()))
            .unwrap();
    }
    assert_eq!(runtime.queue_named_message(PORT, "ready"), Ok(false));
    runtime.prepare_messages(clock());
    assert!(messages.lock().unwrap().is_empty());
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = rx.acquire_pair(&mut tx).unwrap();
    peer.end();
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut [0.0; 12001]);
    runtime.prepare_messages(clock());
    assert_eq!(runtime.queue_named_message(PORT, "ready"), Ok(true));
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut [0.0]);
    runtime.prepare_messages(clock());
    assert_eq!(*messages.lock().unwrap(), ["Ready"]);
    let mut audio = [0.0; 960];
    let mut parrot = [0.0; 960];
    let mut active = false;
    let mut replies = [crate::controller::PeerReplySample::default(); 960];
    generation.transmit().controller.process_audio_with_parrot(
        false,
        false,
        false,
        &[],
        &mut audio,
        crate::controller::ParrotOutput {
            branches: None,
            samples: &mut parrot,
            active: &mut active,
            replies: Some(&mut replies),
            regeneration: None,
            local_media: Default::default(),
        },
    );
    assert!(audio.iter().any(|sample| *sample != 0.0));
    assert!(replies.iter().all(|sample| sample.sample == 0.0));
    runtime.cancel_message(PORT).unwrap();
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut audio);
    assert_eq!(audio, [0.0; 960]);
    drop(generation);
    assert!(runtime.stop(0));
}

#[test]
fn site_alarm_uses_compiled_composition_and_registered_port_identity() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[
                (PORT, ResourceKind::Metadata, "", json!({"name":"Control room"})),
                (PORT, ResourceKind::Allstarlink, "", json!({"enabled":true,"node_number":98765})),
                (PORT, ResourceKind::Input, "door", json!({"enabled":true,"source":{"type":"gpiod","device":"/dev/gpiochip0","line":"3"}})),
                (
                    PORT,
                    ResourceKind::Alarm,
                    "door-open",
                    json!({"source":"door","condition":"inactive","trip_message":"{ station-identity }"}),
                ),
                (
                    PORT,
                    ResourceKind::Message,
                    "station-identity",
                    json!({"content": "{ $node-key } { $node-name } { $allstarlink-node-number }"}),
                ),
            ],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    assert_eq!(
        runtime.queue_alarm_message(PORT, "door-open", crate::site::AlarmEvent::Trip),
        Ok(true)
    );
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = rx.acquire_pair(&mut tx).unwrap();
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut [0.0; 12001]);
    runtime.prepare_messages(clock());
    assert_eq!(
        *messages.lock().unwrap(),
        ["\u{2066}1,0,0,0\u{2069} \u{2066}Control room\u{2069} \u{2066}9,8,7,6,5\u{2069}"]
    );
    let trip = crate::site::AlarmEvent::Trip;
    for _ in 0..3 {
        assert_eq!(
            runtime.queue_alarm_message(PORT, "door-open", trip),
            Ok(true)
        );
    }
    assert_eq!(
        runtime.queue_alarm_message(PORT, "door-open", trip),
        Ok(false)
    );
    assert_eq!(
        runtime.queue_alarm_message(PORT, "unknown", trip),
        Err(RuntimeError::Preparation)
    );
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut vec![0.0; 48_000]);
    assert_eq!(
        runtime.queue_alarm_message(PORT, "door-open", trip),
        Ok(true)
    );
    drop(generation);
    assert!(runtime.stop(1000));
}

#[test]
fn composition_runtime_ids_and_tails_keep_identification_with_unavailable_meter() {
    use crate::site::{Observation, ReadingQuality, SiteObservations};
    for family in ["identifier", "tail"] {
        for valid in [true, false] {
            let messages = Arc::new(Mutex::new(Vec::new()));
            let log = Arc::new(Mutex::new(Vec::new()));
            let mut fields = json!({"content":"Repeater. { site-temperature } { site-time }"});
            let kind = if family == "identifier" {
                fields["timing"] = json!({"interval_ms":1});
                fields["regardless_of_activity"] = json!(true);
                ResourceKind::Identifier
            } else {
                ResourceKind::Tail
            };
            let document = station_fixture::configuration(
                &[(PORT, "radio")],
                &[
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
                        ResourceKind::Sensor,
                        "outdoor",
                        json!({"enabled":true,"source":{"type":"hwmon","device":"/sys/selected","channel":"temp1_input"}}),
                    ),
                    (
                        PORT,
                        ResourceKind::Message,
                        "site-temperature",
                        json!({"bindings":{"temperature":"sensor:outdoor"}}),
                    ),
                    (
                        PORT,
                        ResourceKind::Message,
                        "site-time",
                        json!({"bindings":{"time":"time"}}),
                    ),
                    (PORT, kind, "regular", fields),
                ],
            );
            let mut runtime = station_fixture::start(
                document,
                &CapturingMedia(messages.clone()),
                adapter,
                |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
                clock(),
            )
            .unwrap();
            let readings = SiteObservations {
                sensors: [(
                    "outdoor".into(),
                    Observation {
                        value: Some(12.5),
                        observed_at_ms: Some(1000),
                        quality: if valid {
                            ReadingQuality::Valid
                        } else {
                            ReadingQuality::Fault
                        },
                    },
                )]
                .into(),
                ..Default::default()
            };
            runtime
                .node(PORT)
                .unwrap()
                .site()
                .advance(1000, &readings, &Default::default());
            let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
            let mut generation = rx.acquire_pair(&mut tx).unwrap();
            generation.transmit().controller.process_audio(
                family == "tail",
                false,
                &[],
                &mut [0.0; 960],
            );
            generation
                .transmit()
                .controller
                .process_audio(false, false, &[], &mut [0.0; 960]);
            runtime.prepare_messages(RuntimeClock {
                now_ms: 1000,
                ..clock()
            });
            let reading = if valid {
                "Temperature is 12.5."
            } else {
                "outdoor is unavailable."
            };
            assert_eq!(
                *messages.lock().unwrap(),
                [
                    "Repeater.",
                    reading,
                    "The time is \u{2067}nine\u{2063}oh\u{2063}seven\u{2063}AM\u{2069}."
                ],
                "{family} valid={valid}"
            );
            drop(generation);
            assert!(runtime.stop(1000));
        }
    }
}

#[test]
fn composition_runtime_tail_resolves_only_at_each_release_attempt() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[
                (
                    PORT,
                    ResourceKind::TxSignaling,
                    "",
                    json!({"ptt": {"timing": {"hang_ms": 0}}}),
                ),
                (
                    PORT,
                    ResourceKind::RxSignaling,
                    "",
                    json!({"timing": {"kerchunk_max_ms": 0}}),
                ),
                (
                    PORT,
                    ResourceKind::Tail,
                    "time",
                    json!({"content": "{ time }"}),
                ),
                (
                    PORT,
                    ResourceKind::Message,
                    "time",
                    json!({"content": "{ site-time }", "bindings": {"time": "time"}}),
                ),
            ],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    assert!(messages.lock().unwrap().is_empty());
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = rx.acquire_pair(&mut tx).unwrap();
    let mut audio = [0.0; 960];
    for minute in [7, 8] {
        generation
            .transmit()
            .controller
            .process_audio(true, false, &[], &mut audio);
        generation
            .transmit()
            .controller
            .process_audio(false, false, &[], &mut audio);
        let mut now = clock();
        now.civil = Some((
            CivilTime::new(2026, 9, 15, Weekday::Tuesday, 9, minute).unwrap(),
            0,
        ));
        runtime.prepare_messages(now);
        for _ in 0..22 {
            generation
                .transmit()
                .controller
                .process_audio(false, false, &[], &mut audio);
        }
    }
    assert_eq!(
        *messages.lock().unwrap(),
        [
            "The time is \u{2067}nine\u{2063}oh\u{2063}seven\u{2063}AM\u{2069}.",
            "The time is \u{2067}nine\u{2063}oh\u{2063}eight\u{2063}AM\u{2069}."
        ]
    );
    drop(generation);
    assert!(runtime.stop(0));
}

#[test]
fn composition_runtime_recurring_id_resolves_at_each_attempt() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(&[(PORT,"1000")], &[(PORT, ResourceKind::Identifier, "regular", json!({"timing": {"interval_ms": 1}, "regardless_of_activity": true, "content": "{ time }"})), (PORT, ResourceKind::Message, "time", json!({"content": "{ site-time }", "bindings": {"time": "time"}}))]),
        &CapturingMedia(messages.clone()), adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>), clock(),
    ).unwrap();
    assert!(messages.lock().unwrap().is_empty());
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = rx.acquire_pair(&mut tx).unwrap();
    let mut audio = [0.0; 960];
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut audio);
    assert!(audio.iter().all(|value| *value == 0.0));
    runtime.prepare_messages(clock());
    assert_eq!(
        *messages.lock().unwrap(),
        ["The time is \u{2067}nine\u{2063}oh\u{2063}seven\u{2063}AM\u{2069}."]
    );
    for _ in 0..22 {
        generation
            .transmit()
            .controller
            .process_audio(false, false, &[], &mut audio);
    }
    let mut later = clock();
    later.civil = Some((
        CivilTime::new(2026, 9, 15, Weekday::Tuesday, 9, 8).unwrap(),
        0,
    ));
    runtime.prepare_messages(later);
    assert_eq!(
        *messages.lock().unwrap(),
        [
            "The time is \u{2067}nine\u{2063}oh\u{2063}seven\u{2063}AM\u{2069}.",
            "The time is \u{2067}nine\u{2063}oh\u{2063}eight\u{2063}AM\u{2069}."
        ]
    );
    drop(generation);
    assert!(runtime.stop(0));
}

#[test]
fn composition_runtime_command_waits_for_source_unkey_and_uses_configured_audience() {
    use crate::link::{PeerIdentity, PeerSignals};

    let messages = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Message,
                "time",
                json!({
                    "content": "{ site-time } from { $protocol }",
                    "bindings": {"time": "time", "protocol": "event.peer.protocol"},
                    "dtmf_id": "1"
                }),
            )],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let remote = "3002000";
    runtime.incoming(PORT, remote, true).unwrap();
    let peer = PeerSignals::new();
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .attach_ingress(
            PeerIdentity::from_operator(remote).unwrap(),
            peer.reply_target(),
        )
        .unwrap();
    peer.set_radio_keyed(true);
    runtime
        .queue_message(PORT, "1", Some(peer.reply_target()))
        .unwrap();
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = rx.acquire_pair(&mut tx).unwrap();
    let mut audio = [0.0; 960];
    let mut parrot = [0.0; 960];
    let mut parrot_active = false;
    let mut replies = [crate::controller::PeerReplySample::default(); 960];
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut audio);
    runtime.prepare_messages(clock());
    assert!(messages.lock().unwrap().is_empty());
    peer.set_radio_keyed(false);
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut audio);
    runtime.prepare_messages(clock());
    let rendered = messages.lock().unwrap().join(" ");
    assert!(rendered.contains("nine\u{2063}oh\u{2063}seven\u{2063}AM"));
    assert!(rendered.contains("echolink"));
    generation.transmit().controller.process_audio_with_parrot(
        false,
        false,
        false,
        &[],
        &mut audio,
        crate::controller::ParrotOutput {
            branches: None,
            samples: &mut parrot,
            active: &mut parrot_active,
            replies: Some(&mut replies),
            regeneration: None,
            local_media: Default::default(),
        },
    );
    assert!(audio.contains(&0.25));
    assert!(replies.iter().all(|sample| sample.sample == 0.0));
    let other = PeerSignals::new();
    peer.end();
    runtime.node(PORT).unwrap().links().ended(remote);
    runtime.peer_detached(PORT, remote, 0);
    assert_eq!(
        runtime.queue_message(PORT, "1", Some(peer.reply_target())),
        Err(RuntimeError::Rejected)
    );
    assert!(
        runtime
            .queue_message(PORT, "1", Some(other.reply_target()))
            .is_ok()
    );
    drop(generation);
    assert!(runtime.stop(0));
}

#[test]
fn composition_runtime_full_queue_retries_after_adapter_replacement() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Message,
                "time",
                json!({"content": "{ site-time }", "bindings": {"time": "time"}, "dtmf_id": "1"}),
            )],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let peer = crate::link::PeerSignals::new();
    peer.set_radio_keyed(true);
    for _ in 0..4 {
        runtime
            .queue_message(PORT, "1", Some(peer.reply_target()))
            .unwrap();
    }
    assert_eq!(
        runtime.queue_message(PORT, "1", None),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(
        runtime.queue_message(PORT, "2", None),
        Err(RuntimeError::Rejected)
    );
    runtime.prepare_messages(clock());
    assert!(messages.lock().unwrap().is_empty());
    let settings = runtime.settings(PORT).unwrap().clone();
    assert_eq!(
        runtime.replace_adapter(PORT, adapter("1000", &settings).unwrap(), 1001),
        Ok(2)
    );
    assert!(runtime.detached(PORT, 1));
    runtime.reclaim();
    peer.end();
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = rx.acquire_pair(&mut tx).unwrap();
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut [0.0; 12001]);
    runtime.prepare_messages(clock());
    runtime.queue_message(PORT, "1", None).unwrap();
    generation
        .transmit()
        .controller
        .process_audio(false, false, &[], &mut [0.0]);
    let mut later = clock();
    later.civil = Some((
        CivilTime::new(2026, 9, 15, Weekday::Tuesday, 9, 8).unwrap(),
        0,
    ));
    runtime.prepare_messages(later);
    assert_eq!(
        *messages.lock().unwrap(),
        ["The time is \u{2067}nine\u{2063}oh\u{2063}eight\u{2063}AM\u{2069}."]
    );
    drop(generation);
    assert!(runtime.stop(1002));
}

/// Complete a registered digit sequence through the same collector and dispatch owner as production.
fn enter_mapping(
    runtime: &mut Runtime,
    local: &str,
    peer: Option<&crate::link::PeerReply>,
    digits: &str,
    now_ms: u64,
) -> Result<links::LinkEffect, RuntimeError> {
    let mut result = None;
    for digit in digits.chars() {
        let outcome = match peer {
            Some(reply) => runtime.node(local).unwrap().links().peer_digit(
                "2000",
                digit,
                now_ms,
                reply.clone(),
            ),
            None => runtime.digit(local, super::dtmf::DigitEvent::Digit { digit, now_ms }),
        };
        if let Some(super::dtmf::DigitOutcome::Mapped(input)) = outcome {
            assert!(result.is_none());
            result =
                Some(runtime.dispatch_mapping(local, input, RuntimeClock { now_ms, ..clock() }));
        }
    }
    result.expect("one completed registered command")
}

#[test]
fn pad_test_queues_one_local_stream_after_unkey() {
    use crate::runtime::dtmf::{DigitEvent, DigitOutcome, PadTestResult};
    let messages = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*82", 1),
        Ok(links::LinkEffect::None)
    ));
    for digit in "*#ABCD".chars() {
        assert!(
            runtime
                .digit(PORT, DigitEvent::Digit { digit, now_ms: 1 })
                .is_none()
        );
    }
    assert!(messages.lock().unwrap().is_empty());
    let Some(DigitOutcome::PadTest(report)) = runtime.digit(PORT, DigitEvent::Unkey { now_ms: 2 })
    else {
        panic!("pad result")
    };
    runtime.queue_pad_test(PORT, &report).unwrap();
    assert_eq!(*messages.lock().unwrap(), ["star, pound, A, B, C, D"]);
    assert!(
        runtime
            .digit(PORT, DigitEvent::Unkey { now_ms: 3 })
            .is_none()
    );
    for _ in 0..3 {
        runtime.queue_pad_test(PORT, &report).unwrap();
    }
    assert_eq!(
        runtime.queue_pad_test(PORT, &report),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(
        runtime.queue_pad_test("missing", &report),
        Err(RuntimeError::MissingNode)
    );
    assert_eq!(
        runtime.queue_pad_test(
            PORT,
            &PadTestResult {
                digits: "invalid".into(),
                overflowed: false
            }
        ),
        Err(RuntimeError::Preparation)
    );
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut generation = rx.acquire_pair(&mut tx).unwrap();
    let mut audio = [0.0; 960];
    for _ in 0..15 {
        generation
            .transmit()
            .controller
            .process_audio(true, false, &[], &mut audio);
        assert!(audio.iter().all(|sample| *sample == 0.0));
    }
    // 640 ms of courtesy delay at 20 ms per callback. No speech during the wait.
    let controller = &mut generation.transmit().controller;
    for _ in 0..32 {
        controller.process_audio(false, false, &[], &mut audio);
        assert!(audio.iter().all(|sample| *sample == 0.0));
    }
    controller.process_audio(false, false, &[], &mut audio);
    assert!(audio.iter().any(|sample| *sample != 0.0));
    drop(generation);
    assert!(runtime.stop(0));
}
impl NativeFilePreparer for CapturingMedia {
    fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}
impl NativeSpeechPreparer for CapturingMedia {
    fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}
impl NativeMediaPreparer for CapturingMedia {
    fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
        Ok(Box::new(TestStation(Some(self.0.clone()))))
    }
}
struct Device(Arc<Mutex<Vec<String>>>);
impl DeviceHandoff for Device {
    fn quiesce(&mut self) -> bool {
        self.0.lock().unwrap().push("quiesce".into());
        true
    }
    fn close(&mut self) {
        self.0.lock().unwrap().push("close".into());
    }
    fn open(&mut self, settings: &GenerationSettings) -> bool {
        self.0.lock().unwrap().push(settings.device.clone());
        settings.device != "fail"
    }
}
fn clock() -> RuntimeClock {
    RuntimeClock {
        now_ms: 1000,
        wall_seconds: 100,
        wall_subsecond_ms: 0,
        civil: Some((
            CivilTime::new(2026, 9, 15, Weekday::Tuesday, 9, 7).unwrap(),
            0,
        )),
    }
}
fn adapter(_: &str, _: &ResolvedNodeSettings) -> Result<PreparedAdapter<()>, RuntimeError> {
    Ok(PreparedAdapter {
        remote_commands: None,
        state: (),
        control: (),
        receive_maximum: 960,
        transmit_maximum: 960,
    })
}

#[test]
fn registered_radio_mapping_uses_shared_owner_and_rejects_collisions_before_device_acquisition() {
    use crate::{
        remote_base_command::{RemoteCommand, RemoteCommandConfiguration, RemoteDtmfAccess},
        runtime::dtmf::{DigitEvent, DigitOutcome},
    };
    for key in ["*651", "*6651"] {
        let config = station_fixture::configuration(
            &[(PORT, "radio")],
            &[(
                PORT,
                ResourceKind::Command,
                "",
                json!({"mappings":{"radio_status_51":{"command":key,"protected":false,"action":"radio","operation":"status","detail":"long"}}}),
            )],
        );
        let mut runtime = station_fixture::start(
            config,
            &Media,
            |n, s| {
                let mut adapter = adapter(n, s)?;
                adapter.remote_commands = Some(RemoteCommandConfiguration {
                    prefix: "65".into(),
                    access: RemoteDtmfAccess::Open,
                });
                Ok(adapter)
            },
            |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
            clock(),
        )
        .unwrap();
        let mut mapped = None;
        for digit in key.chars().chain(['#']) {
            mapped = runtime.digit(
                PORT,
                DigitEvent::Digit {
                    digit,
                    now_ms: 1000,
                },
            );
        }
        let Some(DigitOutcome::Mapped(input)) = mapped else {
            panic!("complete radio mapping")
        };
        let links::LinkEffect::RemoteBase(op) =
            runtime.dispatch_mapping(PORT, input, clock()).unwrap()
        else {
            panic!("radio owner")
        };
        assert_eq!(op.remote, Some(RemoteCommand::Status { long: true }));
        assert!(runtime.stop(1002));
    }
    let log = Arc::new(Mutex::new(Vec::new()));
    let duplicate = crate::capture::Fixture::new(
        &[(PORT, "radio")],
        &[(
            PORT,
            ResourceKind::Command,
            "",
            json!({"mappings":{
                "radio_status_51":{"command":"*70","protected":false,"action":"radio","operation":"status","detail":"long"}
            }}),
        )],
    );
    assert!(matches!(
        duplicate.candidate().command_language(
            crate::config::resources::candidate::ResourceScope::Port(PORT.parse().unwrap())
        ),
        Err(crate::command_language::LanguageError::CodeCollision)
    ));
    let bad = |name: &str, settings: &ResolvedNodeSettings| {
        let mut prepared = adapter(name, settings)?;
        prepared.remote_commands = Some(RemoteCommandConfiguration {
            prefix: "#".into(),
            access: RemoteDtmfAccess::Open,
        });
        Ok(prepared)
    };
    assert!(
        station_fixture::start(
            station_fixture::single_port(true),
            &Media,
            bad,
            |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
            clock()
        )
        .is_err()
    );
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn remote_completions_renew_only_the_requesting_peer_and_compose_its_reply() {
    use crate::remote_base_command::{RemoteCommand, RemoteDtmfAccess, RemoteReplyPart};
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};

    let digest = Argon2::default()
        .hash_password(b"1234", &SaltString::from_b64("c29tZXNhbHQ").unwrap())
        .unwrap()
        .to_string();
    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "radio")],
            &[(
                PORT,
                ResourceKind::Echolink,
                "",
                json!({"telemetry":"demand"}),
            )],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    runtime.incoming(PORT, "2000", true).unwrap();
    let reply = crate::link::PeerSignals::new().reply_target();
    let links = runtime.node(PORT).unwrap().links();
    links.configure_admin(&digest, &digest, 100);
    links
        .configure_radio_owner(Some(
            &crate::remote_base_command::RemoteCommandConfiguration {
                prefix: "6".into(),
                access: RemoteDtmfAccess::Locked,
            },
        ))
        .unwrap();
    links
        .attach_ingress(
            crate::link::PeerIdentity::from_operator("2000").unwrap(),
            reply.clone(),
        )
        .unwrap();
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, Some(&reply), "*8001234#", 1001),
        Ok(links::LinkEffect::None)
    ));
    let links::LinkEffect::RemoteBase(operation) =
        enter_mapping(&mut runtime, PORT, Some(&reply), "*661#", 1002).unwrap()
    else {
        panic!("authorized remote request")
    };
    let revision = runtime.revision();
    assert!(runtime.remote_command_authorized(PORT, revision, &operation, 1003));
    assert!(!runtime.remote_command_authorized(PORT, revision + 1, &operation, 1003));
    assert!(!runtime.remote_command_authorized("missing", revision, &operation, 1003));
    runtime.complete_remote_command("missing", &operation, 1050);
    runtime.complete_remote_command(PORT, &operation, 1050);
    assert!(runtime.remote_command_authorized(PORT, revision, &operation, 1149));
    let mut query = operation.clone();
    query.remote = Some(RemoteCommand::Status { long: true });
    runtime.complete_remote_command(PORT, &query, 1149);
    assert!(!runtime.remote_command_authorized(PORT, revision, &operation, 1150));
    let parts = [
        RemoteReplyPart {
            id: "remote-applied",
            arguments: Default::default(),
        },
        RemoteReplyPart {
            id: "remote-applied",
            arguments: Default::default(),
        },
    ];
    runtime
        .queue_remote_reply(PORT, &parts, Some(reply.clone()), 1151)
        .unwrap();
    assert_eq!(
        messages.lock().unwrap().last().map(String::as_str),
        Some("Remote radio command completed. Remote radio command completed.")
    );
    assert!(runtime.echo_telemetry_allows(PORT, &reply, 1151));
    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", 1152);
    assert!(runtime.stop(1152));
    assert!(!runtime.remote_command_authorized(PORT, revision, &query, 1153));
}

struct SnapshotDevice {
    node: String,
    snapshots: Arc<Mutex<Vec<(String, u64)>>>,
}
impl DeviceHandoff for SnapshotDevice {
    fn quiesce(&mut self) -> bool {
        true
    }
    fn close(&mut self) {}
    fn open(&mut self, settings: &GenerationSettings) -> bool {
        self.snapshots
            .lock()
            .unwrap()
            .push((self.node.clone(), settings.status_snapshot_interval_ms));
        true
    }
}

#[test]
fn runtime_passes_resolved_snapshot_interval_to_each_device_generation() {
    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000"), (SECOND, "2000")],
            &[
                (
                    SITE,
                    ResourceKind::Radio,
                    "",
                    json!({"timing": {"status_snapshot_interval_ms": 80}}),
                ),
                (
                    SECOND,
                    ResourceKind::Radio,
                    "",
                    json!({"timing": {"status_snapshot_interval_ms": 25}}),
                ),
            ],
        ),
        &Media,
        adapter,
        |name, _| {
            Ok(Box::new(SnapshotDevice {
                node: name.to_owned(),
                snapshots: snapshots.clone(),
            }) as Box<dyn DeviceHandoff>)
        },
        clock(),
    )
    .unwrap();

    assert_eq!(
        *snapshots.lock().unwrap(),
        vec![(PORT.to_owned(), 80), (SECOND.to_owned(), 25)]
    );
    assert!(runtime.stop(0));
}

#[test]
fn reload_waits_for_activation_and_restores_old_generation_after_a_delayed_failure() {
    let mut devices = station_fixture::DevicePlans::default();
    struct OpeningDevice {
        current: String,
        ready: Arc<AtomicUsize>,
        release: Arc<AtomicBool>,
        log: Arc<Mutex<Vec<String>>>,
    }
    impl DeviceHandoff for OpeningDevice {
        fn quiesce(&mut self) -> bool {
            self.current != "second" || self.release.load(Ordering::Acquire)
        }
        fn close(&mut self) {
            self.log
                .lock()
                .unwrap()
                .push(format!("close:{}", self.current));
        }
        fn open(&mut self, settings: &GenerationSettings) -> bool {
            self.current.clone_from(&settings.device);
            self.log
                .lock()
                .unwrap()
                .push(format!("open:{}", self.current));
            true
        }
        fn activation_ready(&mut self) -> Result<bool, RuntimeError> {
            if self.current != "second" {
                return Ok(true);
            }
            match self.ready.load(Ordering::Acquire) {
                0 => Ok(false),
                1 => Ok(true),
                _ => Err(RuntimeError::Device),
            }
        }
    }
    for (success, abandon_pending) in [
        (None, false),
        (None, true),
        (Some(false), false),
        (Some(true), false),
    ] {
        let media = FenceMedia::default();
        let ready = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(AtomicBool::new(false));
        let log = Arc::new(Mutex::new(Vec::new()));
        let device = |_: &str, _: &ResolvedNodeSettings| {
            Ok(Box::new(OpeningDevice {
                current: String::new(),
                ready: ready.clone(),
                release: release.clone(),
                log: log.clone(),
            }) as Box<dyn DeviceHandoff>)
        };
        let initial = station_fixture::configuration(
            &[(PORT, "1000"), (SECOND, "2000")],
            &[
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "first"}}),
                ),
                (
                    SECOND,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "other"}}),
                ),
            ],
        );
        let mut runtime = devices
            .start(initial, &media, adapter, device, clock())
            .unwrap();
        let revision = runtime.revision();
        let incumbent = media.latest_for(PORT);
        assert!(incumbent.admits_new_work());
        let port = PORT.parse().unwrap();
        let selected_scope = &runtime.modular_configuration().unwrap().scopes
            [&crate::config::resources::candidate::ResourceScope::Port(port)];
        assert_eq!(incumbent.port(), port);
        assert!(std::ptr::eq(
            incumbent.messages(),
            selected_scope.messages.as_ref()
        ));

        let candidate = station_fixture::configuration(
            &[(PORT, "1000"), (SECOND, "2000")],
            &[
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "second"}}),
                ),
                (
                    SECOND,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "other"}}),
                ),
            ],
        );
        devices
            .reload(&mut runtime, candidate, &media, adapter, device, clock())
            .unwrap();
        assert!(runtime.reload_pending());
        let staged = media.latest_for(PORT);
        assert_eq!(staged.generation(), incumbent.generation() + 1);
        assert!(!staged.admits_new_work());
        assert!(incumbent.admits_new_work());
        assert_eq!(
            devices.reload(
                &mut runtime,
                station_fixture::single_port(true),
                &media,
                adapter,
                device,
                clock(),
            ),
            Err(RuntimeError::Busy),
            "a pending handoff cannot be replaced by another reload"
        );
        assert_eq!(runtime.revision(), revision);
        assert_eq!(runtime.poll_reload(clock()), Ok(false));
        assert_eq!(
            station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
            "first"
        );
        // An unrelated active node keeps its control/link path during this wait.
        runtime.tick_links(clock());
        assert!(runtime.node(SECOND).unwrap().status(0).active.is_some());
        let Some(success) = success else {
            assert!(!runtime.stop(0));
            assert!(runtime.reload_pending());
            if abandon_pending {
                let retained_owners = Arc::strong_count(&ready);
                drop(runtime);
                assert_eq!(Arc::strong_count(&ready), retained_owners);
                assert!(
                    !log.lock()
                        .unwrap()
                        .iter()
                        .any(|entry| entry == "close:second"),
                    "dropping a runtime cannot close an unquiesced replacement"
                );
                continue;
            }
            release.store(true, Ordering::Release);
            assert!(runtime.stop(0));
            assert!(!runtime.reload_pending());
            continue;
        };
        ready.store(if success { 1 } else { 2 }, Ordering::Release);
        if success {
            assert_eq!(runtime.poll_reload(clock()), Ok(true));
            assert_eq!(runtime.revision(), revision + 1);
            assert!(!incumbent.admits_new_work());
            incumbent.select(); // An old callback cannot revive the revoked owner.
            assert!(!incumbent.admits_new_work());
            assert!(staged.admits_new_work());

            assert_eq!(
                station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
                "second"
            );
        } else {
            assert_eq!(
                runtime.poll_reload(clock()),
                Ok(false),
                "retain replacement until safe to close"
            );
            assert!(runtime.reload_pending());
            release.store(true, Ordering::Release);
            assert_eq!(runtime.poll_reload(clock()), Err(RuntimeError::Device));
            assert_eq!(runtime.revision(), revision);
            assert!(
                incumbent.admits_new_work(),
                "failed commit kept its incumbent"
            );
            assert!(
                !staged.admits_new_work(),
                "failed candidate never became selected"
            );
            assert_eq!(
                station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
                "first"
            );
            assert!(
                log.lock()
                    .unwrap()
                    .ends_with(&["close:second".into(), "open:first".into()])
            );
        }
        release.store(true, Ordering::Release);
        assert!(!runtime.reload_pending());
        assert!(runtime.stop(0));
    }
}

#[test]
fn changed_radio_settings_reopen_the_device_during_configuration_reload() {
    let mut devices = station_fixture::DevicePlans::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut fallback = Device(log.clone());
    assert_eq!(fallback.finish_update(false), Ok(()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let mut runtime = devices
        .start(
            station_fixture::single_port(true),
            &Media,
            adapter,
            device,
            clock(),
        )
        .unwrap();
    log.lock().unwrap().clear();

    devices
        .reload(
            &mut runtime,
            station_fixture::configuration(
                &[(PORT, "1000")],
                &[(
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"gpio": {"wiring_profile": "nhrc"}}),
                )],
            ),
            &Media,
            adapter,
            device,
            clock(),
        )
        .unwrap();

    let events = log.lock().unwrap().clone();
    assert_eq!(events, ["quiesce", "close", "1000"]);
    assert_eq!(
        runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(PORT.parse().unwrap())
            .unwrap()
            .interface
            .gpio
            .wiring_profile,
        crate::config::resources::profiles::radio::WiringProfile::Nhrc
    );
    assert!(runtime.stop(0));
}

#[test]
fn reload_retains_new_leases_until_reverse_order_cleanup_is_safe() {
    let mut devices = station_fixture::DevicePlans::default();
    struct StagedDevice {
        channel: String,
        release: Arc<AtomicBool>,
        log: Arc<Mutex<Vec<String>>>,
    }
    impl DeviceHandoff for StagedDevice {
        fn quiesce(&mut self) -> bool {
            self.channel != "fail" || self.release.load(Ordering::Acquire)
        }
        fn close(&mut self) {
            self.log.lock().unwrap().push(self.channel.clone());
        }
        fn open(&mut self, settings: &GenerationSettings) -> bool {
            self.channel.clone_from(&settings.device);
            self.channel != "fail"
        }
        fn activation_ready(&mut self) -> Result<bool, RuntimeError> {
            Ok(self.channel != "pending")
        }
    }
    let release = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(StagedDevice {
            channel: String::new(),
            release: release.clone(),
            log: log.clone(),
        }) as Box<dyn DeviceHandoff>)
    };
    let initial = station_fixture::single_port(true);
    let mut runtime = devices
        .start(initial.clone(), &Media, adapter, device, clock())
        .unwrap();
    devices
        .reload(
            &mut runtime,
            station_fixture::configuration(
                &[(PORT, "1000"), (SECOND, "2000"), (THIRD, "3000")],
                &[
                    (
                        SECOND,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "pending"}}),
                    ),
                    (
                        THIRD,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "fail"}}),
                    ),
                ],
            ),
            &Media,
            adapter,
            device,
            clock(),
        )
        .unwrap();
    assert!(runtime.reload_pending());
    assert!(Arc::ptr_eq(
        runtime.modular_configuration().unwrap(),
        &initial
    ));
    assert_eq!(runtime.revision(), 1);
    assert!(log.lock().unwrap().is_empty());
    assert!(runtime.node(PORT).unwrap().status(0).active.is_some());
    release.store(true, Ordering::Release);
    assert_eq!(runtime.poll_reload(clock()), Err(RuntimeError::Device));
    assert_eq!(*log.lock().unwrap(), ["fail", "pending"]);
    assert!(!runtime.reload_pending());
    assert!(runtime.stop(0));
}

#[test]
fn reload_waits_for_restored_readiness_and_retains_failed_restoration_until_safe() {
    let mut devices = station_fixture::DevicePlans::default();
    struct RestoringDevice {
        channel: String,
        opens: usize,
        failed: bool,
        ready: Arc<AtomicUsize>,
        release: Arc<AtomicBool>,
    }
    impl DeviceHandoff for RestoringDevice {
        fn quiesce(&mut self) -> bool {
            !self.failed || self.release.load(Ordering::Acquire)
        }
        fn close(&mut self) {}
        fn open(&mut self, settings: &GenerationSettings) -> bool {
            self.channel.clone_from(&settings.device);
            self.opens += 1;
            self.channel != "fail"
        }
        fn activation_ready(&mut self) -> Result<bool, RuntimeError> {
            if self.opens == 1 {
                return Ok(true);
            }
            match self.ready.load(Ordering::Acquire) {
                0 => Ok(false),
                1 => Ok(true),
                _ => {
                    self.failed = true;
                    Err(RuntimeError::Device)
                }
            }
        }
    }
    for success in [true, false] {
        let ready = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(AtomicBool::new(false));
        let device = |_: &str, _: &ResolvedNodeSettings| {
            Ok(Box::new(RestoringDevice {
                channel: String::new(),
                opens: 0,
                failed: false,
                ready: ready.clone(),
                release: release.clone(),
            }) as Box<dyn DeviceHandoff>)
        };
        let spoken = Arc::new(Mutex::new(Vec::new()));
        let media = CapturingMedia(spoken.clone());
        let initial = station_fixture::configuration(
            &[(PORT, "1000")],
            &[
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier":"old"}}),
                ),
                (
                    PORT,
                    ResourceKind::Macro,
                    "announce",
                    json!({"actions":[{"action":"message","message":"Station roll call.","destination":"local"}]}),
                ),
                (
                    PORT,
                    ResourceKind::Event,
                    "roll-call",
                    json!({"start":{"at":"every day at 0:02 in UTC","macro":"announce"}}),
                ),
            ],
        );
        let mut runtime = devices
            .start(initial.clone(), &media, adapter, device, clock())
            .unwrap();
        let (mut rx, _tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        devices
            .reload(
                &mut runtime,
                station_fixture::configuration(
                    &[(PORT, "1000")],
                    &[(
                        PORT,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "fail"}}),
                    )],
                ),
                &Media,
                adapter,
                device,
                clock(),
            )
            .unwrap();
        assert!(runtime.reload_pending());
        assert!(rx.acquire().is_none());
        assert!(
            runtime.node(PORT).unwrap().work().is_none(),
            "restoration admitted incumbent work before physical readiness"
        );
        assert!(Arc::ptr_eq(
            runtime.modular_configuration().unwrap(),
            &initial
        ));
        ready.store(if success { 1 } else { 2 }, Ordering::Release);
        if !success {
            assert_eq!(runtime.poll_reload(clock()), Ok(false));
            assert!(runtime.reload_pending());
            assert!(rx.acquire().is_none());
            // The discarded device's external dispatcher still owns its generation.
            assert!(runtime.adapter_control_mut(PORT, 1).is_some());
            release.store(true, Ordering::Release);
        }
        assert_eq!(
            runtime.poll_reload(clock()),
            Err(if success {
                RuntimeError::Device
            } else {
                RuntimeError::Restore
            })
        );
        assert_eq!(runtime.revision(), 1);
        assert!(Arc::ptr_eq(
            runtime.modular_configuration().unwrap(),
            &initial
        ));
        assert_eq!(rx.acquire().is_some(), success);
        assert_eq!(
            runtime.node(PORT).unwrap().work().map(|permit| permit.id()),
            success.then_some(1)
        );
        let due = event_clock(120);
        let forecast = runtime.forecast_clock_speech(due);
        assert_eq!(
            forecast
                .iter()
                .filter(|source| source.text == "Station roll call.")
                .count(),
            usize::from(success)
        );
        assert!(spoken.lock().unwrap().is_empty());
        let step = runtime.advance_commands(PORT, due).unwrap();
        if success {
            let Some((links::LinkEffect::None, receipt)) = step else {
                panic!("the restored owner must run the scheduled announcement");
            };
            receipt.settle(true);
            assert!(runtime.advance_commands(PORT, due).unwrap().is_none());
            assert_eq!(*spoken.lock().unwrap(), ["Station roll call."]);
        } else {
            assert!(step.is_none());
            assert!(spoken.lock().unwrap().is_empty());
            assert_eq!(
                devices.reload(&mut runtime, initial.clone(), &media, adapter, device, due),
                Err(RuntimeError::Busy)
            );
        }
        runtime.detached(PORT, 1);
        assert!(runtime.stop(0));
    }
}

#[test]
fn reload_waits_for_a_callback_acquired_during_device_quiescence() {
    use std::sync::Barrier;
    struct RacingDevice {
        armed: Arc<AtomicBool>,
        enter: Arc<Barrier>,
        acquired: Arc<Barrier>,
        closes: Arc<AtomicUsize>,
    }
    impl DeviceHandoff for RacingDevice {
        fn quiesce(&mut self) -> bool {
            if self.armed.swap(false, Ordering::AcqRel) {
                self.enter.wait();
                self.acquired.wait();
            }
            true
        }
        fn close(&mut self) {
            self.closes.fetch_add(1, Ordering::Relaxed);
        }
        fn open(&mut self, _: &GenerationSettings) -> bool {
            true
        }
    }
    let armed = Arc::new(AtomicBool::new(false));
    let enter = Arc::new(Barrier::new(2));
    let acquired = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let closes = Arc::new(AtomicUsize::new(0));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(RacingDevice {
            armed: armed.clone(),
            enter: enter.clone(),
            acquired: acquired.clone(),
            closes: closes.clone(),
        }) as Box<dyn DeviceHandoff>)
    };
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Interface,
                "",
                json!({"audio": {"device_identifier": "old"}}),
            )],
        ),
        &Media,
        adapter,
        device,
        clock(),
    )
    .unwrap();
    let (mut rx, _tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    armed.store(true, Ordering::Release);
    std::thread::scope(|scope| {
        let callback = scope.spawn(|| {
            enter.wait();
            let guard = rx.acquire().unwrap();
            acquired.wait();
            release.wait();
            drop(guard);
        });
        station_fixture::reload(
            &mut runtime,
            station_fixture::configuration(
                &[(PORT, "1000")],
                &[(
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "new"}}),
                )],
            ),
            &Media,
            adapter,
            device,
            clock(),
        )
        .unwrap();
        assert!(runtime.reload_pending());
        assert_eq!(closes.load(Ordering::Relaxed), 0);
        release.wait();
        callback.join().unwrap();
    });
    assert_eq!(runtime.poll_reload(clock()), Ok(true));
    assert_eq!(
        station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
        "new"
    );
    assert_eq!(closes.load(Ordering::Relaxed), 1);
    assert!(runtime.detached(PORT, 1));
    assert!(runtime.stop(0));
}

#[test]
fn supported_radio_updates_keep_the_device_and_rollback_if_a_later_open_fails() {
    let mut devices = station_fixture::DevicePlans::default();
    struct LiveDevice {
        name: String,
        log: Arc<Mutex<Vec<String>>>,
        failure: u8,
    }
    impl DeviceHandoff for LiveDevice {
        fn quiesce(&mut self) -> bool {
            self.log
                .lock()
                .unwrap()
                .push(format!("quiesce:{}", self.name));
            true
        }
        fn close(&mut self) {
            self.log
                .lock()
                .unwrap()
                .push(format!("close:{}", self.name));
        }
        fn open(&mut self, settings: &GenerationSettings) -> bool {
            self.log
                .lock()
                .unwrap()
                .push(format!("open:{}", settings.device));
            settings.device != "fail"
        }
        fn update(&mut self, settings: &GenerationSettings) -> Result<bool, RuntimeError> {
            self.log
                .lock()
                .unwrap()
                .push(format!("update:{}", settings.device));
            if self.failure >= 3 {
                Err(RuntimeError::Device)
            } else {
                Ok(true)
            }
        }
        fn finish_update(&mut self, commit: bool) -> Result<(), RuntimeError> {
            self.log
                .lock()
                .unwrap()
                .push(format!("finish:{}:{commit}", self.name));
            if self.name == "1000"
                && ((commit && self.failure == 2) || (!commit && self.failure == 4))
            {
                Err(RuntimeError::Restore)
            } else {
                Ok(())
            }
        }
    }
    for failure in 0..7 {
        let fail_later = failure == 1;
        let commit_failure = failure == 2;
        let log = Arc::new(Mutex::new(Vec::new()));
        let device = |name: &str, _: &ResolvedNodeSettings| {
            Ok(Box::new(LiveDevice {
                name: if name == PORT {
                    "1000".into()
                } else if name == SECOND {
                    "2000".into()
                } else if name == THIRD {
                    "3000".into()
                } else {
                    "4000".into()
                },
                log: log.clone(),
                failure,
            }) as Box<dyn DeviceHandoff>)
        };
        let configuration = |second: &str, gain: i32, fourth: bool| {
            let mut ports = vec![(PORT, "1000"), (SECOND, "2000"), (THIRD, "3000")];
            let mut resources = vec![
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"first","input_gain_db":gain}}),
                ),
                (
                    SECOND,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":second}}),
                ),
                (
                    THIRD,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"third"}}),
                ),
            ];
            if fourth {
                ports.push((FOURTH, "4000"));
                resources.push((
                    FOURTH,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"fourth"}}),
                ));
            }
            station_fixture::configuration(&ports, &resources)
        };
        let initial = configuration("second", 0, false);
        let candidate_bounds = std::cell::Cell::new(false);
        let runtime_adapter = |name: &str, settings: &ResolvedNodeSettings| {
            let mut prepared = adapter(name, settings)?;
            if candidate_bounds.get() && name == PORT {
                match failure {
                    5 => prepared.receive_maximum += 1,
                    6 => prepared.transmit_maximum += 1,
                    _ => {}
                }
            }
            Ok(prepared)
        };
        let mut runtime = devices
            .start(initial.clone(), &Media, runtime_adapter, device, clock())
            .unwrap();
        log.lock().unwrap().clear();
        let candidate = configuration(
            if fail_later {
                "fail"
            } else if commit_failure {
                "replacement"
            } else {
                "second"
            },
            -6,
            commit_failure,
        );
        candidate_bounds.set(true);
        let result = devices.reload(
            &mut runtime,
            candidate,
            &Media,
            runtime_adapter,
            device,
            clock(),
        );
        let changes = log.lock().unwrap().clone();
        assert_eq!(
            changes.iter().any(|value| value == "update:first"),
            failure < 5
        );
        if failure >= 5 {
            assert!(changes.contains(&"close:1000".to_owned()));
            assert!(changes.contains(&"open:first".to_owned()));
        }
        if !commit_failure && failure != 4 && failure < 5 {
            assert!(!changes.iter().any(|value| value == "quiesce:1000"
                || value == "close:1000"
                || value == "open:first"));
        }
        if matches!(failure, 3 | 4) {
            assert_eq!(
                result,
                Err(if failure == 4 {
                    RuntimeError::Restore
                } else {
                    RuntimeError::Device
                })
            );
            assert!(changes.contains(&"finish:1000:false".to_owned()));
            assert_eq!(changes.contains(&"close:1000".to_owned()), failure == 4);
            assert_eq!(runtime.revision(), 1);
            assert!(Arc::ptr_eq(
                runtime.modular_configuration().unwrap(),
                &initial
            ));
        } else if commit_failure {
            assert_eq!(result, Err(RuntimeError::Restore));
            for name in ["1000", "2000", "4000"] {
                assert!(
                    changes.contains(&format!("close:{name}")),
                    "{name}: {changes:?}"
                );
            }
            assert!(!changes.contains(&"close:3000".to_owned()));
            assert_eq!(runtime.revision(), 1);
        } else if fail_later {
            assert_eq!(result, Err(RuntimeError::Device));
            assert!(changes.iter().any(|value| value == "finish:1000:false"));
            assert_eq!(runtime.revision(), 1);
            assert!(Arc::ptr_eq(
                runtime.modular_configuration().unwrap(),
                &initial
            ));
        } else {
            assert_eq!(result, Ok(()));
            assert_eq!(runtime.revision(), 2);
        }
        assert!(runtime.stop(0));
    }
}

#[test]
fn admission_loss_discards_partial_commands_on_every_active_node() {
    use crate::runtime::dtmf::DigitEvent;
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000"), (SECOND, "2000")],
            &[
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "first"}}),
                ),
                (
                    SECOND,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "second"}}),
                ),
            ],
        ),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    for local in [PORT, SECOND] {
        for digit in ['*', '7'] {
            assert!(
                runtime
                    .digit(local, DigitEvent::Digit { digit, now_ms: 1 })
                    .is_none()
            );
        }
    }
    runtime.discard_digits();
    for local in [PORT, SECOND] {
        assert!(
            runtime
                .digit(
                    local,
                    DigitEvent::Digit {
                        digit: '0',
                        now_ms: 2
                    }
                )
                .is_none()
        );
        assert!(
            runtime
                .digit(local, DigitEvent::Unkey { now_ms: 2 })
                .is_none(),
            "discarded input must not become a command"
        );
        assert!(matches!(
            enter_mapping(&mut runtime, local, None, "*70#", 3)
                .map(links::LinkEffect::into_response),
            Ok((links::LinkEffect::Telemetry(LinkAction::Status, None), true))
        ));
    }
    assert!(runtime.stop(5));
    runtime.discard_digits();
}

#[test]
fn message_only_event_has_no_link_effect_and_unexposed_handoff_reclaims_automatically() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let mut runtime = station_fixture::start(
        scheduled_configuration(
            json!([{"action":"message","message":"Hello","destination":"local"}]),
            0,
        ),
        &Media,
        adapter,
        device,
        clock(),
    )
    .unwrap();
    assert!(runtime.next_link().is_none());
    let at = event_clock(120);
    let Some((links::LinkEffect::None, receipt)) = runtime.advance_commands(PORT, at).unwrap()
    else {
        panic!("standalone message")
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, at).unwrap().is_none());
    station_fixture::reload(
        &mut runtime,
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Interface,
                "",
                json!({"audio": {"device_identifier": "new"}}),
            )],
        ),
        &Media,
        adapter,
        device,
        event_clock(121),
    )
    .unwrap();
    assert_eq!(runtime.node(PORT).unwrap().status(0).retiring, None);
    assert_eq!(
        station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
        "new"
    );
    assert!(runtime.stop(0));
}

#[test]
fn retired_exposed_dispatcher_requires_detachment_even_when_current_was_never_exposed() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone()))),
        clock(),
    )
    .unwrap();
    assert!(runtime.adapter_control_mut(PORT, 1).is_some());
    let settings = runtime.settings(PORT).unwrap().clone();
    assert_eq!(
        runtime.replace_adapter(PORT, adapter(PORT, &settings).unwrap(), 1),
        Ok(2)
    );
    assert!(!runtime.stop(2));
    assert!(runtime.detached(PORT, 1));
    assert!(runtime.detached(PORT, 2));
    assert!(runtime.stop(3));
}

#[test]
fn repeated_detach_tracking_is_idempotent_and_unrelated_acknowledgments_preserve_it() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::PermanentGroup,
                "main",
                json!({"remote_node": ["3000"]}),
            )],
        ),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone()))),
        clock(),
    )
    .unwrap();
    assert!(matches!(
        runtime.authorize_incoming("missing", "2000", true),
        Err(RuntimeError::MissingNode)
    ));
    assert!(runtime.authorize_incoming(PORT, "2000", false).is_err());
    runtime.authorize_incoming(PORT, "2000", true).unwrap();
    for _ in 0..2 {
        runtime.incoming(PORT, "2000", true).unwrap();
        assert!(runtime.authorize_incoming(PORT, "2000", true).is_err());
        runtime
            .command(
                PORT,
                dtmf::DigitOperation::new(
                    crate::command::Command {
                        action: LinkAction::Disconnect,
                        node: "2000".into(),
                    },
                    None,
                ),
                clock(),
                true,
            )
            .unwrap();
    }
    assert!(runtime.next_link().is_none());
    runtime.peer_detached("other", "2000", 0);
    assert!(runtime.next_link().is_none());
    runtime.peer_detached(PORT, "2000", 0);
    assert!(runtime.next_link().is_some());
    assert!(runtime.stop(0));
}

#[test]
fn peer_set_publication_preserves_live_controller_and_does_not_force_past_a_hazard() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "radio"}}),
                ),
                (
                    PORT,
                    ResourceKind::Radio,
                    "",
                    json!({"duplex_mode": "full"}),
                ),
            ],
        ),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone()))),
        clock(),
    )
    .unwrap();
    let (mut receive, mut transmit) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut old = receive.acquire_pair(&mut transmit).unwrap();
    old.transmit()
        .controller
        .process_audio(true, false, &[], &mut [1.0; 960]);
    let activity = old.transmit().controller.activity();
    let prior = activity.last_sample();
    let settings = runtime.settings(PORT).unwrap().clone();
    assert_eq!(
        runtime.replace_adapter(PORT, adapter("1000", &settings).unwrap(), 1001),
        Err(RuntimeError::Busy)
    );
    assert_eq!(old.id(), 1);
    assert_eq!(activity.last_sample(), prior);
    drop(old);
    assert_eq!(
        runtime.replace_adapter(PORT, adapter("1000", &settings).unwrap(), 1002),
        Ok(2)
    );
    assert_eq!(runtime.revision(), 1);
    let mut next = receive.acquire_pair(&mut transmit).unwrap();
    assert_eq!(next.id(), 2);
    assert_eq!(next.transmit().controller.activity().last_sample(), prior);
    next.transmit()
        .controller
        .process_audio(true, false, &[], &mut [1.0; 960]);
    assert!(activity.last_sample() > prior);
    drop(next);
    assert_eq!(runtime.node(PORT).unwrap().status(1003).retiring, Some(1));
    assert_eq!(
        station_fixture::reload(
            &mut runtime,
            station_fixture::configuration(
                &[(PORT, "1000")],
                &[(
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "radio"}})
                )]
            ),
            &Media,
            adapter,
            |_, _| Ok(Box::new(Device(log.clone()))),
            clock()
        ),
        Err(RuntimeError::Busy)
    );
    runtime.reclaim();
    assert_eq!(runtime.node(PORT).unwrap().status(1003).retiring, Some(1));
    assert!(runtime.detached(PORT, 1));
    runtime.reclaim();
    assert_eq!(runtime.node(PORT).unwrap().status(1003).retiring, None);
    station_fixture::reload(
        &mut runtime,
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Interface,
                "",
                json!({"audio": {"device_identifier": "radio"}}),
            )],
        ),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone()))),
        clock(),
    )
    .unwrap();
    assert_eq!(receive.acquire_pair(&mut transmit).unwrap().id(), 3);
    runtime.detached(PORT, 2);
    assert!(runtime.stop(1004));
}

#[derive(Default)]
struct StreamingProbe {
    drops: AtomicUsize,
    registrations: AtomicUsize,
    deferrals: AtomicUsize,
    ready: AtomicBool,
}

struct ProbeStream(Arc<StreamingProbe>);
impl crate::audio::PcmStreamReader for ProbeStream {
    fn render(&mut self, output: &mut [f32]) -> crate::audio::PcmRead {
        if self.0.ready.load(Ordering::Acquire) {
            output[0] = 0.25;
            crate::audio::PcmRead::FinalSamples(1)
        } else {
            crate::audio::PcmRead::Pending
        }
    }

    fn defer_before_output(&mut self) -> bool {
        self.0.deferrals.fetch_add(1, Ordering::Relaxed);
        false
    }
}

struct StreamingStation(Arc<StreamingProbe>);
impl StationMediaSession for StreamingStation {
    fn register_program(
        &mut self,
        _: crate::media::MediaProgram,
        _: bool,
    ) -> Result<Box<dyn crate::audio::PcmStreamReader>, MediaError> {
        self.0.registrations.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(ProbeStream(Arc::clone(&self.0))))
    }

    fn start(&mut self) -> Result<(), MediaError> {
        Ok(())
    }
}
impl Drop for StreamingStation {
    fn drop(&mut self) {
        self.0.drops.fetch_add(1, Ordering::Relaxed);
    }
}

struct StreamingMedia(Arc<StreamingProbe>);
impl NativeFilePreparer for StreamingMedia {
    fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}
impl NativeSpeechPreparer for StreamingMedia {
    fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}
impl NativeMediaPreparer for StreamingMedia {
    fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
        Ok(Box::new(StreamingStation(Arc::clone(&self.0))))
    }
}

#[test]
fn adapter_replacement_keeps_stream_producer_with_live_controller() {
    let probe = Arc::new(StreamingProbe::default());
    let media = StreamingMedia(Arc::clone(&probe));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Courtesy,
                "link",
                json!({"input": "link", "speech": {"text": "Connected"}, "morse": {"text": "L"}}),
            )],
        ),
        &media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    assert_eq!(probe.drops.load(Ordering::Relaxed), 0);

    let settings = runtime.settings(PORT).unwrap().clone();
    assert_eq!(
        runtime.replace_adapter(PORT, adapter("1000", &settings).unwrap(), 1001),
        Ok(2)
    );

    assert!(runtime.detached(PORT, 1));
    runtime.reclaim();
    assert_eq!(probe.drops.load(Ordering::Relaxed), 0);
    // A clock reply still belongs to the active station after the old adapter is reclaimed.
    runtime
        .queue_status(PORT, LinkAction::Time, None, clock(), None)
        .unwrap();
    assert!(runtime.stop(1002));
    assert_eq!(probe.drops.load(Ordering::Relaxed), 1);
}

#[test]
fn phone_failure_feedback_waits_for_capacity_and_resumes_after_site_inhibit() {
    use crate::{controller::TelemetryPhase, site::SiteCommand};

    let probe = Arc::new(StreamingProbe::default());
    let media = StreamingMedia(Arc::clone(&probe));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &media,
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut render = |audio: &mut [f32]| {
        tx.acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], audio)
    };

    for remote in ["2000", "2001", "2002", "2003"] {
        runtime.queue_link_event(PORT, remote, true).unwrap();
    }
    let registrations = probe.registrations.load(Ordering::Relaxed);
    assert_eq!(
        runtime.queue_phone_dial_failure(PORT, 486, || true),
        Err(RuntimeError::Busy)
    );
    assert_eq!(probe.registrations.load(Ordering::Relaxed), registrations);

    probe.ready.store(true, Ordering::Release);
    let mut notices = [0.0; 12_032];
    render(&mut notices);
    assert_eq!(notices.iter().filter(|&&sample| sample != 0.0).count(), 4);
    runtime.node(PORT).unwrap().drain_telemetry_observations();

    probe.ready.store(false, Ordering::Release);
    runtime
        .queue_phone_dial_failure(PORT, 486, || true)
        .unwrap();
    assert_eq!(
        probe.registrations.load(Ordering::Relaxed),
        registrations + 1
    );
    let mut pending = [0.0; 1];
    render(&mut pending);
    assert_eq!(pending, [0.0]);
    let (queued, lost, _) = runtime.node(PORT).unwrap().drain_telemetry_observations();
    assert!(!lost);
    let [queued] = queued.as_slice() else {
        panic!("one queued telephone response: {queued:?}");
    };
    assert_eq!(queued.phase, TelemetryPhase::Queued);

    runtime
        .equipment_command(PORT, SiteCommand::Inhibit(true), 0)
        .unwrap();
    runtime.advance_equipment(PORT, 0, &Default::default(), &Default::default());
    probe.ready.store(true, Ordering::Release);
    let defer_count = probe.deferrals.load(Ordering::Relaxed);
    let mut withheld = [0.0; 48];
    assert!(!render(&mut withheld));
    assert_eq!(withheld, [0.0; 48]);
    assert!(probe.deferrals.load(Ordering::Relaxed) > defer_count);
    assert!(
        runtime
            .node(PORT)
            .unwrap()
            .drain_telemetry_observations()
            .0
            .is_empty()
    );

    runtime
        .equipment_command(PORT, SiteCommand::Inhibit(false), 0)
        .unwrap();
    runtime.advance_equipment(PORT, 0, &Default::default(), &Default::default());
    let mut resumed = [0.0];
    assert!(render(&mut resumed));
    assert_eq!(resumed, [0.25]);
    let mut drained = [0.0; 48];
    render(&mut drained);
    assert_eq!(drained, [0.0; 48]);
    let (played, lost, _) = runtime.node(PORT).unwrap().drain_telemetry_observations();
    assert!(!lost);
    let [started, finished] = played.as_slice() else {
        panic!("one completed telephone response: {played:?}");
    };
    assert_eq!(started.id, queued.id);
    assert_eq!(started.phase, TelemetryPhase::Started);
    assert_eq!(started.display_text(), Some("The line is busy."));
    assert_eq!(finished.id, queued.id);
    assert_eq!(finished.phase, TelemetryPhase::Finished);
    assert!(runtime.stop(0));
}

#[test]
fn multi_node_failed_candidate_and_device_activation_restore_complete_old_runtime() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let mut devices = station_fixture::DevicePlans::default();
    let mut runtime = devices
        .start(
            station_fixture::configuration(
                &[(PORT, "1000"), (SECOND, "2000")],
                &[
                    (
                        PORT,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "old1"}}),
                    ),
                    (
                        SECOND,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "old2"}}),
                    ),
                ],
            ),
            &Media,
            adapter,
            device,
            clock(),
        )
        .unwrap();
    assert_eq!(runtime.node_names(), [PORT, SECOND]);
    let original = runtime.revision();
    assert_eq!(
        devices.reload(
            &mut runtime,
            station_fixture::configuration(
                &[(PORT, "1000"), (SECOND, "2000")],
                &[
                    (
                        PORT,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "new1"}})
                    ),
                    (
                        SECOND,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "fail"}})
                    )
                ]
            ),
            &Media,
            adapter,
            device,
            clock()
        ),
        Err(RuntimeError::Device)
    );
    assert_eq!(runtime.revision(), original);
    assert_eq!(
        station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
        "old1"
    );
    assert!(
        log.lock()
            .unwrap()
            .ends_with(&["close".into(), "old1".into()])
    );
    assert!(runtime.stop(clock().now_ms));
}

fn event_clock(wall_seconds: i64) -> RuntimeClock {
    RuntimeClock {
        wall_seconds,
        now_ms: 1000 + (wall_seconds - 100).max(0) as u64 * 1000,
        ..clock()
    }
}
fn scheduled_configuration(
    actions: serde_json::Value,
    polite: u64,
) -> Arc<crate::config::resources::generation::RuntimeConfiguration> {
    station_fixture::configuration(
        &[(PORT, "1000")],
        &[
            (
                PORT,
                ResourceKind::Message,
                "report",
                json!({"locales":{"en-US":{"text":"Report { $time }","tts":"Report { $time }","morse":"TIME"}},"dtmf_id":"4"}),
            ),
            (
                PORT,
                ResourceKind::Macro,
                "dispatch",
                json!({"actions":actions}),
            ),
            (
                PORT,
                ResourceKind::Event,
                "announcement",
                json!({"start":{"at":"every day at 0:02 in UTC","macro":"dispatch","politeness_minutes":polite}}),
            ),
        ],
    )
}
fn scheduled_runtime(
    actions: serde_json::Value,
    polite: u64,
    media: &dyn NativeMediaPreparer,
) -> Runtime {
    let mut runtime = station_fixture::start(
        scheduled_configuration(actions, polite),
        media,
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    runtime
}
#[test]
fn replacing_the_command_map_cancels_queued_programs_and_withdraws_their_forecast() {
    use crate::command_language::{MacroOutcome, prepare_runtime_action};
    let played = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = scheduled_runtime(
        json!([{"action":"message","message":"Scheduled report.","destination":"local"}]),
        0,
        &CapturingMedia(played.clone()),
    );
    let due = event_clock(120);
    let forecast = |r: &Runtime<()>| {
        r.forecast_clock_speech(due)
            .iter()
            .any(|speech| speech.text == "Scheduled report.")
    };
    assert!(forecast(&runtime));
    let action =
        prepare_runtime_action(&json!({"action":"call_macro","macro":"dispatch"})).unwrap();
    let (_, links::LinkEffect::CommandQueued(receipt)) = runtime
        .management_action(PORT.parse().unwrap(), "operator", &action, clock())
        .unwrap()
    else {
        panic!("queued current control action");
    };
    assert_eq!(receipt.outcome(), None);
    // The public route-policy handoff installs the legacy digit map until a new
    // command profile is installed. Old actions cannot execute under that map.
    attach_windows(
        &mut runtime,
        "primary",
        &[("weekday", "weekday", "12:00", "13:00", 0, 0, 0)],
    );
    assert!(!forecast(&runtime));
    assert!(runtime.advance_commands(PORT, due).unwrap().is_none());
    assert_eq!(receipt.outcome(), Some(MacroOutcome::Cancelled));
    assert!(runtime.advance_commands(PORT, due).unwrap().is_none());
    assert!(played.lock().unwrap().is_empty());
    assert!(runtime.stop(due.now_ms));
}

#[test]
fn scheduled_event_clock_bounds_do_not_consume_another_event() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let unavailable = RuntimeClock {
        wall_seconds: -1,
        civil: None,
        ..clock()
    };
    let mut runtime = station_fixture::start(
        scheduled_configuration(
            json!([{"action":"message","message":"Ready","destination":"local"}]),
            0,
        ),
        &CapturingMedia(log.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        unavailable,
    )
    .unwrap();
    // The first usable clock starts the scheduler before the event's 00:02 boundary.
    for capture in [unavailable, event_clock(100)] {
        assert!(runtime.advance_commands(PORT, capture).unwrap().is_none());
    }
    let invalid = RuntimeClock {
        wall_subsecond_ms: 1000,
        ..event_clock(120)
    };
    assert!(runtime.advance_commands(PORT, invalid).unwrap().is_none());
    assert!(log.lock().unwrap().is_empty());
    let (_, receipt) = runtime
        .advance_commands(PORT, event_clock(120))
        .unwrap()
        .unwrap();
    receipt.settle(true);
    assert!(
        runtime
            .advance_commands(PORT, event_clock(121))
            .unwrap()
            .is_none()
    );
    assert_eq!(*log.lock().unwrap(), ["Ready"]);
    assert!(runtime.stop(event_clock(121).now_ms));
}

#[test]
fn assembled_macro_map_reports_missing_event_and_child_without_blocking_the_next_event() {
    use crate::command_language::MacroOutcome;
    use crate::config::resources::candidate::ResourceScope;
    use crate::runtime::links::LinkEffect;

    let mut definitions = vec![
        (
            PORT,
            ResourceKind::Macro,
            "removed",
            json!({"actions":[{"action":"message","message":"Marker missing.","destination":"local"}]}),
        ),
        (
            PORT,
            ResourceKind::Macro,
            "parent",
            json!({"actions":[
                {"action":"message","message":"Marker before.","destination":"local"},
                {"action":"call_macro","macro":"removed"},
                {"action":"message","message":"Marker after.","destination":"local"}
            ]}),
        ),
        (
            PORT,
            ResourceKind::Macro,
            "next",
            json!({"actions":[{"action":"link_status"}]}),
        ),
    ];
    for (key, minute) in [("removed", 2), ("parent", 3), ("next", 4)] {
        definitions.push((
            PORT,
            ResourceKind::Event,
            key,
            json!({"start":{"at":format!("every day at 0:{minute:02} in UTC"),"macro":key}}),
        ));
    }
    let mut config = station_fixture::configuration(&[(PORT, "1000")], &definitions);
    let scope = Arc::get_mut(&mut config)
        .unwrap()
        .scopes
        .get_mut(&ResourceScope::Port(PORT.parse().unwrap()))
        .unwrap();
    // Library callers can supply a command language independently of their prepared events.
    let macros = &mut Arc::get_mut(&mut scope.commands.language).unwrap().macros;
    assert!(macros.remove("removed").is_some());
    let played = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        config,
        &CapturingMedia(played.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();

    let missing = event_clock(120);
    assert!(runtime.advance_commands(PORT, missing).unwrap().is_none());
    let node = runtime.node(PORT).unwrap();
    assert!(node.take_command_completion().is_none());
    assert!(node.observed_events().any(|(_, _, terminals)| {
        serde_json::to_value(terminals).unwrap()["last_start"]
            == json!({
                "outcome":"rejected","nominal_wall_seconds":120,"observed_wall_seconds":120
            })
    }));

    let parent = event_clock(180);
    let forecast: Vec<_> = runtime
        .forecast_clock_speech(parent)
        .into_iter()
        .map(|source| source.text)
        .filter(|text| text.starts_with("Marker "))
        .collect();
    assert_eq!(forecast, ["Marker before.", "Marker after."]);
    assert!(played.lock().unwrap().is_empty());
    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, parent).unwrap() else {
        panic!("the surviving parent starts with its own notice");
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, parent).unwrap().is_none());
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        MacroOutcome::Rejected
    );
    assert_eq!(*played.lock().unwrap(), ["Marker before."]);

    let next = event_clock(240);
    let Some((LinkEffect::Telemetry(LinkAction::Status, None), receipt)) =
        runtime.advance_commands(PORT, next).unwrap()
    else {
        panic!("independent station status still runs");
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, next).unwrap().is_none());
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        MacroOutcome::Completed
    );
    assert!(runtime.stop(next.now_ms));
}

#[test]
fn scheduled_event_and_manual_selection_use_one_registered_message() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = scheduled_runtime(
        json!([{"action":"message","message":"{ report }","destination":"local"}]),
        0,
        &CapturingMedia(log.clone()),
    );
    let (effect, receipt) = runtime
        .advance_commands(PORT, event_clock(120))
        .unwrap()
        .unwrap();
    assert!(matches!(effect, links::LinkEffect::None));
    receipt.settle(true);
    assert_eq!(log.lock().unwrap().len(), 1);
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut owner = tx.acquire().unwrap();
    owner
        .state()
        .controller
        .process_audio(false, false, &[], &mut [0.0; 48_000]);
    runtime.queue_message(PORT, "4", None).unwrap();
    owner
        .state()
        .controller
        .process_audio(false, false, &[], &mut [0.0; 48_000]);
    runtime.prepare_messages(event_clock(121));
    let log = log.lock().unwrap();
    assert_eq!(
        log.as_slice(),
        [
            "Report \u{2067}nine\u{2063}oh\u{2063}seven\u{2063}AM\u{2069}",
            "Report \u{2067}nine\u{2063}oh\u{2063}seven\u{2063}AM\u{2069}"
        ]
    );
    drop(log);
    drop(owner);
    assert!(runtime.stop(event_clock(121).now_ms));
}

#[test]
fn scheduled_event_waits_for_receive_and_preserves_the_original_force_deadline() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = scheduled_runtime(
        json!([{"action":"message","message":"Ready","destination":"local"}]),
        1,
        &CapturingMedia(log.clone()),
    );
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut owner = tx.acquire().unwrap();
    owner
        .state()
        .controller
        .process_audio(true, false, &[], &mut [0.0; 960]);
    assert!(
        runtime
            .advance_commands(PORT, event_clock(120))
            .unwrap()
            .is_none()
    );
    let late = RuntimeClock {
        wall_subsecond_ms: 999,
        now_ms: event_clock(179).now_ms + 999,
        ..event_clock(179)
    };
    assert!(runtime.advance_commands(PORT, late).unwrap().is_none());
    assert!(log.lock().unwrap().is_empty());
    let (effect, receipt) = runtime
        .advance_commands(PORT, event_clock(180))
        .unwrap()
        .unwrap();
    assert!(matches!(effect, links::LinkEffect::None));
    receipt.settle(true);
    assert!(
        runtime
            .advance_commands(PORT, event_clock(181))
            .unwrap()
            .is_none()
    );
    assert_eq!(*log.lock().unwrap(), ["Ready"]);
    drop(owner);
    assert!(runtime.stop(event_clock(181).now_ms));
}

#[test]
fn scheduler_failure_consumes_only_its_occurrence_and_preserves_the_prior_status_queue() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = scheduled_runtime(
        json!([{"action":"message","message":"SCHEDULED","destination":"local"}]),
        0,
        &CapturingMedia(log.clone()),
    );
    for _ in 0..4 {
        runtime
            .queue_status(PORT, LinkAction::Time, None, clock(), None)
            .unwrap();
    }
    let before = log.lock().unwrap().clone();
    assert!(
        runtime
            .advance_commands(PORT, event_clock(120))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        crate::command_language::MacroOutcome::Rejected
    );
    assert_eq!(*log.lock().unwrap(), before);
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut owner = tx.acquire().unwrap();
    let mut out = [0.0; 48_000];
    owner
        .state()
        .controller
        .process_audio(false, false, &[], &mut out);
    runtime.prepare_messages(clock());
    owner
        .state()
        .controller
        .process_audio(false, false, &[], &mut out);
    assert!(out.into_iter().any(|x| x == 0.25));
    let after = log.lock().unwrap().clone();
    assert_eq!(after.len(), before.len() + 1);
    assert!(
        runtime
            .advance_commands(PORT, event_clock(121))
            .unwrap()
            .is_none()
    );
    assert_eq!(*log.lock().unwrap(), after);
    drop(owner);
    assert!(runtime.stop(event_clock(121).now_ms));
}

#[test]
fn retired_rf_voice_controls_leave_the_replacement_ports_private_recording_intact() {
    use crate::controller::VoiceCaptureProgress;

    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let mut runtime = station_fixture::start(
        station_fixture::configuration(&[(PORT, "1000")], &[]),
        &Media,
        adapter,
        device,
        clock(),
    )
    .unwrap();
    runtime.isolate_rf_voice(PORT, true);
    runtime.start_rf_voice(PORT);
    {
        let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut active = tx.acquire().unwrap();
        assert!(!active.state().controller.public_qualified_rx(true, &[0.75]));
    }

    // The replacement has the same station number but a different registered UUID.
    station_fixture::reload(
        &mut runtime,
        station_fixture::configuration(&[(SECOND, "1000")], &[]),
        &Media,
        adapter,
        device,
        clock(),
    )
    .unwrap();
    runtime.isolate_rf_voice(SECOND, true);
    runtime.start_rf_voice(SECOND);
    let (_, mut tx) = runtime.node(SECOND).unwrap().register_audio().unwrap();
    {
        let mut active = tx.acquire().unwrap();
        assert!(!active.state().controller.public_qualified_rx(true, &[-0.5]));
    }

    runtime.stop_rf_voice(PORT);
    runtime.isolate_rf_voice(PORT, false);
    runtime.start_rf_voice(PORT);
    let mut stale = vec![0.25];
    assert!(matches!(
        runtime.drain_rf_voice(PORT, &mut stale, 8),
        VoiceCaptureProgress::Failed
    ));
    assert_eq!(stale, [0.25]);
    assert!(matches!(
        runtime.queue_rf_voice(PORT, Box::new(TestPcm(0)), None),
        Err(RuntimeError::MissingNode)
    ));

    {
        let mut active = tx.acquire().unwrap();
        let controller = &mut active.state().controller;
        assert!(!controller.public_qualified_rx(true, &[0.375]));
        assert!(!controller.public_qualified_rx(false, &[]));
    }
    let mut samples = Vec::new();
    assert!(matches!(
        runtime.drain_rf_voice(SECOND, &mut samples, 8),
        VoiceCaptureProgress::Complete
    ));
    assert_eq!(samples, [-0.5, 0.375]);
    runtime.isolate_rf_voice(SECOND, false);
    assert!(
        tx.acquire()
            .unwrap()
            .state()
            .controller
            .public_qualified_rx(true, &[0.5])
    );
}

#[test]
fn port_replacement_rechecks_adapter_generation_and_waits_for_every_removed_device() {
    struct GatedDevice {
        waits: bool,
        ready: Arc<AtomicBool>,
        closes: Arc<AtomicUsize>,
    }
    impl DeviceHandoff for GatedDevice {
        fn quiesce(&mut self) -> bool {
            !self.waits || self.ready.load(Ordering::SeqCst)
        }
        fn close(&mut self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
        fn open(&mut self, _: &GenerationSettings) -> bool {
            true
        }
    }
    let media = FenceMedia::default();
    let ready = Arc::new(AtomicBool::new(false));
    let closes = Arc::new(AtomicUsize::new(0));
    let device = |name: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(GatedDevice {
            waits: name == THIRD,
            ready: ready.clone(),
            closes: closes.clone(),
        }) as Box<dyn DeviceHandoff>)
    };
    let original = station_fixture::configuration(&[(PORT, "1000"), (THIRD, "3000")], &[]);
    let mut runtime =
        station_fixture::start(original.clone(), &media, adapter, device, clock()).unwrap();
    let incumbent = media.latest_for(PORT);
    let removed = media.latest_for(THIRD);
    let catalog = uuid::Uuid::from_u128(0x11);
    let removed_catalog = uuid::Uuid::from_u128(0x33);
    assert_eq!(
        incumbent.initialize_catalog_correlation(|| catalog),
        catalog
    );
    assert_eq!(
        removed.initialize_catalog_correlation(|| removed_catalog),
        removed_catalog
    );
    let snapshot =
        |runtime: &mut Runtime<()>,
         config: &Arc<crate::config::resources::generation::RuntimeConfiguration>| {
            runtime
                .confirm_station_replacements_with_media(config)
                .map(|origins| {
                    origins
                        .map(|origin| {
                            (
                                origin.port(),
                                origin.generation(),
                                origin.catalog_correlation(),
                            )
                        })
                        .collect::<Vec<_>>()
                })
        };
    let first = snapshot(&mut runtime, &original).unwrap();
    assert_eq!(
        first,
        [
            (incumbent.port(), incumbent.generation(), Some(catalog)),
            (removed.port(), removed.generation(), Some(removed_catalog))
        ]
    );
    assert!(incumbent.admits_new_work() && removed.admits_new_work());
    let replacement = station_fixture::configuration(&[(SECOND, "1000")], &[]);
    let staged = runtime
        .prepare_configuration(
            replacement.clone(),
            &media,
            |id, settings| Ok((adapter(&id.to_string(), settings)?, false)),
            |id, settings| device(&id.to_string(), settings),
            clock(),
        )
        .unwrap();
    let rejected = media.latest_for(SECOND);
    assert!(!rejected.admits_new_work());
    let revision = runtime.revision();
    let old_work = runtime.node(PORT).unwrap().work().unwrap();
    let fresh_adapter = adapter(PORT, runtime.settings(PORT).unwrap()).unwrap();
    assert_eq!(
        runtime.replace_adapter(PORT, fresh_adapter, clock().now_ms),
        Ok(2)
    );
    assert_eq!(runtime.revision(), revision);
    assert_eq!(
        runtime.adopt_configuration(staged, clock()),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(closes.load(Ordering::SeqCst), 0);
    assert!(!rejected.admits_new_work());
    assert!(
        incumbent.admits_new_work(),
        "adapter-only changes retain the same media session"
    );
    assert_eq!(snapshot(&mut runtime, &original).unwrap(), first);
    assert_eq!(
        incumbent.initialize_catalog_correlation(|| panic!("retained scope reminted")),
        catalog
    );
    assert!(runtime.detached(PORT, 1));

    drop(old_work);
    runtime.reclaim();

    station_fixture::reload(
        &mut runtime,
        replacement.clone(),
        &media,
        adapter,
        device,
        clock(),
    )
    .unwrap();
    assert!(runtime.reload_pending());
    assert_eq!(runtime.revision(), revision);
    assert_eq!(closes.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.poll_reload(clock()), Ok(false));
    assert_eq!(closes.load(Ordering::SeqCst), 1);
    assert!(incumbent.admits_new_work() && removed.admits_new_work());
    ready.store(true, Ordering::SeqCst);

    assert_eq!(runtime.poll_reload(clock()), Ok(true));
    assert_eq!(
        snapshot(&mut runtime, &original),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(runtime.node_names(), [SECOND]);
    assert!(!incumbent.admits_new_work() && !removed.admits_new_work());
    let successor = media.latest_for(SECOND);
    let next_catalog = uuid::Uuid::from_u128(0x22);
    assert_eq!(successor.catalog_correlation(), None);
    assert_eq!(
        successor.initialize_catalog_correlation(|| next_catalog),
        next_catalog
    );
    assert_eq!(
        snapshot(&mut runtime, &replacement).unwrap(),
        [(successor.port(), successor.generation(), Some(next_catalog))]
    );
    assert!(successor.admits_new_work());
    assert!(successor.generation() > rejected.generation());
    assert!(!rejected.admits_new_work());

    assert_eq!(closes.load(Ordering::SeqCst), 2);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn successful_reload_retains_fixed_handles_hub_and_work_until_detached() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000"), (SECOND, "2000")],
            &[(
                SECOND,
                ResourceKind::Metadata,
                "",
                json!({"enabled": false}),
            )],
        ),
        &Media,
        adapter,
        device,
        clock(),
    )
    .unwrap();
    let node = runtime.node(PORT).unwrap();
    node.links().accept("3000", true).unwrap();
    let work = node.work().unwrap();
    let (mut rx, mut tx) = node.register_audio().unwrap();
    assert_eq!(rx.acquire().unwrap().id(), 1);
    station_fixture::reload(
        &mut runtime,
        station_fixture::configuration(
            &[(PORT, "1000"), (FOURTH, "4000")],
            &[(
                PORT,
                ResourceKind::TxSignaling,
                "",
                json!({"ptt": {"timing": {"hang_ms": 10}}}),
            )],
        ),
        &Media,
        adapter,
        device,
        clock(),
    )
    .unwrap();
    assert!(!work.is_current());
    assert_eq!(runtime.node_names(), [PORT, FOURTH]);
    assert!(
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .manager()
            .reaches("3000", true)
    );
    assert_eq!(runtime.settings(PORT).unwrap().hang_ms, 10);
    assert_eq!(rx.acquire().unwrap().id(), 2);
    assert_eq!(tx.acquire().unwrap().id(), 2);
    assert!(runtime.detached(PORT, 1));
    runtime.reclaim();
    assert!(runtime.node(PORT).unwrap().status(0).retiring.is_some());
    drop(work);
    runtime.reclaim();
    assert!(runtime.node(PORT).unwrap().status(0).retiring.is_none());
    assert!(!runtime.stop(2000));
    assert!(runtime.take_effects().iter().any(|(name, _)| name == PORT));
    assert!(runtime.detached(PORT, 2));
    runtime.reclaim();
    assert!(runtime.stop(2000));
    assert!(rx.acquire().is_none());
    assert!(tx.acquire().is_none());
}

#[test]
fn partial_start_closes_previously_opened_devices_and_bad_media_keeps_live_revision() {
    let mut devices = station_fixture::DevicePlans::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    assert!(matches!(
        devices.start(
            station_fixture::configuration(
                &[(PORT, "1000"), (SECOND, "2000")],
                &[(
                    SECOND,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "fail"}})
                )]
            ),
            &Media,
            adapter,
            device,
            clock()
        ),
        Err(RuntimeError::Device)
    ));
    assert_eq!(
        *log.lock().unwrap(),
        ["1000", "fail", "quiesce", "close", "quiesce", "close"]
    );
    let mut runtime = devices
        .start(
            station_fixture::single_port(true),
            &Media,
            adapter,
            device,
            clock(),
        )
        .unwrap();
    let before = log.lock().unwrap().len();
    struct Unavailable;
    impl NativeFilePreparer for Unavailable {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeSpeechPreparer for Unavailable {
        fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeMediaPreparer for Unavailable {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    assert_eq!(
        devices.reload(
            &mut runtime,
            station_fixture::single_port(true),
            &Unavailable,
            adapter,
            device,
            clock()
        ),
        Err(RuntimeError::Preparation)
    );
    assert_eq!(runtime.revision(), 1);
    assert_eq!(log.lock().unwrap().len(), before);
    assert!(runtime.stop(0));
}

#[test]
fn reload_rejects_a_newer_installed_schedule_without_replacing_live_devices() {
    use crate::{access::AccessPolicy, runtime::link_schedule::LinkScheduler};
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    runtime.node(PORT).unwrap().links().reconfigure(
        AccessPolicy::new("", "").unwrap(),
        crate::command::DtmfCommandMap::default(),
        Some(LinkScheduler::new(2, Vec::new(), Vec::new(), None).unwrap()),
    );
    let before = log.lock().unwrap().clone();
    assert_eq!(
        station_fixture::reload(
            &mut runtime,
            station_fixture::single_port(true),
            &Media,
            adapter,
            |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
            clock(),
        ),
        Err(RuntimeError::Preparation)
    );
    assert_eq!(runtime.revision(), 1);
    assert_eq!(*log.lock().unwrap(), before);
    assert!(runtime.stop(0));
}

#[test]
fn no_window_permanent_links_work_without_wall_clock() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let config = station_fixture::configuration(
        &[(PORT, "radio")],
        &[(
            PORT,
            ResourceKind::PermanentGroup,
            "main",
            json!({"remote_node":["2000"]}),
        )],
    );
    let mut now = clock();
    now.civil = None;
    let mut runtime = station_fixture::start(config, &Media, adapter, device, now).unwrap();
    assert!(runtime.next_link().is_some());
    assert_eq!(runtime.revision(), 1);
    assert!(runtime.stop(0));
}

#[test]
fn scheduled_message_is_not_reexecuted_when_its_generation_retires() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let actions = json!([{"action":"message","message":"Test","destination":"local"}]);
    let mut runtime = scheduled_runtime(actions.clone(), 0, &CapturingMedia(log.clone()));
    let tick = event_clock(120);
    let (_, receipt) = runtime.advance_commands(PORT, tick).unwrap().unwrap();
    receipt.settle(true);
    for _ in 0..10 {
        assert!(runtime.advance_commands(PORT, tick).unwrap().is_none());
    }
    assert_eq!(*log.lock().unwrap(), ["Test"]);
    station_fixture::reload(
        &mut runtime,
        scheduled_configuration(actions, 0),
        &CapturingMedia(log.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        event_clock(121),
    )
    .unwrap();
    assert!(
        runtime
            .advance_commands(PORT, event_clock(121))
            .unwrap()
            .is_none()
    );
    assert_eq!(*log.lock().unwrap(), ["Test"]);
    assert!(runtime.stop(event_clock(122).now_ms));
}

#[test]
fn telemetry_is_registered_with_station_producer_not_synchronously_prepared() {
    struct Prepared {
        rate: u32,
        file_ok: bool,
        calls: Mutex<Vec<&'static str>>,
    }
    impl NativeFilePreparer for Prepared {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            self.calls.lock().unwrap().push("file");
            if self.file_ok {
                PreparedAudio::new(self.rate, vec![0.1; 96])
            } else {
                Err(MediaError::Unavailable)
            }
        }
    }
    impl NativeSpeechPreparer for Prepared {
        fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            self.calls.lock().unwrap().push("speech");
            PreparedAudio::new(self.rate, vec![0.1; 96])
        }
    }
    impl NativeMediaPreparer for Prepared {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Ok(Box::new(TestStation(None)))
        }
    }
    let config = station_fixture::configuration(
        &[(PORT, "radio")],
        &[(
            PORT,
            ResourceKind::Identifier,
            "test",
            json!({"file":"test.wav","speech":{"text":"hello"},"morse":{"text":"TEST"}}),
        )],
    );
    let media = Prepared {
        rate: 22050,
        file_ok: true,
        calls: Mutex::new(Vec::new()),
    };
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        config,
        &media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    assert!(media.calls.lock().unwrap().is_empty());
    assert!(runtime.stop(0));
}

fn attach_windows(
    runtime: &mut Runtime,
    primary: &str,
    windows: &[(&str, &str, &str, &str, u64, u64, u64)],
) {
    use crate::{
        access::AccessPolicy,
        command::DtmfCommandMap,
        runtime::link_schedule::{LinkScheduler, ReplacementSpec, RouteSpec},
        schedule::ScheduledWindow,
    };
    let route = |name: &str, label: &str, permanent| RouteSpec {
        local: PORT.into(),
        remote: if permanent { "2000" } else { "3000" }.into(),
        permanent,
        group_label: Some(label.into()),
        group_name: Some(name.into()),
        group_priority: Some(0),
    };
    let mut routes = vec![route(primary, "primary", true)];
    let mut replacements = Vec::new();
    for &(label, name, begin, end, quiet, start_warning, end_warning) in windows {
        let idx = routes.len();
        routes.push(route(name, label, false));
        replacements.push(ReplacementSpec {
            routes: vec![idx],
            replaced: vec![0],
            window: ScheduledWindow::parse(None, None, begin, end).unwrap(),
            end_inactivity_ms: quiet,
            warning_before_start_ms: (start_warning > 0)
                .then_some(start_warning)
                .into_iter()
                .collect(),
            warning_before_end_ms: (end_warning > 0)
                .then_some(end_warning)
                .into_iter()
                .collect(),
            warning_message_id: Some("scheduled-link-change".into()),
        });
    }
    runtime.node(PORT).unwrap().links().reconfigure(
        AccessPolicy::new("", "").unwrap(),
        DtmfCommandMap::default(),
        Some(LinkScheduler::new(2, routes, replacements, None).unwrap()),
    );
}

#[test]
fn reconnect_without_civil_time_resumes_manual_peer_after_late_hangup() {
    use super::{dtmf::DigitOperation, links::LinkEffect};
    use crate::command::Command;

    let mut runtime = link_notice_runtime(
        link_event_configuration(&[(PORT, "radio", 1000)], &[]),
        Arc::new(AtomicBool::new(false)),
    );
    let at = RuntimeClock {
        civil: None,
        ..clock()
    };
    let command = |runtime: &mut Runtime, action, name: &str| {
        let operation = DigitOperation::new(
            Command {
                action,
                node: name.into(),
            },
            None,
        );
        runtime
            .command(PORT, operation, at, false)
            .unwrap()
            .into_response()
            .0
    };
    let remote = "2000";
    let LinkEffect::Connect(attempt) = command(&mut runtime, LinkAction::PermanentMonitor, remote)
    else {
        panic!("expected manual permanent dial")
    };
    assert_eq!(runtime.finish_connect(PORT, attempt, true, at), Ok(true));
    let LinkEffect::Detach(peers) = command(&mut runtime, LinkAction::DisconnectAll, "") else {
        panic!("expected transport detach")
    };
    assert_eq!(peers, [remote]);

    // The operator removed the link before the transport reported its hangup.
    runtime.node(PORT).unwrap().links().remote_hangup(remote);
    runtime.peer_detached(PORT, remote, at.now_ms);
    let node = runtime.node(PORT).unwrap();
    let paused = node.links().manager().snapshot();
    assert_eq!(paused.len(), 1);
    assert_eq!(paused[0].name, remote);
    assert!(paused[0].permanent && paused[0].retrying && paused[0].paused);
    let work = node.work().unwrap();
    assert!(node.links().take_retry(at.now_ms, work).is_none());

    assert!(matches!(
        command(&mut runtime, LinkAction::ReconnectAll, ""),
        LinkEffect::None
    ));
    let node = runtime.node(PORT).unwrap();
    let work = node.work().unwrap();
    let retry = node.links().take_retry(at.now_ms, work).unwrap();
    assert_eq!(retry.remote(), remote);
    assert_eq!(node.links().finish_retry(retry, true, at.now_ms), Ok(true));
    let connected = node.links().manager().snapshot();
    assert_eq!(connected.len(), 1);
    assert_eq!(connected[0].name, remote);
    assert_eq!(connected[0].mode, crate::link::Mode::MONITOR);
    assert!(connected[0].permanent && !connected[0].retrying && !connected[0].paused);
    node.links().ended(remote);
    runtime.peer_detached(PORT, remote, at.now_ms);
    assert!(runtime.stop(at.now_ms));
}

#[test]
fn reconnect_reconciles_window_before_resuming_old_permanent_retry() {
    use super::{dtmf::DigitOperation, links::LinkEffect};
    use crate::command::{Command, LinkAction};
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    attach_windows(
        &mut runtime,
        "primary",
        &[("window", "window", "10:00", "11:00", 0, 0, 0)],
    );
    runtime.tick_links(clock());
    let (_, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
        panic!("permanent dial")
    };
    assert!(
        !runtime
            .finish_connect(PORT, attempt, false, clock())
            .unwrap()
    );
    let operation = |action| {
        DigitOperation::new(
            Command {
                action,
                node: String::new(),
            },
            None,
        )
    };
    for civil in [None, Some((clock().civil.unwrap().0, 60))] {
        let mut invalid_clock = clock();
        invalid_clock.civil = civil;
        assert!(matches!(
            runtime.command(
                PORT,
                operation(LinkAction::ReconnectAll),
                invalid_clock,
                false
            ),
            Err(RuntimeError::Clock)
        ));
    }
    runtime
        .command(PORT, operation(LinkAction::DisconnectAll), clock(), false)
        .unwrap();
    let mut during = clock();
    during.civil = Some((
        CivilTime::new(2026, 9, 15, Weekday::Tuesday, 10, 0).unwrap(),
        0,
    ));
    runtime
        .command(PORT, operation(LinkAction::ReconnectAll), during, false)
        .unwrap();
    assert!(runtime.next_link().is_none());
    runtime.peer_detached(PORT, "2000", during.now_ms);
    assert!(
        !runtime
            .node(PORT)
            .unwrap()
            .links()
            .manager()
            .reaches("2000", true)
    );
    let (_, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
        panic!("window dial")
    };
    assert_eq!(attempt.remote(), "3000");
    drop(attempt);
    assert!(runtime.stop(0));
}

#[test]
fn receive_at_runtime_origin_starts_the_link_quiet_interval() {
    use super::links::LinkEffect;
    let at = |now_ms, hour, minute| RuntimeClock {
        now_ms,
        wall_seconds: 0,
        wall_subsecond_ms: 0,
        civil: Some((
            CivilTime::new(2026, 9, 15, Weekday::Tuesday, hour, minute).unwrap(),
            0,
        )),
    };
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        at(0, 12, 59),
    )
    .unwrap();
    attach_windows(
        &mut runtime,
        "primary",
        &[("window", "window", "12:00", "13:00", 60000, 0, 0)],
    );
    runtime.tick_links(at(0, 12, 59));
    let (local, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
        panic!("replacement dial")
    };
    assert_eq!(attempt.remote(), "3000");
    assert_eq!(
        runtime.finish_connect(&local, attempt, true, at(0, 12, 59)),
        Ok(true)
    );

    let (mut receive, mut transmit) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut guard = receive.acquire_pair(&mut transmit).unwrap();
    guard
        .transmit()
        .controller
        .process_audio(true, false, &[], &mut [0.0]);
    drop(guard);

    runtime.tick_links(at(1, 13, 0));
    assert!(runtime.next_link().is_none());
    runtime.tick_links(at(59_999, 13, 0));
    assert!(runtime.next_link().is_none());
    runtime.tick_links(at(60_000, 13, 1));
    assert!(matches!(
        runtime.next_link(),
        Some((local, LinkEffect::Detach(peers))) if local == PORT && peers == ["3000"]
    ));
    runtime.peer_detached(PORT, "3000", 60_000);
    drop((receive, transmit));
    assert!(runtime.stop(60_000));
}

#[test]
fn refused_window_warning_leaves_the_scheduled_route_available_without_replaying_the_warning() {
    let warning = RuntimeClock {
        civil: Some((
            CivilTime::new(2026, 9, 15, Weekday::Tuesday, 11, 59).unwrap(),
            0,
        )),
        ..clock()
    };
    for refused in [false, true] {
        let reject = Arc::new(AtomicBool::new(false));
        let mut runtime = link_notice_runtime(station_fixture::single_port(true), reject.clone());
        attach_windows(
            &mut runtime,
            "primary",
            &[("weekday", "weekday", "12:00", "13:00", 0, 60000, 0)],
        );
        reject.store(refused, Ordering::Release);
        runtime.tick_links(warning);
        reject.store(false, Ordering::Release);
        runtime.tick_links(warning);
        let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut audio = [0.0; 12016];
        tx.acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut audio);
        assert_eq!(
            audio.iter().filter(|sample| **sample == 0.25).count(),
            if refused { 0 } else { 4 },
            "a missed advisory must not replay"
        );
        let boundary = RuntimeClock {
            now_ms: warning.now_ms + 60000,
            wall_seconds: warning.wall_seconds + 60,
            civil: Some((
                CivilTime::new(2026, 9, 15, Weekday::Tuesday, 12, 0).unwrap(),
                0,
            )),
            ..warning
        };
        runtime.tick_links(boundary);
        let (_, links::LinkEffect::Connect(dial)) = runtime.next_link().expect("scheduled route")
        else {
            panic!("the scheduled route must still originate");
        };
        assert_eq!(dial.remote(), "3000");
        drop(dial);
        assert!(runtime.stop(boundary.now_ms));
    }
}

#[test]
fn aggregate_schedule_warning_queues_one_localized_status_message() {
    let long_name = "N1".repeat(31) + "A";
    let long_speech = format!("Connecting to {}A in 1 minute", "N,1,".repeat(31));
    for (group, lead, hour, minute, second, expected) in [
        (
            "weekday",
            (60000, 0),
            11,
            59,
            0,
            "Connecting to weekday in 1 minute",
        ),
        (
            "Net 42",
            (90000, 0),
            11,
            58,
            30,
            "Connecting to Net 42 in 1 minute, and 30 seconds",
        ),
        (
            "3000",
            (60000, 0),
            11,
            59,
            0,
            "Connecting to 3000 in 1 minute",
        ),
        (
            "Evening Net",
            (0, 60000),
            12,
            59,
            0,
            "Disconnecting from Evening Net in 1 minute",
        ),
        (
            long_name.as_str(),
            (60000, 0),
            11,
            59,
            0,
            long_speech.as_str(),
        ),
    ] {
        let clock = RuntimeClock {
            now_ms: 1_000,
            wall_seconds: 0,
            wall_subsecond_ms: 0,
            civil: Some((
                CivilTime::new(2026, 9, 15, Weekday::Tuesday, hour, minute).unwrap(),
                second,
            )),
        };
        let messages = Arc::new(Mutex::new(Vec::new()));
        let devices = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = station_fixture::start(
            station_fixture::single_port(true),
            &CapturingMedia(messages.clone()),
            adapter,
            |_, _| Ok(Box::new(Device(devices.clone())) as Box<dyn DeviceHandoff>),
            clock,
        )
        .unwrap();
        attach_windows(
            &mut runtime,
            "Primary",
            &[("weekday", group, "12:00", "13:00", 0, lead.0, lead.1)],
        );
        runtime.tick_links(clock);
        assert_eq!(*messages.lock().unwrap(), [expected], "{group} {lead:?}");
        assert!(runtime.stop(clock.now_ms));
    }
}

#[test]
fn render_preserves_c_scheduled_identity_and_ordinary_speech_rules() {
    assert_eq!(
        telemetry_speech("COUNT 42 AB1CD 1000", &["1000"]),
        "COUNT 42 A,B,1,C,D node,1,0,0,0"
    );
    assert_eq!(
        telemetry_speech("prefix 1000 AB1CD X1000", &["1000"]),
        "prefix node,1,0,0,0 A,B,1,C,D X,1,0,0,0"
    );
    assert_eq!(super::render::morse("[]{}"), None);
    assert_eq!(
        super::render::morse("hello [1000]"),
        Some("hello  1000 ".into())
    );
}

#[test]
fn removing_a_node_keeps_stalled_owned_callbacks_observable_until_detached() {
    use station_fixture::{PORT, single_port};
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = Runtime::idle();
    let adopt = |runtime: &mut Runtime<()>, enabled| {
        let configuration = single_port(enabled);
        let prepared = runtime.prepare_configuration(
            Arc::clone(&configuration),
            &Media,
            |_, settings| Ok((adapter(PORT, settings)?, false)),
            |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
            clock(),
        )?;
        runtime.adopt_configuration(prepared, clock())?;
        runtime.confirm_station_replacements(&configuration)
    };
    adopt(&mut runtime, true).unwrap();
    let (mut rx, _tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let guard = rx.acquire().unwrap();
    adopt(&mut runtime, false).unwrap();
    assert!(runtime.node_names().is_empty());
    assert_eq!(adopt(&mut runtime, true), Err(RuntimeError::Busy));
    assert!(!runtime.stop(0));
    drop(guard);
    runtime.reclaim();
    assert!(runtime.stop(0));
}

#[test]
fn repeated_stop_cannot_forget_unacknowledged_peer_cleanup() {
    struct SlowDevice(usize);
    impl DeviceHandoff for SlowDevice {
        fn quiesce(&mut self) -> bool {
            self.0 += 1;
            self.0 > 1
        }
        fn close(&mut self) {}
        fn open(&mut self, _: &GenerationSettings) -> bool {
            true
        }
    }
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(SlowDevice(0)) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    runtime.incoming(PORT, "2000", true).unwrap();
    assert!(!runtime.stop(0));
    assert!(!runtime.stop(0));
    assert_eq!(runtime.status(0)[0].1.state, LifecycleState::Stopping);
    runtime.peer_detached(PORT, "2000", 0);
    assert!(runtime.detached(PORT, 1));
    assert!(runtime.stop(0));
}

#[test]
fn failed_restore_keeps_current_document_but_gates_the_unavailable_node() {
    let mut devices = station_fixture::DevicePlans::default();
    struct FailingRestore(bool);
    impl DeviceHandoff for FailingRestore {
        fn quiesce(&mut self) -> bool {
            true
        }
        fn close(&mut self) {}
        fn open(&mut self, _: &GenerationSettings) -> bool {
            let success = !self.0;
            self.0 = true;
            success
        }
    }
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(FailingRestore(false)) as Box<dyn DeviceHandoff>)
    };
    let media = FenceMedia::default();
    let mut runtime = devices
        .start(
            station_fixture::configuration(
                &[(PORT, "1000")],
                &[(
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "old"}}),
                )],
            ),
            &media,
            adapter,
            device,
            clock(),
        )
        .unwrap();
    let incumbent = media.latest_for(PORT);
    assert!(incumbent.admits_new_work());
    let (mut rx, tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    assert_eq!(
        devices.reload(
            &mut runtime,
            station_fixture::configuration(
                &[(PORT, "1000")],
                &[(
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "new"}})
                )]
            ),
            &Media,
            adapter,
            device,
            clock()
        ),
        Err(RuntimeError::Restore)
    );
    assert_eq!(runtime.revision(), 1);
    assert_eq!(
        station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
        "old"
    );
    assert!(!incumbent.admits_new_work());
    assert!(rx.acquire().is_none());
    assert!(runtime.next_link().is_none());
    drop((rx, tx));
    assert!(runtime.detached(PORT, 1));
    runtime.reclaim();
    devices
        .reload(
            &mut runtime,
            station_fixture::configuration(
                &[(PORT, "1000")],
                &[(
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "old"}}),
                )],
            ),
            &media,
            adapter,
            device,
            clock(),
        )
        .unwrap();
    assert_eq!(runtime.revision(), 2);
    assert!(media.latest_for(PORT).admits_new_work());
    assert!(!incumbent.admits_new_work());
    assert!(runtime.node(PORT).unwrap().work().is_some());
    assert!(runtime.stop(0));
}

#[test]
fn adapter_dispatcher_is_owned_off_audio_and_requires_explicit_drain_acknowledgment() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Dispatcher(Arc<AtomicUsize>);
    impl Drop for Dispatcher {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let drops = Arc::new(AtomicUsize::new(0));
    let prepare = |_: &str, _: &ResolvedNodeSettings| {
        Ok(PreparedAdapter {
            remote_commands: None,
            state: (),
            control: Dispatcher(drops.clone()),
            receive_maximum: 960,
            transmit_maximum: 960,
        })
    };
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Interface,
                "",
                json!({"audio": {"device_identifier": "old"}}),
            )],
        ),
        &Media,
        prepare,
        device,
        clock(),
    )
    .unwrap();
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    assert!(runtime.adapter_control_mut(PORT, 1).is_some());
    station_fixture::reload(
        &mut runtime,
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Interface,
                "",
                json!({"audio": {"device_identifier": "new"}}),
            )],
        ),
        &Media,
        prepare,
        device,
        clock(),
    )
    .unwrap();
    drop(rx.acquire());
    drop(tx.acquire());
    runtime.reclaim();
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    assert!(runtime.adapter_control_mut(PORT, 1).is_some());
    assert!(runtime.detached(PORT, 1));
    runtime.reclaim();
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(runtime.adapter_control_mut(PORT, 2).is_some());
    assert!(!runtime.stop(0));
    assert!(runtime.adapter_control_mut(PORT, 2).is_some());
    assert!(runtime.detached(PORT, 2));
    assert!(runtime.stop(0));
    assert_eq!(drops.load(Ordering::Relaxed), 2);
}

#[test]
fn runtime_can_be_transferred_to_its_serialized_executor_owner() {
    fn require_send<T: Send>() {}
    require_send::<Runtime>();
}

#[test]
fn rf_dtmf_gain_changes_detection_without_changing_unmuted_programme() {
    use super::dtmf::DigitEvent;

    let cases = [
        (None, false, 0.001, false),
        (Some(24.0), false, 0.001, true),
        (Some(24.0), true, 0.001, true),
        (Some(-24.0), false, 0.031, false),
        (Some(31.0), false, 0.001, false),
    ];
    for (gain_db, muting, amplitude, decodes) in cases {
        let mut resources = [(PORT, ResourceKind::Command, "", json!({"muting": muting}))].to_vec();
        if let Some(gain_db) = gain_db {
            resources.push((
                PORT,
                ResourceKind::RxSignaling,
                "",
                json!({"dtmf": {"gain_db": gain_db}}),
            ));
        }
        let configuration = station_fixture::configuration(&[(PORT, "radio")], &resources);
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = station_fixture::start(
            configuration.clone(),
            &Media,
            adapter,
            |_, _| Ok(Box::new(Device(log.clone()))),
            clock(),
        )
        .unwrap();
        let port = runtime.node(PORT).unwrap();
        let (mut rx, _tx) = port.register_audio().unwrap();
        for block in 0..7 {
            let input = std::array::from_fn::<_, 612, _>(|offset| {
                if block >= 4 {
                    return 0.0;
                }
                let phase = std::f32::consts::TAU * (block * 612 + offset) as f32 / 48_000.0;
                amplitude * ((phase * 697.0).sin() + (phase * 1209.0).sin())
            });
            let mut output = input;
            let mut generation = rx.acquire().unwrap();
            generation
                .state()
                .process(true, &mut output, (block as u64 + 1) * 13);
            if muting && block == 2 {
                assert!(generation.state().suppressing());
                assert_eq!(output, [0.0; 612]);
            } else if !muting {
                assert_eq!(output, input, "{gain_db:?} dB changed programme PCM");
            }
        }
        rx.acquire().unwrap().state().process(false, &mut [], 92);
        let mut events = port.drain_digits();
        assert_eq!(events.pop(), Some(DigitEvent::Unkey { now_ms: 92 }));
        let digits: Vec<_> = events
            .into_iter()
            .filter_map(|event| match event {
                DigitEvent::Digit { digit, .. } => Some(digit),
                _ => None,
            })
            .collect();
        assert_eq!(
            digits,
            if decodes { vec!['1'] } else { vec![] },
            "{gain_db:?} dB"
        );
        assert_eq!(
            configuration.radio.warnings().len(),
            usize::from(gain_db == Some(31.0))
        );
    }
}

#[test]
fn control_views_and_real_radio_digit_drain_share_one_current_node() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let document = station_fixture::configuration(
        &[(PORT, "1000")],
        &[(PORT, ResourceKind::Radio, "", json!({"unknown":true}))],
    );
    let mut runtime = station_fixture::start(
        document.clone(),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone()))),
        clock(),
    )
    .unwrap();
    assert!(Arc::ptr_eq(
        runtime.modular_configuration().unwrap(),
        &document
    ));
    assert_eq!(document.radio.warnings().len(), 1);
    assert_eq!(runtime.node(PORT).unwrap().settings().channel, PORT);
    assert_eq!(runtime.node(PORT).unwrap().work().unwrap().id(), 1);
    assert_eq!(runtime.topology(PORT).as_deref(), Some(""));
    assert_eq!(runtime.topology("missing"), None);
    assert!(
        runtime
            .digit("missing", super::dtmf::DigitEvent::Lost)
            .is_none()
    );
    assert!(runtime.digit(PORT, super::dtmf::DigitEvent::Lost).is_none());
    assert!(!runtime.detached("missing", 1));
    assert!(runtime.adapter_control_mut(PORT, 99).is_none());
    let (mut rx, _tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    for (row, column) in [
        (941.0, 1209.0),
        (852.0, 1209.0),
        (941.0, 1336.0),
        (941.0, 1477.0),
    ] {
        for block in 0..5 {
            let mut pcm = (0..612)
                .map(|offset| {
                    if block >= 2 {
                        return 0.0;
                    }
                    let time = (block * 612 + offset) as f32 / 48000.0;
                    0.031
                        * ((std::f32::consts::TAU * row * time).sin()
                            + (std::f32::consts::TAU * column * time).sin())
                })
                .collect::<Vec<_>>();
            rx.acquire().unwrap().state().process(true, &mut pcm, 1000);
        }
    }
    let events = runtime.node(PORT).unwrap().drain_digits();
    let commands: Vec<_> = events
        .into_iter()
        .filter_map(|event| runtime.digit(PORT, event))
        .collect();
    assert_eq!(commands.len(), 1);
    let Some(super::dtmf::DigitOutcome::Mapped(input)) = commands.into_iter().next() else {
        panic!("registered RF digit sequence")
    };
    assert!(matches!(
        runtime
            .dispatch_mapping(PORT, input, clock())
            .map(links::LinkEffect::into_response),
        Ok((links::LinkEffect::Telemetry(LinkAction::Status, None), true))
    ));
    runtime.node(PORT).unwrap().discard_digits();
    assert!(runtime.node(PORT).unwrap().drain_digits().is_empty());
    assert!(runtime.stop(1001));
    assert_eq!(
        runtime.replace_adapter(
            "missing",
            adapter(
                "1000",
                &document.station_settings(PORT.parse().unwrap()).unwrap()
            )
            .unwrap(),
            1002
        ),
        Err(RuntimeError::Busy)
    );
    assert_eq!(
        station_fixture::reload(
            &mut runtime,
            document,
            &Media,
            adapter,
            |_, _| Ok(Box::new(Device(log.clone()))),
            clock()
        ),
        Err(RuntimeError::Busy)
    );
}

#[test]
fn removing_configured_route_emits_one_detach_before_any_replacement_dial() {
    use super::links::LinkEffect;
    let log = Arc::new(Mutex::new(Vec::new()));
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>)
    };
    let config = station_fixture::configuration(
        &[(PORT, "radio")],
        &[(
            PORT,
            ResourceKind::PermanentGroup,
            "main",
            json!({"remote_node":["2000"]}),
        )],
    );
    let mut runtime = station_fixture::start(config, &Media, adapter, device, clock()).unwrap();
    let (local, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
        panic!("permanent dial")
    };
    assert_eq!(
        runtime.finish_connect(&local, attempt, true, clock()),
        Ok(true)
    );
    station_fixture::reload(
        &mut runtime,
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::PermanentGroup,
                "replacement",
                json!({"remote_node": ["3000"]}),
            )],
        ),
        &Media,
        adapter,
        device,
        clock(),
    )
    .unwrap();
    assert!(runtime.next_link().is_none());
    let effects = runtime.take_effects();
    assert!(
        matches!(effects.as_slice(), [(local, LinkEffect::Detach(names))] if local == PORT && names == &["2000"])
    );
    assert!(runtime.take_effects().is_empty());
    assert!(runtime.next_link().is_none());
    runtime.peer_detached(PORT, "2000", 1001);
    let (local, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
        panic!("replacement dial")
    };
    assert_eq!(attempt.remote(), "3000");
    assert_eq!(
        runtime.finish_connect(&local, attempt, false, clock()),
        Ok(false)
    );
    runtime.detached(PORT, 1);
    runtime.reclaim();
    runtime.stop(1002);
    for (local, effect) in runtime.take_effects() {
        if let LinkEffect::Detach(names) = effect {
            for remote in names {
                runtime.peer_detached(&local, &remote, 1002);
            }
        }
    }
    runtime.detached(PORT, 2);
    assert!(runtime.stop(1003));
}

#[test]
fn adapter_replacement_rejects_changed_callback_bounds_and_pending_retirement() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone()))),
        clock(),
    )
    .unwrap();
    let settings = runtime.settings(PORT).unwrap().clone();
    assert_eq!(
        runtime.replace_adapter("missing", adapter(PORT, &settings).unwrap(), 1000),
        Err(RuntimeError::MissingNode)
    );
    for receive_changed in [false, true] {
        let mut prepared = adapter(PORT, &settings).unwrap();
        if receive_changed {
            prepared.receive_maximum = 961;
        } else {
            prepared.transmit_maximum = 961;
        }
        assert_eq!(
            runtime.replace_adapter(PORT, prepared, 1000),
            Err(RuntimeError::Busy)
        );
    }
    assert_eq!(
        runtime.replace_adapter(PORT, adapter(PORT, &settings).unwrap(), 1000),
        Ok(2)
    );
    assert_eq!(
        runtime.replace_adapter(PORT, adapter(PORT, &settings).unwrap(), 1001),
        Err(RuntimeError::Busy)
    );
    assert!(runtime.stop(1002));
}

#[test]
fn abnormal_runtime_drop_retains_protected_adapter_instead_of_freeing_live_audio() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Adapter(Arc<AtomicUsize>);
    impl Drop for Adapter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        |_, _| {
            Ok(PreparedAdapter {
                remote_commands: None,
                state: Adapter(dropped.clone()),
                control: (),
                receive_maximum: 960,
                transmit_maximum: 960,
            })
        },
        |_, _| Ok(Box::new(Device(log.clone()))),
        clock(),
    )
    .unwrap();
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut guard = tx.acquire().unwrap();
    drop(runtime);
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    assert_eq!(guard.state().settings.channel, PORT);
    drop(guard);
    assert!(tx.acquire().is_none());
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn event_macros_wait_for_message_admission_and_execute_each_existing_action() {
    for (action, target) in [
        ("connect", Some("3000")),
        ("disconnect", Some("2000")),
        ("disconnect_nonpermanent_all", None),
        ("resume_permanent_links", None),
    ] {
        let mut command = json!({"action":action});
        if let Some(peer) = target {
            command["parameter"] = json!(peer);
        }
        let mut runtime = scheduled_runtime(
            json!([{"action":"message","message":"Report","destination":"local"},command]),
            0,
            &Media,
        );
        runtime.incoming(PORT, "2000", true).unwrap();
        let at = event_clock(120);
        let (effect, notice) = runtime.advance_commands(PORT, at).unwrap().unwrap();
        assert!(matches!(effect, links::LinkEffect::None));
        assert!(runtime.advance_commands(PORT, at).unwrap().is_none());
        notice.settle(true);
        let (effect, receipt) = runtime.advance_commands(PORT, at).unwrap().unwrap();
        match effect {
            links::LinkEffect::Connect(attempt) => {
                assert_eq!(attempt.remote(), "3000");
                assert!(runtime.finish_connect(PORT, attempt, true, at).unwrap());
            }
            links::LinkEffect::Detach(peers) => assert_eq!(peers, ["2000"]),
            links::LinkEffect::None => assert_eq!(action, "resume_permanent_links"),
            _ => panic!("unexpected macro effect"),
        }
        receipt.settle(true);
        assert!(runtime.advance_commands(PORT, at).unwrap().is_none());
        assert_eq!(
            runtime
                .node(PORT)
                .unwrap()
                .take_command_completion()
                .unwrap()
                .outcome,
            crate::command_language::MacroOutcome::Completed
        );
        runtime.stop(at.now_ms);
        for peer in ["2000", "3000"] {
            runtime.peer_detached(PORT, peer, at.now_ms);
        }
        runtime.detached(PORT, 1);
        assert!(runtime.stop(at.now_ms));
    }
}

#[test]
fn queued_time_resolves_the_current_minute_after_waiting_for_the_radio() {
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &CapturingMedia(spoken.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(log.clone()))),
        clock(),
    )
    .unwrap();
    runtime
        .queue_status(PORT, LinkAction::Time, None, clock(), None)
        .unwrap();
    assert!(
        spoken.lock().unwrap().is_empty(),
        "captured the clock at queue admission"
    );

    let (civil, _) = clock().civil.unwrap();
    let (year, month, day, weekday, hour, minute) = civil.components();
    let current = RuntimeClock {
        now_ms: clock().now_ms + 60_000,
        wall_seconds: clock().wall_seconds + 60,
        civil: Some((
            CivilTime::new(year, month, day, weekday, hour, minute + 1).unwrap(),
            0,
        )),
        ..clock()
    };
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut owner = tx.acquire().unwrap();
    let mut played = false;
    for _ in 0..15 {
        let mut output = [0.0; 960];
        owner
            .state()
            .controller
            .process_audio(false, false, &[], &mut output);
        played |= output.iter().any(|sample| *sample > 0.0);
        runtime.prepare_messages(current);
    }
    assert!(played, "fresh time should play on the real status queue");
    assert_eq!(
        *spoken.lock().unwrap(),
        ["Good Morning. The time is \u{2067}nine\u{2063}oh\u{2063}eight\u{2063}AM\u{2069}."]
    );
    drop(owner);
    assert!(runtime.stop(current.now_ms));
}

#[test]
fn status_actions_register_speech_with_station_and_queue_ring_playback() {
    struct Speech(Arc<Mutex<Vec<String>>>);
    impl NativeFilePreparer for Speech {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeSpeechPreparer for Speech {
        fn speech(&self, request: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            self.0.lock().unwrap().push(request.text.into());
            PreparedAudio::new(48000, vec![0.25; 960])
        }
    }
    impl NativeMediaPreparer for Speech {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Ok(Box::new(TestStation(Some(Arc::clone(&self.0)))))
        }
    }
    for (action, last, expected) in [
        (
            LinkAction::Time,
            None,
            "Good Morning. The time is \u{2067}nine\u{2063}oh\u{2063}seven\u{2063}AM\u{2069}.",
        ),
        (LinkAction::LastKeyed, None, "No last keyed station"),
        (
            LinkAction::LastKeyed,
            Some("2000"),
            "Last keyed node node,2,0,0,0",
        ),
        (LinkAction::Status, None, "No links"),
        (LinkAction::FullStatus, None, "No links"),
    ] {
        let media = Speech(Arc::new(Mutex::new(Vec::new())));
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = station_fixture::start(
            station_fixture::single_port(true),
            &media,
            adapter,
            |_, _| Ok(Box::new(Device(log.clone()))),
            clock(),
        )
        .unwrap();
        runtime
            .queue_status(PORT, action, last, clock(), None)
            .unwrap();
        let eagerly_prepared = if action == LinkAction::Time {
            &[][..]
        } else {
            &[expected][..]
        };
        assert_eq!(*media.0.lock().unwrap(), eagerly_prepared);
        for _ in 0..3 {
            runtime
                .queue_status(PORT, action, last, clock(), None)
                .unwrap();
        }
        assert_eq!(
            runtime.queue_status(PORT, action, last, clock(), None),
            Err(RuntimeError::Rejected)
        );
        let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut generation = rx.acquire_pair(&mut tx).unwrap();
        let mut audio = [0.0; 960];
        let mut played = false;
        // The clock queues its preparation request after the normal status delay.
        // Allow the next control pump and audio callback to deliver that attempt.
        for _ in 0..15 {
            audio.fill(0.0);
            generation
                .transmit()
                .controller
                .process_audio(false, false, &[], &mut audio);
            played |= audio.iter().any(|sample| *sample != 0.0);
            runtime.prepare_messages(clock());
        }
        assert!(played, "no audio for {action:?}");
        assert_eq!(
            media.0.lock().unwrap().first().map(String::as_str),
            Some(expected)
        );
        drop(generation);
        let mut invalid_clock = clock();
        invalid_clock.civil = None;
        assert_eq!(
            runtime.queue_status(PORT, LinkAction::Time, None, invalid_clock, None),
            Err(RuntimeError::Clock)
        );
        assert_eq!(
            runtime.queue_status("missing", action, last, clock(), None),
            Err(RuntimeError::MissingNode)
        );
        assert!(runtime.stop(0));
    }
}

#[test]
fn loop_rejection_queues_localized_rf_speech_to_the_local_transmitter() {
    struct Speech(Arc<Mutex<Vec<String>>>);
    impl NativeFilePreparer for Speech {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeSpeechPreparer for Speech {
        fn speech(&self, request: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            self.0.lock().unwrap().push(request.text.into());
            PreparedAudio::new(48000, vec![0.25; 960])
        }
    }
    impl NativeMediaPreparer for Speech {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Ok(Box::new(TestStation(Some(Arc::clone(&self.0)))))
        }
    }

    let media = Speech(Arc::new(Mutex::new(Vec::new())));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();

    runtime.queue_loop_rejected(PORT, "2000", None).unwrap();
    assert_eq!(
        *media.0.lock().unwrap(),
        ["Connection to node,2,0,0,0 rejected because it would create a link loop"]
    );
    runtime
        .queue_remote_command_unsupported(PORT, "3123456", None)
        .unwrap();
    assert_eq!(
        media.0.lock().unwrap().last().unwrap(),
        "Remote commands are not supported for node,3,1,2,3,4,5,6"
    );
    assert!(runtime.stop(0));
}

struct LinkNoticeMedia(Arc<AtomicBool>);
struct LinkNoticeStation(Arc<AtomicBool>);
struct LinkNoticeStream {
    value: f32,
    remaining: usize,
}

impl crate::audio::PcmStreamReader for LinkNoticeStream {
    fn render(&mut self, output: &mut [f32]) -> crate::audio::PcmRead {
        let count = output.len().min(self.remaining);
        output[..count].fill(self.value);
        self.remaining -= count;
        if self.remaining == 0 {
            crate::audio::PcmRead::FinalSamples(count)
        } else {
            crate::audio::PcmRead::Samples(count)
        }
    }
}

impl StationMediaSession for LinkNoticeStation {
    fn register_program(
        &mut self,
        program: crate::media::MediaProgram,
        _: bool,
    ) -> Result<Box<dyn crate::audio::PcmStreamReader>, MediaError> {
        let disconnected = program.primary.iter().any(|source| {
            source
                .speech
                .as_ref()
                .is_some_and(|speech| speech.text.contains("disconnected"))
        });
        if !disconnected && self.0.load(Ordering::Acquire) {
            return Err(MediaError::Unavailable);
        }
        Ok(Box::new(LinkNoticeStream {
            value: if disconnected { 0.5 } else { 0.25 },
            remaining: 4,
        }))
    }

    fn start(&mut self) -> Result<(), MediaError> {
        Ok(())
    }
}

impl NativeFilePreparer for LinkNoticeMedia {
    fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}

impl NativeSpeechPreparer for LinkNoticeMedia {
    fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}

impl NativeMediaPreparer for LinkNoticeMedia {
    fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
        Ok(Box::new(LinkNoticeStation(Arc::clone(&self.0))))
    }
}

fn link_event_configuration(
    ports: &[(&str, &str, u32)],
    extra: &[(&str, ResourceKind, &str, serde_json::Value)],
) -> Arc<crate::config::resources::generation::RuntimeConfiguration> {
    let stations = ports
        .iter()
        .map(|&(id, key, _)| (id, key))
        .collect::<Vec<_>>();
    let mut resources = extra.to_vec();
    for &(id, _, number) in ports {
        resources.push((
            id,
            ResourceKind::Allstarlink,
            "",
            json!({"node_number":number}),
        ));
    }
    station_fixture::configuration(&stations, &resources)
}

fn link_notice_runtime(
    configuration: Arc<crate::config::resources::generation::RuntimeConfiguration>,
    reject_connect: Arc<AtomicBool>,
) -> Runtime {
    station_fixture::start(
        configuration,
        &LinkNoticeMedia(reject_connect),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap()
}

#[test]
fn disabled_echo_announcements_do_not_queue_audio_or_suppress_ordinary_links() {
    let mut runtime = link_notice_runtime(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Echolink,
                "",
                json!({"announcement":"off"}),
            )],
        ),
        Arc::new(AtomicBool::new(false)),
    );
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    runtime
        .queue_echo_link_event(PORT, "3002000", "K0TEST", true)
        .unwrap();
    let mut output = [0.0; 12016];
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut output);
    assert!(output.iter().all(|sample| *sample == 0.0));
    runtime.queue_link_event(PORT, "2000", true).unwrap();
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut output);
    assert_eq!(output.iter().filter(|sample| **sample == 0.25).count(), 4);
    assert!(runtime.stop(0));
}

#[test]
fn terminal_link_dial_feedback_is_local_and_expires_on_new_peer_audio() {
    for interrupted in [false, true] {
        let mut runtime = link_notice_runtime(
            link_event_configuration(&[(PORT, "north", 1000), (SECOND, "east", 2000)], &[]),
            Arc::new(AtomicBool::new(false)),
        );
        runtime
            .queue_link_dial_result(PORT, crate::messages::OperationResult::Failed)
            .unwrap();

        for local in [PORT, SECOND] {
            let (_, mut tx) = runtime.node(local).unwrap().register_audio().unwrap();
            let mut guard = tx.acquire().unwrap();
            let controller = &mut guard.state().controller;
            if interrupted {
                controller.process_audio(false, true, &[], &mut [0.0; 48]);
            }
            let mut wait = vec![0.0; 640 * 48];
            controller.process_audio(false, false, &[], &mut wait);
            assert!(wait.iter().all(|sample| *sample == 0.0));
            let mut audio = [0.0; 16];
            controller.process_audio(false, false, &[], &mut audio);
            let heard = audio.iter().filter(|&&sample| sample != 0.0).count();
            assert_eq!(heard, if local == PORT && !interrupted { 4 } else { 0 });
        }
        assert!(runtime.stop(0));
    }
}

#[test]
fn superseded_phone_dial_feedback_stays_silent_on_rf() {
    let mut runtime = link_notice_runtime(
        station_fixture::single_port(true),
        Arc::new(AtomicBool::new(false)),
    );
    let current = Arc::new(AtomicBool::new(true));
    let request = Arc::clone(&current);
    runtime
        .queue_phone_dial_failure(PORT, 486, move || request.load(Ordering::Acquire))
        .unwrap();
    current.store(false, Ordering::Release);
    assert_eq!(
        runtime.queue_phone_dial_failure(PORT, 486, || false),
        Err(RuntimeError::Rejected)
    );

    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut audio = vec![0.0; 12_016];
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut audio);
    assert!(audio.iter().all(|&sample| sample == 0.0));

    let checks = Arc::new(AtomicUsize::new(0));
    let request = Arc::clone(&checks);
    runtime
        .queue_phone_dial_failure(PORT, 486, move || {
            // The request remains current at admission and just before the first PCM render.
            request.fetch_add(1, Ordering::Relaxed) < 2
        })
        .unwrap();
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut audio);
    assert!(checks.load(Ordering::Relaxed) >= 3);
    assert!(audio.iter().all(|&sample| sample == 0.0));

    runtime
        .queue_phone_dial_failure(PORT, 486, || true)
        .unwrap();
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut audio);
    assert_eq!(audio.iter().filter(|&&sample| sample != 0.0).count(), 4);
    assert!(runtime.stop(0));
}

#[test]
fn peer_audio_cancels_only_the_originating_radio_link_confirmation() {
    let mut runtime = link_notice_runtime(
        link_event_configuration(&[(PORT, "north", 1000), (SECOND, "east", 2000)], &[]),
        Arc::new(AtomicBool::new(false)),
    );
    assert!(
        runtime
            .queue_command_link_event(PORT, "2000", true, None)
            .unwrap()
    );

    for (local, expected) in [(PORT, 0), (SECOND, 4)] {
        let (_, mut tx) = runtime.node(local).unwrap().register_audio().unwrap();
        let mut audio = [0.0; 12_016];
        let mut guard = tx.acquire().unwrap();
        let controller = &mut guard.state().controller;
        controller.process_audio(false, true, &[], &mut [0.0; 48]);
        controller.process_audio(false, false, &[], &mut audio);
        assert_eq!(
            audio.iter().filter(|sample| **sample != 0.0).count(),
            expected
        );
    }
    assert!(runtime.stop(0));
}

#[test]
fn link_reconnect_skips_queued_disconnect_for_every_listener_and_reverse_pair() {
    let mut runtime = link_notice_runtime(
        link_event_configuration(
            &[
                (PORT, "north", 1000),
                (SECOND, "east", 2000),
                (THIRD, "west", 3000),
            ],
            &[],
        ),
        Arc::new(AtomicBool::new(false)),
    );
    runtime.queue_link_event(PORT, "2000", false).unwrap();
    runtime.queue_link_event(SECOND, "1000", true).unwrap();

    for local in [PORT, SECOND, THIRD] {
        let (_, mut tx) = runtime.node(local).unwrap().register_audio().unwrap();
        let mut audio = vec![0.0; 12_016];
        tx.acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut audio);
        let heard: Vec<_> = audio.into_iter().filter(|sample| *sample != 0.0).collect();
        assert_eq!(
            heard, [0.25; 4],
            "listener {local} heard a stale disconnect"
        );
    }
    assert!(runtime.stop(0));
}

#[test]
fn link_reconnect_truncates_a_disconnect_that_already_started() {
    let mut runtime = link_notice_runtime(
        station_fixture::single_port(true),
        Arc::new(AtomicBool::new(false)),
    );
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    runtime.queue_link_event(PORT, "2000", false).unwrap();
    let mut prefix = vec![0.0; 12_002];
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut prefix);
    assert_eq!(prefix.iter().filter(|sample| **sample == 0.5).count(), 2);

    runtime.queue_link_event(PORT, "2000", true).unwrap();
    let mut audio = [0.0; 8];
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut audio);
    assert_eq!(audio, [0.25, 0.25, 0.25, 0.25, 0.0, 0.0, 0.0, 0.0]);
    assert!(runtime.stop(0));
}

#[test]
fn private_link_confirmation_truncates_only_the_matching_disconnect_notice() {
    use crate::link::ProtocolId;

    for (first, second) in [("1000", "2000"), ("2000", "1000")] {
        let mut runtime = link_notice_runtime(
            link_event_configuration(&[(PORT, "north", 1000)], &[]),
            Arc::new(AtomicBool::new(false)),
        );
        let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        runtime.queue_link_event(PORT, "2000", false).unwrap();
        runtime.cancel_link_disconnect_notice(PORT, "2000", ProtocolId::EchoLink);

        let mut prefix = vec![0.0; 12_002];
        tx.acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut prefix);
        assert_eq!(&prefix[12_000..], &[0.5; 2]);

        runtime.cancel_link_disconnect_notice(first, second, ProtocolId::AllStarLink);
        let mut after_confirmation = [0.0; 12_016];
        tx.acquire().unwrap().state().controller.process_audio(
            false,
            false,
            &[],
            &mut after_confirmation,
        );
        assert!(after_confirmation.iter().all(|&sample| sample == 0.0));
        assert!(runtime.stop(0));
    }
}

#[test]
fn link_reconnect_cancels_only_the_same_actual_link_pair() {
    for (first, second) in [("3000", "2000"), ("1000", "3000")] {
        let mut runtime = link_notice_runtime(
            station_fixture::configuration(&[(FOURTH, "4000")], &[]),
            Arc::new(AtomicBool::new(false)),
        );
        runtime.queue_link_event("1000", "2000", false).unwrap();
        runtime.queue_link_event(first, second, false).unwrap();
        runtime.queue_link_event("2000", "1000", true).unwrap();
        let (_, mut tx) = runtime.node(FOURTH).unwrap().register_audio().unwrap();
        let mut audio = vec![0.0; 12_016];
        tx.acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut audio);
        let heard: Vec<_> = audio.into_iter().filter(|sample| *sample != 0.0).collect();
        assert_eq!(heard, [0.5, 0.5, 0.5, 0.5, 0.25, 0.25, 0.25, 0.25]);
        assert!(runtime.stop(0));
    }
}

#[test]
fn link_reconnect_cancels_disconnects_before_connect_preparation_fails() {
    let reject_connect = Arc::new(AtomicBool::new(false));
    let mut runtime = link_notice_runtime(
        station_fixture::single_port(true),
        Arc::clone(&reject_connect),
    );
    runtime.queue_link_event(PORT, "2000", false).unwrap();
    reject_connect.store(true, Ordering::Release);
    assert_eq!(
        runtime.queue_link_event(PORT, "2000", true),
        Err(RuntimeError::Preparation)
    );
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut audio = vec![0.0; 12_016];
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut audio);
    assert!(audio.into_iter().all(|sample| sample == 0.0));
    assert!(runtime.stop(0));
}

#[test]
fn link_reconnect_keeps_bounded_admission_and_reclaims_cancelled_credit() {
    let mut runtime = link_notice_runtime(
        station_fixture::single_port(true),
        Arc::new(AtomicBool::new(false)),
    );
    for connected in [false, true, false, true] {
        runtime.queue_link_event(PORT, "2000", connected).unwrap();
    }
    for connected in [false, true] {
        assert_eq!(
            runtime.queue_link_event(PORT, "2000", connected),
            Err(RuntimeError::Rejected),
            "cancellation does not bypass the four-item ownership limit"
        );
    }
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut audio = vec![0.0; 12_032];
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut audio);
    let heard: Vec<_> = audio.into_iter().filter(|sample| *sample != 0.0).collect();
    assert_eq!(heard, [0.25; 8], "both disconnect attempts were superseded");
    // Public event admission reclaims completed/cancelled media on control first.
    runtime.queue_link_event(PORT, "2000", true).unwrap();
    assert!(runtime.stop(0));
}

#[test]
fn link_lifecycle_events_register_speech_for_every_node() {
    struct Speech(Arc<Mutex<Vec<String>>>);
    impl NativeFilePreparer for Speech {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeSpeechPreparer for Speech {
        fn speech(&self, request: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            self.0.lock().unwrap().push(request.text.into());
            PreparedAudio::new(48000, vec![0.25; 960])
        }
    }
    impl NativeMediaPreparer for Speech {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Ok(Box::new(TestStation(Some(Arc::clone(&self.0)))))
        }
    }

    let media = Speech(Arc::new(Mutex::new(Vec::new())));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        link_event_configuration(
            &[
                (PORT, "north", 1000),
                (SECOND, "east", 2000),
                (THIRD, "west", 3000),
            ],
            &[],
        ),
        &media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();

    runtime.queue_link_event(PORT, "2000", true).unwrap();
    runtime.queue_link_event(PORT, "2000", false).unwrap();
    assert_eq!(
        *media.0.lock().unwrap(),
        [
            "node,2,0,0,0 connected",
            "node,1,0,0,0 connected",
            "node,1,0,0,0 connected to node,2,0,0,0",
            "node,2,0,0,0 disconnected",
            "node,1,0,0,0 disconnected",
            "node,1,0,0,0 disconnected from node,2,0,0,0",
        ]
    );
    assert!(runtime.stop(0));
}

#[test]
fn local_link_notices_preserve_station_names_that_match_permanent_member_numbers() {
    use crate::link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource};

    let spoken = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "north"), (SECOND, "south"), (THIRD, "monitor")],
            &[
                (PORT, ResourceKind::Metadata, "", json!({"name": "Hill"})),
                (SECOND, ResourceKind::Metadata, "", json!({"name": "4202"})),
                (
                    PORT,
                    ResourceKind::PermanentGroup,
                    "network",
                    json!({"remote_node": ["4202"]}),
                ),
            ],
        ),
        &CapturingMedia(spoken.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();

    runtime.queue_link_event(PORT, SECOND, true).unwrap();
    assert_eq!(
        *spoken.lock().unwrap(),
        ["4202 connected", "Hill connected", "Hill connected to 4202"]
    );

    let caller = PeerSignals::for_phone(
        PhoneSource::new(
            PhoneAccountId::new("voice").unwrap(),
            1,
            PhoneCallId::new([12; 16]).unwrap(),
            1,
            1,
        )
        .unwrap(),
    );
    assert!(caller.authenticate_phone());
    let reply = caller.reply_target();
    spoken.lock().unwrap().clear();
    assert!(
        runtime
            .prepare_phone_link_event(PORT, "4202", true, None, &reply)
            .unwrap()
            .is_none()
    );
    assert!(
        runtime
            .prepare_phone_link_event(PORT, SECOND, true, None, &reply)
            .unwrap()
            .is_some()
    );
    assert_eq!(*spoken.lock().unwrap(), ["4202 connected"]);
    assert!(runtime.stop(0));
}

#[test]
fn group_members_skip_direct_events_but_unrelated_nodes_hear_pair_events() {
    struct Speech(Arc<Mutex<Vec<String>>>);
    impl NativeFilePreparer for Speech {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeSpeechPreparer for Speech {
        fn speech(&self, request: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            self.0.lock().unwrap().push(request.text.into());
            PreparedAudio::new(48000, vec![0.25; 960])
        }
    }
    impl NativeMediaPreparer for Speech {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Ok(Box::new(TestStation(Some(Arc::clone(&self.0)))))
        }
    }
    let media = Speech(Arc::new(Mutex::new(Vec::new())));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        link_event_configuration(
            &[(PORT, "north", 1000), (FOURTH, "monitor", 4000)],
            &[
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio": {"device_identifier": "first"}}),
                ),
                (
                    PORT,
                    ResourceKind::PermanentGroup,
                    "network",
                    json!({"remote_node": ["2000", "3000"]}),
                ),
            ],
        ),
        &media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();

    runtime.queue_link_event(PORT, "2000", true).unwrap();
    runtime.queue_link_event(PORT, "2000", false).unwrap();
    runtime.queue_link_event("2000", "1000", true).unwrap();
    runtime.queue_link_event("2000", "1000", false).unwrap();
    assert_eq!(
        *media.0.lock().unwrap(),
        [
            "node,1,0,0,0 connected to node,2,0,0,0",
            "node,1,0,0,0 disconnected from node,2,0,0,0",
            "node,2,0,0,0 connected to node,1,0,0,0",
            "node,2,0,0,0 disconnected from node,1,0,0,0",
        ]
    );
    assert!(runtime.stop(0));
}

#[test]
fn operator_pause_announces_a_connected_priority_group_member() {
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::PermanentGroup,
                "network",
                json!({"group_name":"Blind Hams","remote_node":["506315"]}),
            )],
        ),
        &CapturingMedia(spoken.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let (_, links::LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
        panic!("expected permanent dial");
    };
    assert_eq!(attempt.remote(), "506315");
    assert!(
        runtime
            .finish_connect(PORT, attempt, true, clock())
            .unwrap()
    );
    runtime.queue_link_event(PORT, "506315", true).unwrap();
    assert!(spoken.lock().unwrap().is_empty(), "automatic member event");
    // The default registered pause command is fixed and takes no node argument.
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*806506315#", clock().now_ms),
        Err(RuntimeError::Rejected)
    ));
    let (links::LinkEffect::Detach(removed), true) =
        enter_mapping(&mut runtime, PORT, None, "*806#", clock().now_ms)
            .unwrap()
            .into_response()
    else {
        panic!("expected manual disconnect");
    };
    assert_eq!(removed, ["506315"]);
    for remote in removed {
        runtime.peer_detached(PORT, &remote, clock().now_ms);
        runtime.queue_link_event(PORT, &remote, false).unwrap();
    }
    runtime.queue_priority_group_events().unwrap();
    let actual = spoken.lock().unwrap().clone();
    assert!(runtime.stop(clock().now_ms));
    assert_eq!(actual, ["node,5,0,6,3,1,5 disconnected"]);
}

fn single_priority_group() -> Arc<crate::config::resources::generation::RuntimeConfiguration> {
    station_fixture::configuration(
        &[(PORT, "1000")],
        &[(
            PORT,
            ResourceKind::PermanentGroup,
            "network",
            json!({"group_name":"Blind Hams Network","remote_node":["506315"]}),
        )],
    )
}

#[test]
fn resuming_a_priority_group_waits_for_the_dial_outcome_before_announcing() {
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        single_priority_group(),
        &CapturingMedia(spoken.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let (_, links::LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
        panic!("expected initial group dial");
    };
    assert_eq!(
        runtime.finish_connect(PORT, attempt, true, clock()),
        Ok(true)
    );
    let group = runtime
        .node(PORT)
        .unwrap()
        .links()
        .group_member("506315")
        .unwrap();
    assert_eq!(group.selection().callback_slot(true), 1);
    runtime.queue_priority_group_events().unwrap();
    let (links::LinkEffect::Detach(removed), true) =
        enter_mapping(&mut runtime, PORT, None, "*806#", clock().now_ms)
            .unwrap()
            .into_response()
    else {
        panic!("expected manual disconnect");
    };
    assert_eq!(removed, ["506315"]);
    runtime.peer_detached(PORT, "506315", clock().now_ms);
    runtime.queue_priority_group_events().unwrap();
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*816#", clock().now_ms),
        Ok(links::LinkEffect::None)
    ));
    runtime.queue_priority_group_events().unwrap();
    let node = runtime.node(PORT).unwrap();
    let work = node.work().unwrap();
    let retry = node.links().take_retry(clock().now_ms, work).unwrap();
    assert_eq!(retry.remote(), "506315");
    runtime.queue_priority_group_events().unwrap();
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .finish_retry(retry, true, clock().now_ms),
        Ok(true)
    );
    assert_eq!(group.selection().callback_slot(true), 1);
    runtime.queue_priority_group_events().unwrap();
    let actual = spoken.lock().unwrap().clone();
    runtime.node(PORT).unwrap().links().ended("506315");
    runtime.peer_detached(PORT, "506315", clock().now_ms);
    assert!(runtime.stop(clock().now_ms));
    assert_eq!(
        actual,
        ["Blind Hams Network. node,5,0,6,3,1,5 connected"; 2]
    );
}

#[test]
fn recovered_group_cancels_queued_outage_speech_before_rf_playback() {
    let mut audible = Vec::new();
    for recover in [false, true] {
        let mut runtime =
            link_notice_runtime(single_priority_group(), Arc::new(AtomicBool::new(false)));
        let (_, links::LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
            panic!("expected initial group dial");
        };
        assert_eq!(
            runtime.finish_connect(PORT, attempt, false, clock()),
            Ok(false)
        );
        runtime.queue_priority_group_events().unwrap();
        runtime.queue_priority_group_events().unwrap();
        if recover {
            let node = runtime.node(PORT).unwrap();
            let work = node.work().unwrap();
            let retry = node.links().take_retry(clock().now_ms, work).unwrap();
            assert_eq!(retry.remote(), "506315");
            assert_eq!(
                node.links().finish_retry(retry, true, clock().now_ms),
                Ok(true)
            );
            // The recovered transport is already live, before its first callback selects a slot.
            runtime.queue_priority_group_events().unwrap();
        }
        let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut output = vec![0.0; 12_016];
        tx.acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut output);
        audible.push(
            output
                .into_iter()
                .filter(|sample| *sample != 0.0)
                .collect::<Vec<_>>(),
        );
        if recover {
            runtime.node(PORT).unwrap().links().ended("506315");
            runtime.peer_detached(PORT, "506315", clock().now_ms);
        }
        assert!(runtime.stop(clock().now_ms));
    }
    assert_eq!(audible, [vec![0.25; 4], vec![]]);
}

#[test]
fn priority_group_announces_initial_selection_and_total_outage_only() {
    use super::links::LinkEffect;
    struct Speech(Arc<Mutex<Vec<String>>>);
    impl NativeFilePreparer for Speech {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeSpeechPreparer for Speech {
        fn speech(&self, request: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            self.0.lock().unwrap().push(request.text.into());
            PreparedAudio::new(48000, vec![0.25; 960])
        }
    }
    impl NativeMediaPreparer for Speech {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Ok(Box::new(TestStation(Some(Arc::clone(&self.0)))))
        }
    }
    let media = Speech(Arc::new(Mutex::new(Vec::new())));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::PermanentGroup,
                "network",
                json!({"remote_node": ["2000", "3000"], "group_name": "Blind Hams Network"}),
            )],
        ),
        &media,
        adapter,
        |_, _| Ok(Box::new(Device(log.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    runtime.queue_priority_group_events().unwrap();
    let group = runtime
        .node(PORT)
        .unwrap()
        .links()
        .group_member("2000")
        .unwrap();
    for remote in ["2000", "3000"] {
        let (local, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
            panic!("group dial")
        };
        assert_eq!(attempt.remote(), remote);
        assert_eq!(
            runtime.finish_connect(&local, attempt, true, clock()),
            Ok(true)
        );
    }

    assert_eq!(group.selection().callback_slot(true), 1);
    runtime.queue_priority_group_events().unwrap();
    assert_eq!(
        *media.0.lock().unwrap(),
        ["Blind Hams Network. node,2,0,0,0 connected"]
    );
    group
        .selection()
        .publish_desired(std::num::NonZeroUsize::new(2));
    assert_eq!(group.selection().callback_slot(true), 2);
    runtime.queue_priority_group_events().unwrap();
    assert_eq!(media.0.lock().unwrap().len(), 1);

    for remote in ["2000", "3000"] {
        let node = runtime.node(PORT).unwrap();
        node.links().ended(remote);
        assert_ne!(
            node.links().priority_groups()[0].selected.as_deref(),
            Some(remote)
        );
        node.links().reclaimed(remote, clock().now_ms);
    }
    // The last peer's removed audio path cannot clear the old callback-active slot.
    assert_eq!(group.selection().active().unwrap().get(), 2);
    for now_ms in [1000, 2000, 4000] {
        let node = runtime.node(PORT).unwrap();
        let work = node.work().unwrap();
        let retry = node.links().take_retry(now_ms, work).unwrap();
        assert_eq!(node.links().finish_retry(retry, false, now_ms), Ok(false));
        runtime.queue_priority_group_events().unwrap();
    }
    assert_eq!(
        *media.0.lock().unwrap(),
        [
            "Blind Hams Network. node,2,0,0,0 connected",
            "Blind Hams Network is unavailable",
        ]
    );
    let node = runtime.node(PORT).unwrap();
    let work = node.work().unwrap();
    let retry = node.links().take_retry(100_000, work).unwrap();
    let recovered = retry.remote().to_owned();
    assert_eq!(node.links().finish_retry(retry, true, 100_000), Ok(true));
    assert_ne!(group.selection().callback_slot(true), 0);
    runtime.queue_priority_group_events().unwrap();
    assert_eq!(media.0.lock().unwrap().len(), 2);

    let node = runtime.node(PORT).unwrap();
    node.links().ended(&recovered);
    node.links().reclaimed(&recovered, 100_001);
    runtime.queue_priority_group_events().unwrap();
    runtime.queue_priority_group_events().unwrap();
    assert_eq!(
        *media.0.lock().unwrap(),
        [
            "Blind Hams Network. node,2,0,0,0 connected",
            "Blind Hams Network is unavailable",
            "Blind Hams Network is unavailable",
        ]
    );
    assert!(runtime.stop(0));
}

#[test]
fn scheduled_group_outage_expires_when_the_permanent_group_resumes() {
    let at = |elapsed_minutes: u8| RuntimeClock {
        now_ms: clock().now_ms + u64::from(elapsed_minutes) * 60_000,
        wall_seconds: clock().wall_seconds + i64::from(elapsed_minutes) * 60,
        civil: Some((
            CivilTime::new(2026, 9, 15, Weekday::Tuesday, 9, 7 + elapsed_minutes).unwrap(),
            0,
        )),
        ..clock()
    };
    for (elapsed, active_group, audible_samples) in [(0, "Morning Net", 4), (1, "Primary", 0)] {
        let mut runtime = link_notice_runtime(
            station_fixture::single_port(true),
            Arc::new(AtomicBool::new(false)),
        );
        attach_windows(
            &mut runtime,
            "Primary",
            &[("morning", "Morning Net", "09:00", "09:08", 0, 0, 0)],
        );
        let now = at(0);
        runtime.tick_links(now);
        let (local, links::LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
            panic!("expected the morning group dial");
        };
        assert_eq!(attempt.remote(), "3000");
        assert_eq!(
            runtime.finish_connect(&local, attempt, false, now),
            Ok(false)
        );
        runtime.queue_priority_group_events().unwrap();

        let now = at(elapsed);
        runtime.tick_links(now);
        let groups = runtime.node(PORT).unwrap().links().priority_groups();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, active_group);
        runtime.queue_priority_group_events().unwrap();

        let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut output = vec![0.0; 12_016];
        tx.acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut output);
        assert_eq!(
            output.iter().filter(|&&sample| sample != 0.0).count(),
            audible_samples,
            "{active_group}"
        );
        assert!(runtime.stop(now.now_ms));
    }
}

#[test]
fn scheduled_group_telemetry_uses_only_the_active_same_peer_schedule_once() {
    use super::links::LinkEffect;

    for (hour, answered, remote, expected) in [
        (8, false, "2000", "Primary is unavailable"),
        (10, false, "3000", "Morning Net is unavailable"),
        (11, false, "3000", "Morning Net is unavailable"),
        (20, false, "3000", "Evening Net is unavailable"),
        (20, true, "3000", "Evening Net. node,3,0,0,0 connected"),
    ] {
        let messages = Arc::new(Mutex::new(Vec::new()));
        let mut now = clock();
        now.civil = Some((
            CivilTime::new(2026, 9, 15, Weekday::Tuesday, hour, 0).unwrap(),
            0,
        ));
        let mut runtime = station_fixture::start(
            station_fixture::single_port(true),
            &CapturingMedia(Arc::clone(&messages)),
            adapter,
            |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
            now,
        )
        .unwrap();
        attach_windows(
            &mut runtime,
            "Primary",
            &[
                ("morning", "Morning Net", "09:30", "11:00", 60000, 0, 0),
                ("evening", "Evening Net", "20:00", "21:30", 0, 0, 0),
            ],
        );
        runtime.tick_links(now);
        let (local, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
            panic!("active group dial")
        };
        assert_eq!(attempt.remote(), remote);
        assert_eq!(
            runtime.finish_connect(&local, attempt, answered, now),
            Ok(answered)
        );
        if answered {
            let group = runtime
                .node(PORT)
                .unwrap()
                .links()
                .group_member(remote)
                .unwrap();
            assert_eq!(group.selection().callback_slot(true), 1);
        }
        runtime.queue_priority_group_events().unwrap();
        runtime.queue_priority_group_events().unwrap();
        assert_eq!(
            *messages.lock().unwrap(),
            [expected],
            "hour={hour}, answered={answered}"
        );
        let node = runtime.node(PORT).unwrap();
        node.links().ended(remote);
        node.links().reclaimed(remote, now.now_ms);
        assert!(runtime.stop(now.now_ms));
    }
}

#[test]
fn priority_group_media_failure_is_reported_after_recording_the_transition() {
    struct RejectingMedia;
    struct RejectingStation;
    impl StationMediaSession for RejectingStation {
        fn register_program(
            &mut self,
            _: crate::media::MediaProgram,
            one_shot: bool,
        ) -> Result<Box<dyn crate::audio::PcmStreamReader>, MediaError> {
            if one_shot {
                Err(MediaError::Io)
            } else {
                Ok(Box::new(TestPcm(0)))
            }
        }
        fn start(&mut self) -> Result<(), MediaError> {
            Ok(())
        }
    }
    impl NativeFilePreparer for RejectingMedia {
        fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeSpeechPreparer for RejectingMedia {
        fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
            Err(MediaError::Unavailable)
        }
    }
    impl NativeMediaPreparer for RejectingMedia {
        fn station(&self, _: &str, _: u64) -> Result<Box<dyn StationMediaSession>, MediaError> {
            Ok(Box::new(RejectingStation))
        }
    }

    use super::links::LinkEffect;
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::PermanentGroup,
                "network",
                json!({"remote_node": ["2000", "3000"], "group_name": "Network"}),
            )],
        ),
        &RejectingMedia,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let group = runtime
        .node(PORT)
        .unwrap()
        .links()
        .group_member("2000")
        .unwrap();
    for _ in 0..2 {
        let (local, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
            panic!("group dial")
        };
        assert_eq!(
            runtime.finish_connect(&local, attempt, true, clock()),
            Ok(true)
        );
    }
    assert_eq!(group.selection().callback_slot(true), 1);
    assert_eq!(
        runtime.node(PORT).unwrap().links().priority_groups()[0].selected,
        Some("2000".to_owned())
    );

    assert_eq!(
        runtime.queue_priority_group_events(),
        Err(RuntimeError::Preparation)
    );
    runtime.stop(0);
}

#[test]
fn priority_group_event_reports_a_full_status_queue() {
    use super::links::LinkEffect;

    let media = CapturingMedia(Arc::new(Mutex::new(Vec::new())));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::PermanentGroup,
                "network",
                json!({"remote_node": ["2000", "3000"], "group_name": "Network"}),
            )],
        ),
        &media,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    for _ in ["2000", "3000"] {
        let (local, LinkEffect::Connect(attempt)) = runtime.next_link().unwrap() else {
            panic!("configured group dial")
        };
        assert_eq!(
            runtime.finish_connect(&local, attempt, true, clock()),
            Ok(true)
        );
    }
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .group_member("2000")
        .unwrap()
        .selection()
        .callback_slot(true);
    for _ in 0..4 {
        runtime.queue_link_event("7000", "8000", true).unwrap();
    }
    assert_eq!(
        runtime.queue_link_event("7000", "8000", true),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(
        runtime.node(PORT).unwrap().links().priority_groups()[0].selected,
        Some("2000".to_owned())
    );

    assert_eq!(
        runtime.queue_priority_group_events(),
        Err(RuntimeError::Rejected)
    );
    for remote in ["2000", "3000"] {
        runtime.node(PORT).unwrap().links().ended(remote);
        runtime.peer_detached(PORT, remote, 0);
    }
    assert!(runtime.stop(0));
}

#[test]
fn completed_parrot_capture_is_measured_localized_and_queued_for_playback() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Radio,
                "",
                json!({"parrot": {"enabled": true}}),
            )],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();

    let (mut receive, mut transmit) = runtime.node(PORT).unwrap().register_audio().unwrap();
    {
        let mut callback = receive.acquire_pair(&mut transmit).unwrap();
        callback
            .transmit()
            .controller
            .observe_parrot(true, &[0.5, 0.25]);
        callback.transmit().controller.observe_parrot(false, &[]);
    }
    runtime.tick_links(clock());

    assert_eq!(
        *messages.lock().unwrap(),
        ["Peak level -6 dBFS. RMS level -8 dBFS."]
    );
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn parrot_capture_waits_for_receive_to_end_and_reuses_the_deferred_buffer() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Radio,
                "",
                json!({"parrot": {"enabled": true}}),
            )],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let (mut receive, mut transmit) = runtime.node(PORT).unwrap().register_audio().unwrap();
    {
        let mut callback = receive.acquire_pair(&mut transmit).unwrap();
        callback
            .transmit()
            .controller
            .observe_parrot(true, &[0.5, 0.25]);
        callback.transmit().controller.observe_parrot(false, &[]);
        callback.transmit().controller.process_event(true, false);
    }
    runtime.tick_links(clock());
    assert!(messages.lock().unwrap().is_empty());

    {
        let mut callback = receive.acquire_pair(&mut transmit).unwrap();
        callback.transmit().controller.process_event(false, false);
        callback
            .transmit()
            .controller
            .observe_parrot(true, &[0.5, 0.25]);
        callback.transmit().controller.observe_parrot(false, &[]);
    }
    runtime.tick_links(clock());
    assert_eq!(messages.lock().unwrap().len(), 1);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn parrot_capture_drops_a_second_prepared_burst_while_playback_is_pending() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[(
                PORT,
                ResourceKind::Radio,
                "",
                json!({"parrot": {"enabled": true}}),
            )],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let (mut receive, mut transmit) = runtime.node(PORT).unwrap().register_audio().unwrap();
    {
        let mut callback = receive.acquire_pair(&mut transmit).unwrap();
        for _ in 0..2 {
            callback
                .transmit()
                .controller
                .observe_parrot(true, &[0.5, 0.25]);
            callback.transmit().controller.observe_parrot(false, &[]);
        }
    }
    runtime.tick_links(clock());
    assert_eq!(messages.lock().unwrap().len(), 2);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn parrot_command_rejects_a_second_toggle_until_callback_acknowledges_enable() {
    use super::links::LinkEffect;
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};

    let hash = |code: &[u8], salt: &str| {
        Argon2::default()
            .hash_password(code, &SaltString::from_b64(salt).unwrap())
            .unwrap()
            .to_string()
    };
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    runtime.node(PORT).unwrap().links().configure_admin(
        &hash(b"1234", "c29tZXNhbHQ"),
        &hash(b"5678", "bG9ja3NhbHQ"),
        60_000,
    );
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*8001234#", 1000),
        Ok(LinkEffect::None)
    ));
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*804#", 1001),
        Ok(LinkEffect::ParrotEnabled(true))
    ));
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*805#", 1002),
        Err(RuntimeError::Rejected)
    ));
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn accepted_peer_parrot_command_confirms_only_its_source() {
    use super::links::LinkEffect;
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};

    let digest = Argon2::default()
        .hash_password(b"1234", &SaltString::from_b64("c29tZXNhbHQ").unwrap())
        .unwrap()
        .to_string();
    let mut runtime = station_fixture::start(
        station_fixture::single_port(true),
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    runtime.incoming(PORT, "2000", true).unwrap();
    let reply = crate::link::PeerSignals::new().reply_target();
    let links = runtime.node(PORT).unwrap().links();
    links.configure_admin(&digest, &digest, 60_000);
    links
        .attach_ingress(
            crate::link::PeerIdentity::from_operator("2000").unwrap(),
            reply.clone(),
        )
        .unwrap();
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, Some(&reply), "*8001234#", 1001),
        Ok(LinkEffect::None)
    ));
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, Some(&reply), "*804#", 1002),
        Ok(LinkEffect::ParrotEnabled(true))
    ));
    let now = RuntimeClock {
        now_ms: 1003,
        ..clock()
    };
    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", now.now_ms);
    assert!(runtime.stop(now.now_ms));
}

#[test]
fn runtime_echo_telemetry_selection_respects_dynamic_policy_and_exact_command_source() {
    use super::links::LinkEffect;
    use crate::{config::EchoLinkTelemetry as Mode, link::PeerSignals};
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
    let digest = Argon2::default()
        .hash_password(b"1234", &SaltString::from_b64("c29tZXNhbHQ").unwrap())
        .unwrap()
        .to_string();
    for (dynamic, peer_source) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut runtime=station_fixture::start(station_fixture::configuration(&[(PORT,"radio")],&[
            (PORT,ResourceKind::Echolink,"",json!({"telemetry":"demand","telemetry_dynamic":dynamic})),
            (PORT,ResourceKind::Command,"",json!({"mappings":{"echo_telemetry":{"command":"*83","protected":true,"action":"set_echo_telemetry"}}}))
        ]),
            &Media,
            adapter,
            |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
            clock(),
        )
        .unwrap();
        let reply = PeerSignals::new().reply_target();
        let other = PeerSignals::new().reply_target();
        assert!(matches!(
            runtime.set_echo_telemetry("missing", Mode::On, 0),
            Err(RuntimeError::MissingNode)
        ));
        runtime.echo_response_requested("missing", &reply, 0);
        assert!(!runtime.echo_telemetry_allows("missing", &reply, 0));
        assert!(!runtime.echo_telemetry_allows(PORT, &reply, 200000));
        runtime.echo_response_requested(PORT, &reply, 200001);
        // Fixed demand still answers commands; dynamic controls mode changes,
        // not the response window of the configured policy.
        assert!(runtime.echo_telemetry_allows(PORT, &reply, 200001));
        assert!(!runtime.echo_telemetry_allows(PORT, &reply, 320001));
        assert!(!runtime.echo_telemetry_allows(PORT, &other, 200001));
        assert_eq!(
            runtime.set_echo_telemetry(PORT, Mode::Off, 200002).is_ok(),
            dynamic
        );
        runtime.incoming(PORT, "2000", true).unwrap();
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .configure_admin(&digest, &digest, 60000);
        let source = peer_source.then_some(&reply);
        if peer_source {
            runtime
                .node(PORT)
                .unwrap()
                .links()
                .attach_ingress(
                    crate::link::PeerIdentity::from_operator("2000").unwrap(),
                    reply.clone(),
                )
                .unwrap();
        }
        assert!(matches!(
            enter_mapping(&mut runtime, PORT, source, "*8001234#", 200002),
            Ok(LinkEffect::None)
        ));
        let now = RuntimeClock {
            now_ms: 200004,
            ..clock()
        };
        let result = enter_mapping(&mut runtime, PORT, source, "*831#", 200003);
        if dynamic {
            assert!(matches!(result, Ok(LinkEffect::None)));
            assert!(runtime.echo_telemetry_allows(PORT, &reply, now.now_ms));
        } else {
            assert!(matches!(result, Err(RuntimeError::Rejected)));
        }
        for source in [None, Some(reply.clone())] {
            let mut status = super::dtmf::DigitOperation::new(
                crate::command::Command {
                    action: LinkAction::Status,
                    node: String::new(),
                },
                None,
            );
            status.reply = source.clone();
            let Ok(LinkEffect::Telemetry(LinkAction::Status, actual)) =
                runtime.command(PORT, status, now, false)
            else {
                panic!("status response missing")
            };
            assert_eq!(actual, source);
        }
        runtime.node(PORT).unwrap().links().ended("2000");
        runtime.peer_detached(PORT, "2000", now.now_ms);
        assert!(runtime.stop(now.now_ms));
    }
}

#[test]
fn device_reload_rejects_outstanding_work_and_drains_in_flight_callbacks() {
    struct PausingDevice {
        can_stop: Arc<AtomicBool>,
        closes: Arc<AtomicUsize>,
    }
    impl DeviceHandoff for PausingDevice {
        fn quiesce(&mut self) -> bool {
            self.can_stop.load(Ordering::Acquire)
        }
        fn close(&mut self) {
            self.closes.fetch_add(1, Ordering::Relaxed);
        }
        fn open(&mut self, _: &GenerationSettings) -> bool {
            true
        }
    }
    for reason in 0..3 {
        let can_stop = Arc::new(AtomicBool::new(reason != 1));
        let closes = Arc::new(AtomicUsize::new(0));
        let device = |_: &str, _: &ResolvedNodeSettings| {
            Ok(Box::new(PausingDevice {
                can_stop: can_stop.clone(),
                closes: closes.clone(),
            }) as Box<dyn DeviceHandoff>)
        };
        let mut runtime = station_fixture::start(
            station_fixture::configuration(
                &[(PORT, "1000"), (SECOND, "2000")],
                &[
                    (
                        PORT,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "old"}}),
                    ),
                    (
                        SECOND,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "same"}}),
                    ),
                ],
            ),
            &Media,
            adapter,
            device,
            clock(),
        )
        .unwrap();
        let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let work = (reason == 0).then(|| runtime.node(PORT).unwrap().work().unwrap());
        let protected = (reason == 2).then(|| rx.acquire().unwrap());
        let result = station_fixture::reload(
            &mut runtime,
            station_fixture::configuration(
                &[(PORT, "1000"), (SECOND, "2000")],
                &[
                    (
                        PORT,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "new"}}),
                    ),
                    (
                        SECOND,
                        ResourceKind::Interface,
                        "",
                        json!({"audio": {"device_identifier": "same"}}),
                    ),
                ],
            ),
            &Media,
            adapter,
            device,
            clock(),
        );
        if reason == 0 {
            assert_eq!(result, Err(RuntimeError::Busy));
            assert!(runtime.reload_rollback_confirmed());
        } else {
            assert_eq!(result, Ok(()));
            assert!(!runtime.reload_rollback_confirmed());
            assert!(runtime.reload_pending());
            assert_eq!(runtime.poll_reload(clock()), Ok(false));
        }
        assert_eq!(
            station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
            "old"
        );
        assert_eq!(runtime.revision(), 1);
        assert_eq!(closes.load(Ordering::Relaxed), 0);
        assert!(runtime.node(SECOND).unwrap().work().unwrap().is_current());
        if reason == 1 {
            assert!(runtime.node(PORT).unwrap().work().is_none());
        }
        if reason == 2 {
            // The running RX block retains its generation. New TX blocks cannot enter.
            assert_eq!(protected.as_ref().unwrap().id(), 1);
            assert!(tx.acquire().is_none());
            assert!(
                runtime.node(PORT).unwrap().work().is_none(),
                "physical handoff admitted incumbent work while RX was draining"
            );
        }
        drop(protected);
        drop(work);
        can_stop.store(true, Ordering::Release);
        if reason == 0 {
            assert_eq!(rx.acquire().unwrap().id(), 1);
        } else {
            assert_eq!(runtime.poll_reload(clock()), Ok(true));
            assert_eq!(closes.load(Ordering::Relaxed), 1);
            assert_eq!(runtime.node(PORT).unwrap().work().unwrap().id(), 2);
            assert_eq!(
                station_fixture::selected_device(runtime.modular_configuration().unwrap(), PORT),
                "new"
            );
            assert_eq!(rx.acquire().unwrap().id(), 2);
            assert_eq!(tx.acquire().unwrap().id(), 2);
        }
        assert!(runtime.stop(0));
    }
}

pub(super) fn command_runtime(
    settings: serde_json::Value,
    definitions: &[(&str, &str, serde_json::Value)],
) -> Runtime<()> {
    command_runtime_media(PORT, settings, definitions, &Media)
}

#[test]
fn private_menu_accepts_only_exact_exit_and_caller_attachment() {
    use crate::link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource};

    let mut runtime = command_runtime(
        json!({"mappings": {
            "exit_voice_menu": {"command":"B", "action":"exit_voice_menu", "protected":false},
            "transceive": {"command":"C", "action":"connect", "protected":false}
        }}),
        &[],
    );
    let caller = PeerSignals::for_phone(
        PhoneSource::new(
            PhoneAccountId::new("voice").unwrap(),
            1,
            PhoneCallId::new([12; 16]).unwrap(),
            1,
            1,
        )
        .unwrap(),
    );
    assert!(caller.authenticate_phone());
    let reply = caller.reply_target();
    for (digits, source, expected) in [
        ("B", None, Some(true)),
        ("B", Some(&reply), Some(true)),
        ("B9", Some(&reply), None),
        ("C", None, None),
        ("C", Some(&reply), Some(false)),
        ("C2000", Some(&reply), None),
        ("*99", None, None),
        ("*99", Some(&reply), None),
        ("*70", Some(&reply), None),
        ("D123456", Some(&reply), None),
    ] {
        assert_eq!(
            runtime.voice_menu_command(PORT, digits, source, 1),
            expected,
            "{digits}"
        );
    }
    assert_eq!(
        runtime.voice_menu_command(SECOND, "B", Some(&reply), 1),
        None
    );
    assert!(runtime.stop(1));
}

#[test]
fn protected_menu_exit_checks_the_callers_own_unexpired_unlock() {
    use crate::{
        link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource},
        runtime::dtmf::DigitOutcome,
    };
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};

    let mut runtime = command_runtime(
        json!({"mappings": {
            "exit_voice_menu": {"command":"B", "action":"exit_voice_menu", "protected":true}
        }}),
        &[],
    );
    let digest = Argon2::default()
        .hash_password(b"1234", &SaltString::from_b64("c29tZXNhbHQ").unwrap())
        .unwrap()
        .to_string();
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .configure_admin(&digest, &digest, 20);
    let source = PhoneSource::new(
        PhoneAccountId::new("voice").unwrap(),
        1,
        PhoneCallId::new([13; 16]).unwrap(),
        1,
        1,
    )
    .unwrap();
    let caller = PeerSignals::for_phone(source.clone());
    assert!(caller.authenticate_phone());
    let reply = caller.reply_target();
    assert_eq!(runtime.voice_menu_command(PORT, "B", Some(&reply), 1), None);
    let mut completed = None;
    for digit in "*8001234#".chars() {
        completed =
            runtime
                .node(PORT)
                .unwrap()
                .links()
                .phone_digit(&source, digit, 10, reply.clone());
    }
    let Some(DigitOutcome::Mapped(unlock)) = completed else {
        panic!("completed unlock from authenticated call");
    };
    runtime
        .dispatch_mapping(
            PORT,
            unlock,
            RuntimeClock {
                now_ms: 10,
                ..clock()
            },
        )
        .unwrap();
    assert_eq!(runtime.voice_menu_command(PORT, "B", None, 29), None);
    assert_eq!(
        runtime.voice_menu_command(PORT, "B", Some(&reply), 29),
        Some(true)
    );
    assert_eq!(
        runtime.voice_menu_command(PORT, "B", Some(&reply), 30),
        None
    );
    assert!(runtime.stop(30));
}

#[test]
fn management_equipment_invocations_recheck_the_site_generation() {
    use crate::{
        command_language::{Action, CommandSource, Invocation, InvocationContext, ParameterOrigin},
        config::resources::candidate::ResourceScope,
        site::SiteCommand,
    };

    let mut runtime = command_runtime(json!({}), &[]);
    let generation = runtime.site_work(SITE).expect("active site generation");
    let scope = ResourceScope::Site(SITE.parse().unwrap());
    let acknowledge = || Action::Site(SiteCommand::AlarmAcknowledge("rack".into()));
    let invoke = |owner, generation, source, action| Invocation {
        context: InvocationContext {
            owner,
            generation,
            source,
            requires_grant: false,
            authorization: None,
        },
        action,
        parameter: None,
        origin: ParameterOrigin::Typed,
    };
    let manager = || CommandSource::Management("operator".into());
    let (target, effect) = runtime
        .management_invocation(
            invoke(scope, generation.clone(), manager(), acknowledge()),
            clock(),
        )
        .unwrap();
    assert_eq!(target, SITE);
    let links::LinkEffect::SiteCommand(SiteCommand::AlarmAcknowledge(name), permit) = effect else {
        panic!("site alarm acknowledgement");
    };
    assert_eq!(name, "rack");
    assert!(permit.current(Some(clock().now_ms)));
    assert!(!permit.rf_operator());

    for (source, action) in [
        (CommandSource::Host, acknowledge()),
        (CommandSource::Management(String::new()), acknowledge()),
        (manager(), Action::PadTest),
    ] {
        assert!(matches!(
            runtime
                .management_invocation(invoke(scope, generation.clone(), source, action), clock()),
            Err(RuntimeError::Rejected)
        ));
    }
    let unknown_site = ResourceScope::Site(SECOND.parse().unwrap());
    assert!(matches!(
        runtime.management_invocation(
            invoke(unknown_site, generation.clone(), manager(), acknowledge()),
            clock()
        ),
        Err(RuntimeError::MissingNode)
    ));
    let wrong_generation = runtime.node(PORT).unwrap().command_work().unwrap();
    assert!(matches!(
        runtime.management_invocation(
            invoke(scope, wrong_generation, manager(), acknowledge()),
            clock()
        ),
        Err(RuntimeError::Rejected)
    ));
    assert!(runtime.stop(0));
}

fn command_runtime_media(
    local: &str,
    settings: serde_json::Value,
    definitions: &[(&str, &str, serde_json::Value)],
    media: &dyn NativeMediaPreparer,
) -> Runtime<()> {
    command_runtime_media_settings(local, false, None, settings, definitions, media)
}

fn command_runtime_media_settings(
    local: &str,
    immediate_full_duplex: bool,
    radio: Option<crate::remote_base_command::RemoteCommandConfiguration>,
    settings: serde_json::Value,
    definitions: &[(&str, &str, serde_json::Value)],
    media: &dyn NativeMediaPreparer,
) -> Runtime<()> {
    let mut resources = vec![
        (local, ResourceKind::Command, "", settings),
        (
            local,
            ResourceKind::Allstarlink,
            "",
            json!({"node_number":1000}),
        ),
    ];
    for (kind, key, settings) in definitions {
        let kind = ResourceKind::catalog()
            .find(|k| k.as_str() == *kind)
            .expect("registered fixture kind");
        resources.push((local, kind, *key, settings.clone()));
    }
    if immediate_full_duplex {
        resources.extend([
            (
                local,
                ResourceKind::Radio,
                "",
                json!({"duplex_mode":"full"}),
            ),
            (
                local,
                ResourceKind::RxSignaling,
                "",
                json!({"timing":{"kerchunk_max_ms":0}}),
            ),
            (
                local,
                ResourceKind::TxSignaling,
                "",
                json!({"ptt":{"timing":{"hang_ms":0}}}),
            ),
        ]);
    }
    station_fixture::start(
        station_fixture::configuration(&[(local, "North")], &resources),
        media,
        |name, settings| {
            let mut prepared = adapter(name, settings)?;
            prepared.remote_commands = radio.clone();
            Ok(prepared)
        },
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap()
}

#[test]
fn registered_dtmf_completion_reaches_the_actual_link_owner() {
    use crate::runtime::dtmf::{DigitEvent, DigitOutcome};
    let mut runtime = command_runtime(
        serde_json::json!({"terminator":"D","inactivity_timeout_ms":17,
                "mappings":{"dial":{"command":"A*","protected":false,"action":"connect"}}}),
        &[],
    );
    for boundary in [
        DigitEvent::Digit {
            digit: 'D',
            now_ms: 9,
        },
        DigitEvent::Unkey { now_ms: 9 },
        DigitEvent::Digit {
            digit: '\0',
            now_ms: 17,
        },
    ] {
        for digit in "A*00123".chars() {
            assert!(
                runtime
                    .digit(PORT, DigitEvent::Digit { digit, now_ms: 0 })
                    .is_none()
            );
        }
        assert!(
            runtime
                .digit(
                    PORT,
                    DigitEvent::Digit {
                        digit: '\0',
                        now_ms: 16
                    }
                )
                .is_none()
        );
        let Some(DigitOutcome::Mapped(input)) = runtime.digit(PORT, boundary) else {
            panic!("one completed mapping")
        };
        let effect = runtime.dispatch_mapping(PORT, input, clock()).unwrap();
        let crate::runtime::links::LinkEffect::Connect(attempt) = effect else {
            panic!("domain dial")
        };
        assert_eq!(attempt.remote(), "00123");
        assert!(attempt.local_receiver());
        assert!(attempt.phone_reply().is_none());
        runtime.node(PORT).unwrap().links().cancel_connect(attempt);
        assert!(runtime.digit(PORT, boundary).is_none());
    }
    for digit in "789D".chars() {
        assert!(
            runtime
                .digit(PORT, DigitEvent::Digit { digit, now_ms: 19 })
                .is_none()
        );
    }
    assert!(runtime.stop(20));
}

#[test]
fn registered_startup_waits_for_nested_injected_input_and_domain_admission() {
    use crate::command_language::MacroOutcome;
    use crate::runtime::links::LinkEffect;
    use serde_json::json;
    let mut runtime = command_runtime(
        json!({"inactivity_timeout_ms":17,"mappings":{
        "dial":{"command":"A","action":"connect","protected":false}}}),
        &[
            (
                "macro",
                "root",
                json!({"actions":[{"action":"call_macro","macro":"child"},{"action":"disconnect","parameter":"00123"}]}),
            ),
            (
                "macro",
                "child",
                json!({"actions":[{"action":"pause","timing":{"duration_ms":8}},{"action":"execute_dtmf","digits":"A00123"}]}),
            ),
            (
                "event",
                "boot",
                json!({"start":{"at":"controller_start","macro":"root"}}),
            ),
        ],
    );
    let tick = |delta| RuntimeClock {
        now_ms: clock().now_ms + delta,
        ..clock()
    };
    for delta in [0, 7, 8, 24] {
        assert!(
            runtime
                .advance_commands(PORT, tick(delta))
                .unwrap()
                .is_none()
        );
    }
    let Some((LinkEffect::Connect(dial), receipt)) =
        runtime.advance_commands(PORT, tick(25)).unwrap()
    else {
        panic!("nested dial")
    };
    assert_eq!(dial.remote(), "00123");
    assert!(runtime.advance_commands(PORT, tick(26)).unwrap().is_none());
    assert!(runtime.finish_connect(PORT, dial, true, tick(27)).unwrap());
    receipt.settle(true);
    let Some((LinkEffect::Detach(names), receipt)) =
        runtime.advance_commands(PORT, tick(28)).unwrap()
    else {
        panic!("outer disconnect")
    };
    assert_eq!(names, ["00123"]);
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, tick(29)).unwrap().is_none());
    let node = runtime.node(PORT).unwrap();
    assert_eq!(
        node.take_command_completion().unwrap().outcome,
        MacroOutcome::Completed
    );
    assert!(runtime.advance_commands(PORT, tick(30)).unwrap().is_none());
    runtime.peer_detached(PORT, "00123", 1031);
    assert!(runtime.stop(1031));
}

#[test]
fn authenticated_reverse_phone_connects_and_pauses_permanent_links_while_muted() {
    use crate::{
        link::{
            Mode, PeerIdentity, PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource, ProtocolId,
        },
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };

    const TIMEOUT_MS: u64 = 5000;
    let mut runtime = command_runtime(
        json!({"inactivity_timeout_ms":TIMEOUT_MS}),
        &[(
            "permanent-group",
            "network",
            json!({"group_name":"Fixture Network","remote_node":["506315"]}),
        )],
    );
    let mut now = clock();
    let (_, LinkEffect::Connect(group)) = runtime.next_link().unwrap() else {
        panic!("expected permanent-group dial");
    };
    assert_eq!(group.remote(), "506315");
    assert_eq!(runtime.finish_connect(PORT, group, true, now), Ok(true));

    let source = PhoneSource::new(
        PhoneAccountId::new("account").unwrap(),
        1,
        PhoneCallId::new([3; 16]).unwrap(),
        1,
        1,
    )
    .unwrap();
    let call = PeerSignals::for_reverse_phone(source.clone());
    assert!(call.authenticate_phone());
    let reply = call.reply_target();
    let identity = PeerIdentity::parse(ProtocolId::Phone, &source.call_id().to_string()).unwrap();
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .attach_ingress(identity.clone(), reply.clone())
        .unwrap();

    let enter = |runtime: &mut Runtime, now: &mut RuntimeClock, digits: &str| {
        let links = runtime.node(PORT).unwrap().links();
        let mut completed = None;
        for digit in digits.chars() {
            // A symbol just before the configured deadline rearms collection.
            now.now_ms += TIMEOUT_MS - 1;
            assert!(
                links
                    .expire_connection_digits(&reply, now.now_ms)
                    .is_empty()
            );
            completed = links.phone_digit(&source, digit, now.now_ms, reply.clone());
            assert_eq!(completed.is_some(), digit == '#');
        }
        let Some(DigitOutcome::Mapped(input)) = completed else {
            panic!("expected the completed caller command");
        };
        runtime.dispatch_mapping(PORT, input, *now).unwrap()
    };
    let LinkEffect::Connect(newsline) = enter(&mut runtime, &mut now, "*3506316#") else {
        panic!("expected transceive dial");
    };
    assert_eq!(newsline.remote(), "506316");
    assert_eq!(newsline.mode(), Mode::TRANSCEIVE);
    assert_eq!(newsline.phone_reply(), Some(&reply));
    assert!(!newsline.permanent());
    assert_eq!(runtime.finish_connect(PORT, newsline, true, now), Ok(true));

    let LinkEffect::PrivateDetach {
        remotes: removed,
        reply: target,
    } = enter(&mut runtime, &mut now, "*806#")
    else {
        panic!("expected the permanent group to pause with a caller-only response");
    };
    assert_eq!(target, reply);
    assert_eq!(removed, ["506315"]);
    runtime.peer_detached(PORT, &removed[0], now.now_ms);
    let links = runtime.node(PORT).unwrap().links();
    let peers = links.manager().snapshot();
    assert!(
        peers
            .iter()
            .any(|peer| peer.name == "506316" && !peer.ended && !peer.retrying)
    );
    assert!(
        peers
            .iter()
            .any(|peer| peer.name == "506315" && peer.paused)
    );
    assert!(
        links
            .ingress_receive_status()
            .any(|(peer, state)| peer == &identity && state.muted)
    );
    links.ended("506316");
    runtime.peer_detached(PORT, "506316", now.now_ms);
    assert!(runtime.stop(now.now_ms));
}

#[test]
fn reverse_phone_zero_returns_only_the_attached_caller_to_the_private_menu() {
    use crate::{
        link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource},
        runtime::{
            dtmf::{DigitEvent, DigitOutcome},
            links::LinkEffect,
        },
    };

    let mut runtime = command_runtime(
        json!({"terminator":"D","inactivity_timeout_ms":5000,"mappings":{
            "voice_menu":{"command":"A"},"exit_voice_menu":{"command":"B"}
        }}),
        &[],
    );
    let mut now = clock();
    let source = PhoneSource::new(
        PhoneAccountId::new("account").unwrap(),
        1,
        PhoneCallId::new([3; 16]).unwrap(),
        1,
        1,
    )
    .unwrap();
    let call = PeerSignals::for_reverse_phone(source.clone());
    assert!(call.authenticate_phone());
    let reply = call.reply_target();

    let collect = |runtime: &mut Runtime, digits: &str, now: &mut RuntimeClock| {
        let links = runtime.node(PORT).unwrap().links();
        for symbol in digits.chars() {
            now.now_ms += 1;
            let outcome = links.phone_digit(&source, symbol, now.now_ms, reply.clone());
            if outcome.is_some() {
                assert_eq!(symbol, 'D', "the prefix alone must never complete");
                return outcome;
            }
        }
        None
    };
    call.set_reverse_phone_attachment(false);
    for (digits, private) in [
        ("AD", true),
        ("BD", true),
        ("*3D", true),
        ("*32000D", false),
    ] {
        let Some(DigitOutcome::Mapped(input)) = collect(&mut runtime, digits, &mut now) else {
            panic!("expected a completed caller command for {digits}");
        };
        assert_eq!(input.phone_reply(), Some(&reply));
        assert_eq!(input.private_phone_control(), private, "{digits}");
    }
    assert!(
        runtime
            .digit(
                PORT,
                DigitEvent::Digit {
                    digit: 'A',
                    now_ms: now.now_ms
                }
            )
            .is_none()
    );
    let Some(DigitOutcome::Mapped(receiver)) =
        runtime.digit(PORT, DigitEvent::Unkey { now_ms: now.now_ms })
    else {
        panic!("expected the same remapped menu command from the receiver");
    };
    assert!(receiver.local_receiver());
    assert!(!receiver.private_phone_control());
    assert!(collect(&mut runtime, "*0D", &mut now).is_none());
    call.set_reverse_phone_attachment(true);
    assert!(collect(&mut runtime, "*01D", &mut now).is_none());
    assert!(collect(&mut runtime, "*0", &mut now).is_none());
    let explicit = collect(&mut runtime, "D", &mut now).expect("configured terminator");
    assert!(collect(&mut runtime, "*0", &mut now).is_none());
    now.now_ms += 5000;
    let expired = runtime
        .node(PORT)
        .unwrap()
        .links()
        .expire_connection_digits(&reply, now.now_ms);

    assert_eq!(expired.len(), 1, "inactivity completes the exact command");
    for outcome in std::iter::once(explicit).chain(expired) {
        let DigitOutcome::Mapped(input) = outcome else {
            panic!("expected a completed reverse-patch command");
        };
        let LinkEffect::VoiceMenu(false, permit) =
            runtime.dispatch_mapping(PORT, input, now).unwrap()
        else {
            panic!("expected the private voice menu");
        };
        assert_eq!(permit.phone_reply(), Some(&reply));
    }
    assert!(reply.phone_authenticated());
}

#[test]
fn registered_mute_tracks_exact_sources_and_keeps_phone_commands_live() {
    use crate::{
        command_language::prepare_runtime_action,
        link::{PeerIdentity, PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource, ProtocolId},
        runtime::dtmf::DigitOutcome,
    };
    use serde_json::json;
    let mut runtime = command_runtime(json!({}), &[]);
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let toggle = |rt: &mut Runtime<()>, action| {
        let p = prepare_runtime_action(&action).unwrap();
        rt.management_action(port, "management", &p, clock())
            .map(|_| ())
    };
    let asl = PeerSignals::new();
    let echo = PeerSignals::new();
    let phone = PhoneSource::new(
        PhoneAccountId::new("acct").unwrap(),
        1,
        PhoneCallId::new([3; 16]).unwrap(),
        1,
        1,
    )
    .unwrap();
    let call = PeerSignals::for_reverse_phone(phone.clone());
    assert!(call.authenticate_phone());
    for (alias, sig) in [("2000", &asl), ("3000123", &echo)] {
        runtime.incoming(PORT, alias, true).unwrap();
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .attach_ingress(
                PeerIdentity::from_operator(alias).unwrap(),
                sig.reply_target(),
            )
            .unwrap();
    }
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .attach_ingress(
            PeerIdentity::parse(ProtocolId::Phone, &phone.call_id().to_string()).unwrap(),
            call.reply_target(),
        )
        .unwrap();
    let caller_toggle = |runtime: &mut Runtime<()>| {
        let cmds = runtime.node(PORT).unwrap().links();
        let mut out = None;
        for digit in "*99#".chars() {
            out = cmds.phone_digit(&phone, digit, clock().now_ms, call.reply_target());
        }
        let Some(DigitOutcome::Mapped(input)) = out else {
            panic!("actual authenticated caller")
        };
        let retry = input.clone();
        let effect = runtime.dispatch_mapping(PORT, input, clock()).unwrap();
        assert!(runtime.dispatch_mapping(PORT, retry, clock()).is_err());
        let crate::runtime::links::LinkEffect::PrivatePhoneResult(target, result) = effect else {
            panic!("expected private mute confirmation");
        };
        use crate::messages::OperationResult;
        assert_eq!(target, call.reply_target());
        assert_eq!(
            result,
            if call.rx_muted() {
                OperationResult::CallerMuted
            } else {
                OperationResult::CallerUnmuted
            }
        );
    };
    assert!(call.rx_muted());
    let redirected = PeerSignals::redirected(&call.reply_target());
    toggle(
        &mut runtime,
        json!({"action":"rx_mute_toggle","target":"phone_patch","parameter":phone.call_id().to_string()}),
    )
    .unwrap();
    for _ in 0..2 {
        toggle(
            &mut runtime,
            json!({"action":"rx_mute_toggle","target":"peers"}),
        )
        .unwrap();
    }
    assert!(call.rx_muted() && redirected.rx_muted());
    assert!(!asl.rx_muted() && !echo.rx_muted());
    caller_toggle(&mut runtime);
    assert!(!call.rx_muted() && !redirected.rx_muted());
    toggle(
        &mut runtime,
        json!({"action":"rx_mute_toggle","target":"peers","link_type":"echolink"}),
    )
    .unwrap();
    assert!(echo.rx_muted() && !asl.rx_muted() && !call.rx_muted());
    for expected in [true, false] {
        toggle(
            &mut runtime,
            json!({"action":"rx_mute_toggle","target":"peers"}),
        )
        .unwrap();
        assert_eq!(
            (asl.rx_muted(), echo.rx_muted(), call.rx_muted()),
            (expected, expected, expected)
        );
    }
    toggle(
        &mut runtime,
        json!({"action":"rx_mute_toggle","target":"peer","parameter":"2000"}),
    )
    .unwrap();
    assert!(asl.rx_muted() && !echo.rx_muted());
    for expected in [true, false] {
        caller_toggle(&mut runtime);
        assert_eq!(call.rx_muted(), expected);
        assert!(asl.rx_muted());
    }
    call.end();
    assert!(
        toggle(
            &mut runtime,
            json!({"action":"rx_mute_toggle","target":"phone_patch"})
        )
        .is_err()
    );
    toggle(
        &mut runtime,
        json!({"action":"rx_mute_toggle","target":"port"}),
    )
    .unwrap();
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut txg = tx.acquire().unwrap();
    assert!(!txg.state().controller.admits_local_receive(true));
    assert!(!txg.state().controller.admits_local_receive(false));
    toggle(
        &mut runtime,
        json!({"action":"rx_mute_toggle","target":"port"}),
    )
    .unwrap();
    assert!(txg.state().controller.admits_local_receive(true));
    assert!(!txg.state().controller.admits_local_receive(false));
    drop(txg);
    for (name, sig) in [("2000", asl), ("3000123", echo)] {
        sig.end();
        runtime.node(PORT).unwrap().links().ended(name);
        runtime.peer_detached(PORT, name, clock().now_ms);
    }
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn aggregate_receive_mute_gates_attached_phone_and_network_audio_and_keying() {
    use crate::{
        audio::LinkAudioQueue,
        command_language::prepare_runtime_action,
        controller::{ControllerSettings, CourtesySettings, NodeController},
        link::{
            AudioPeer, LinkAudio, Mode, PeerIdentity, PeerInput, PeerSignals, PhoneAccountId,
            PhoneCallId, PhoneSource, ProtocolId, SourcePosition,
        },
    };
    use serde_json::json;

    struct Input(Arc<PeerSignals>, f32);
    impl PeerInput for Input {
        fn source_rate(&self) -> u32 {
            48_000
        }
        fn signals(&self) -> &PeerSignals {
            &self.0
        }
        fn available(&self) -> u64 {
            4
        }
        fn finite_playout(&self) -> Option<bool> {
            Some(true)
        }
        fn render(&mut self, output: &mut [f32]) -> Option<usize> {
            output.fill(self.1);
            Some(output.len())
        }
    }

    let mut runtime = command_runtime(json!({}), &[]);
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    runtime.incoming(PORT, "2000", true).unwrap();
    let peer = Arc::new(PeerSignals::new());
    let make_call = |id: u8| {
        PhoneSource::new(
            PhoneAccountId::new("account").unwrap(),
            1,
            PhoneCallId::new([id; 16]).unwrap(),
            u64::from(id),
            u64::from(id),
        )
        .unwrap()
    };
    let incoming_id = make_call(1);
    let incoming = Arc::new(PeerSignals::for_phone(incoming_id.clone()));
    assert!(incoming.authenticate_phone());
    let outgoing_id = make_call(2);
    let outgoing = Arc::new(PeerSignals::for_outgoing_phone(outgoing_id.clone()));
    assert!(!outgoing.authenticate_phone());
    assert!(outgoing.reply_target().phone_media_allowed());
    let detached = PeerSignals::for_phone(make_call(3));
    assert!(detached.authenticate_phone());
    let private_id = make_call(4);
    let private = PeerSignals::for_phone(private_id.clone());

    let phone_identity = |source: &PhoneSource| {
        PeerIdentity::parse(ProtocolId::Phone, &source.call_id().to_string()).unwrap()
    };
    let mut attach = |identity, signal: &PeerSignals| {
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .attach_ingress(identity, signal.reply_target())
    };
    attach(PeerIdentity::from_operator("2000").unwrap(), &peer).unwrap();
    attach(phone_identity(&incoming_id), &incoming).unwrap();
    attach(phone_identity(&outgoing_id), &outgoing).unwrap();
    assert_eq!(
        attach(phone_identity(&private_id), &private),
        Err(crate::link::AdmissionError::Denied)
    );

    // The media-only recipient still cannot collect a call-scoped command.
    assert!(!outgoing.reply_target().phone_authenticated());
    for digit in "*99#".chars() {
        assert!(
            runtime
                .node(PORT)
                .unwrap()
                .links()
                .phone_digit(&outgoing_id, digit, clock().now_ms, outgoing.reply_target())
                .is_none()
        );
    }

    let mut peers = Vec::new();
    let mut outputs = Vec::new();
    for (signal, phone, level) in [
        (&peer, None, 0.0625),
        (&incoming, Some(&incoming_id), 0.125),
        (&outgoing, Some(&outgoing_id), 0.25),
    ] {
        let (writer, output) = LinkAudioQueue::new(960, 4).unwrap().into_endpoints();
        let input = Input(Arc::clone(signal), level);
        peers.push(
            match phone {
                Some(source) => AudioPeer::for_phone(
                    source,
                    &signal.reply_target(),
                    Mode::phone(true),
                    input,
                    writer,
                    4,
                ),
                None => AudioPeer::new("2000", Mode::TRANSCEIVE, input, writer, 4, 0),
            }
            .unwrap(),
        );
        outputs.push(output);
    }
    let (mut mixer, mut dispatch) = LinkAudio::new(peers, 4).unwrap();
    let (mut controller, _) = NodeController::new(
        ControllerSettings {
            hang_ms: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let toggle =
        prepare_runtime_action(&json!({"action":"rx_mute_toggle","target":"peers"})).unwrap();
    for (index, muted) in [false, true, false].into_iter().enumerate() {
        if index != 0 {
            runtime
                .management_action(port, "management", &toggle, clock())
                .unwrap();
        }
        for signal in [&peer, &incoming, &outgoing] {
            assert_eq!(signal.rx_muted(), muted);
            signal.publish_pcm();
            signal.set_radio_keyed(true);
            assert!(signal.radio_keyed());
            assert_eq!(signal.output_radio_keyed(signal.receive_epoch()), !muted);
        }
        assert!(!detached.rx_muted() && !private.rx_muted());

        let mut rf = [0.0; 4];
        assert_eq!(
            mixer
                .process(&mut controller, false, &mut rf, SourcePosition::default())
                .unwrap(),
            !muted
        );
        assert_eq!(rf, [if muted { 0.0 } else { 0.4375 }; 4]);
        dispatch.dispatch(1);
        for (output, mixed) in outputs.iter_mut().zip([0.375, 0.3125, 0.1875]) {
            let mut programme = [0.0; 4];
            assert_eq!(output.read_span(&mut programme).is_some(), !muted);
            assert_eq!(programme, [if muted { 0.0 } else { mixed }; 4]);
        }
    }
    for signal in [&peer, &incoming, &outgoing] {
        signal.end();
    }
    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", clock().now_ms);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn registered_protected_macro_expiry_cancels_before_its_nested_dial() {
    use crate::{
        command_language::MacroOutcome,
        runtime::dtmf::{DigitEvent, DigitOutcome},
    };
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
    use serde_json::json;
    let mut runtime = command_runtime(
        json!({"mappings":{
            "secured":{"command":"B","action":"call_macro","macro":"outer","protected":true}
        }}),
        &[
            (
                "macro",
                "outer",
                json!({"actions":[{"action":"call_macro","macro":"inner"}]}),
            ),
            (
                "macro",
                "inner",
                json!({"actions":[{"action":"pause","timing":{"duration_ms":25}},{"action":"connect","parameter":"00200"}]}),
            ),
        ],
    );
    let tick = |ms| RuntimeClock {
        now_ms: clock().now_ms + ms,
        ..clock()
    };
    let digest = Argon2::default()
        .hash_password(b"1234", &SaltString::from_b64("c29tZXNhbHQ").unwrap())
        .unwrap()
        .to_string();
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .configure_admin(&digest, &digest, 20);
    let enter = |rt: &mut Runtime<()>, digits: &str, ms| {
        let mut output = None;
        for digit in digits.chars() {
            output = rt.digit(
                PORT,
                DigitEvent::Digit {
                    digit,
                    now_ms: tick(ms).now_ms,
                },
            );
        }
        output
    };
    assert!(enter(&mut runtime, "B#", 0).is_none());
    for (digits, t) in [("*8001234#", 0), ("B#", 1)] {
        let Some(DigitOutcome::Mapped(input)) = enter(&mut runtime, digits, t) else {
            panic!("mapped")
        };
        runtime.dispatch_mapping(PORT, input, tick(t)).unwrap();
    }
    assert!(runtime.advance_commands(PORT, tick(1)).unwrap().is_none());
    assert!(runtime.advance_commands(PORT, tick(26)).unwrap().is_none());
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        MacroOutcome::Cancelled
    );
    assert!(runtime.stop(tick(27).now_ms));
}

#[test]
fn prepared_station_binds_the_complete_administration_record_before_publication() {
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
    let port = PORT.parse().unwrap();
    let config = station_fixture::configuration(
        &[(PORT, "North")],
        &[
            (PORT, ResourceKind::Command, "", json!({})),
            (
                PORT,
                ResourceKind::Allstarlink,
                "",
                json!({"node_number":1000}),
            ),
        ],
    );
    let mut runtime = Runtime::idle();
    let mut candidate = runtime
        .prepare_configuration(
            Arc::clone(&config),
            &Media,
            |id, settings| Ok((adapter(&id.to_string(), settings)?, true)),
            |_, _| Ok(Box::new(Device(Default::default())) as Box<dyn DeviceHandoff>),
            clock(),
        )
        .unwrap();
    let digest = Argon2::default()
        .hash_password(b"1234", &SaltString::from_b64("c29tZXNhbHQ").unwrap())
        .unwrap()
        .to_string();
    assert_eq!(
        candidate.bind_admin(port, Some("incomplete"), Some(&digest)),
        Err(RuntimeError::Preparation)
    );
    candidate
        .bind_admin(port, Some(&digest), Some(&digest))
        .unwrap();
    runtime.adopt_configuration(candidate, clock()).unwrap();
    assert!(!runtime.reload_pending());
    runtime.confirm_station_replacements(&config).unwrap();
    assert!(enter_mapping(&mut runtime, PORT, None, "*8001234#", 1000).is_ok());
    let links::LinkEffect::SiteCommand(_, permit) =
        enter_mapping(&mut runtime, PORT, None, "*910#", 1001).unwrap()
    else {
        panic!("expected a protected site command from the configured station");
    };
    assert!(permit.current(Some(1001)));
    assert_eq!(permit.clone(), permit);
    assert_eq!(format!("{permit:?}"), "ActionPermit");
    assert!(runtime.stop(1002));
}

#[test]
fn registered_keypad_uses_distinct_lock_and_unlock_codes_for_a_pending_permit() {
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};

    let mut runtime = command_runtime(json!({}), &[]);
    let salt = SaltString::from_b64("c29tZXNhbHQ").unwrap();
    let digest = |code: &[u8]| {
        Argon2::default()
            .hash_password(code, &salt)
            .unwrap()
            .to_string()
    };
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .configure_admin(&digest(b"1234"), &digest(b"5678"), 100);

    for (i, (digits, accepted, stays_unlocked)) in [
        ("*8011234#", false, true),
        ("*8005678#", false, false),
        ("*8015678#", true, false),
    ]
    .into_iter()
    .enumerate()
    {
        let now = 1000 + 200 * i as u64;
        enter_mapping(&mut runtime, PORT, None, "*8001234#", now).unwrap();
        let links::LinkEffect::SiteCommand(_, permit) =
            enter_mapping(&mut runtime, PORT, None, "*910#", now + 1).unwrap()
        else {
            panic!("expected a pending RF site command");
        };
        assert!(permit.current(Some(now + 1)));
        let result = enter_mapping(&mut runtime, PORT, None, digits, now + 2);
        if accepted {
            assert!(matches!(result, Ok(links::LinkEffect::None)));
        } else {
            assert!(matches!(result, Err(RuntimeError::Rejected)));
        }
        assert_eq!(permit.current(Some(now + 2)), stays_unlocked);
        assert_eq!(permit.current(Some(now + 99)), stays_unlocked);
        assert!(!permit.current(Some(now + 100)));
    }
    assert!(runtime.stop(1500));
}

#[test]
fn service_control_requires_a_direct_mapping_and_its_own_live_grant() {
    use crate::{
        command_language::{MacroOutcome, ServiceAction, prepare_runtime_action},
        link::{PeerIdentity, PeerSignals},
        runtime::links::LinkEffect,
    };
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
    let mut runtime = command_runtime(
        json!({"mappings":{
            "reboot_system":{"protected":false},
            "inject":{"command":"A","action":"call_macro","macro":"injected","protected":false}
        }}),
        &[(
            "macro",
            "injected",
            json!({"actions":[{"action":"execute_dtmf","digits":"*803#"}]}),
        )],
    );
    let digest = Argon2::default()
        .hash_password(b"1234", &SaltString::from_b64("c29tZXNhbHQ").unwrap())
        .unwrap()
        .to_string();
    let peer = PeerSignals::new();
    let reply = peer.reply_target();
    runtime.incoming(PORT, "2000", true).unwrap();
    let links = runtime.node(PORT).unwrap().links();
    links.configure_admin(&digest, &digest, 100);
    links
        .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), reply.clone())
        .unwrap();
    assert!(enter_mapping(&mut runtime, PORT, None, "*803#", 1000).is_err());
    enter_mapping(&mut runtime, PORT, None, "*8001234#", 1001).unwrap();
    assert!(enter_mapping(&mut runtime, PORT, Some(&reply), "*803#", 1002).is_err());
    let LinkEffect::Service(ServiceAction::RestartController, receiver_permit) =
        enter_mapping(&mut runtime, PORT, None, "*802#", 1002).unwrap()
    else {
        panic!("unlocked receiver restart")
    };
    assert!(receiver_permit.current(Some(1100)));
    assert!(!receiver_permit.current(Some(1101)));

    let LinkEffect::CommandQueued(response) =
        enter_mapping(&mut runtime, PORT, None, "A#", 1003).unwrap()
    else {
        panic!("queued injected digits")
    };
    assert!(
        runtime
            .advance_commands(
                PORT,
                RuntimeClock {
                    now_ms: 1003,
                    ..clock()
                }
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(response.outcome(), Some(MacroOutcome::Rejected));
    let direct = prepare_runtime_action(&json!({"action":"reboot_system"})).unwrap();
    let port = PORT.parse().unwrap();
    assert!(
        runtime
            .management_action(port, "operator", &direct, clock())
            .is_err()
    );
    enter_mapping(&mut runtime, PORT, None, "*801#", 1004).unwrap();
    assert!(!receiver_permit.current(Some(1004)));

    enter_mapping(&mut runtime, PORT, Some(&reply), "*8001234#", 1005).unwrap();
    let LinkEffect::Service(ServiceAction::RebootSystem, peer_permit) =
        enter_mapping(&mut runtime, PORT, Some(&reply), "*803#", 1006).unwrap()
    else {
        panic!("unlocked connection reboot")
    };
    assert!(peer_permit.current(Some(1006)));
    peer.end();
    assert!(!peer_permit.current(Some(1006)));
    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", 1007);
    assert!(runtime.stop(1007));
}

#[test]
fn registered_direct_injection_uses_a_private_collector_and_monotonic_deadline() {
    use crate::{
        command_language::{MacroOutcome, prepare_runtime_action},
        runtime::links::LinkEffect,
    };
    use serde_json::json;
    let mut runtime = command_runtime(
        json!({"inactivity_timeout_ms":10,"mappings":{
        "dial":{"command":"A","action":"connect","protected":false}}}),
        &[],
    );
    let action =
        prepare_runtime_action(&json!({"action":"execute_dtmf","digits":"A0002"})).unwrap();
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let tick = |ms| RuntimeClock {
        now_ms: clock().now_ms + ms,
        ..clock()
    };
    let (_, effect) = runtime
        .management_action(port, "operator", &action, clock())
        .unwrap();
    assert!(matches!(effect, LinkEffect::CommandQueued(_)));
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    assert!(
        runtime
            .advance_commands(
                PORT,
                RuntimeClock {
                    wall_seconds: -1,
                    civil: None,
                    ..tick(9)
                }
            )
            .unwrap()
            .is_none()
    );
    let Some((LinkEffect::Connect(dial), receipt)) = runtime
        .advance_commands(
            PORT,
            RuntimeClock {
                wall_seconds: -1,
                civil: None,
                ..tick(10)
            },
        )
        .unwrap()
    else {
        panic!("injected dial")
    };
    assert_eq!(dial.remote(), "0002");
    runtime.node(PORT).unwrap().links().cancel_connect(dial);
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, tick(11)).unwrap().is_none());
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        MacroOutcome::Completed
    );
    assert!(runtime.stop(tick(12).now_ms));
}

#[test]
fn registered_account_rejects_numeric_self_aliases_under_a_private_owner() {
    use crate::command_language::prepare_runtime_action;
    use crate::link::AdmissionError;
    use serde_json::json;
    let local = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let mut runtime = command_runtime_media(local, json!({}), &[], &Media);
    assert_eq!(runtime.network_owner(""), None);
    assert_eq!(runtime.network_owner("North"), None);
    for target in ["1000", "01000", "0001000"] {
        assert_eq!(runtime.network_owner(target), Some(local));
        let request =
            prepare_runtime_action(&json!({"action":"connect","parameter":target})).unwrap();
        assert!(matches!(
            runtime.management_action(local.parse().unwrap(), "operator", &request, clock()),
            Err(RuntimeError::Link(AdmissionError::Loop))
        ));
        assert!(matches!(
            runtime.incoming(local, target, true),
            Err(RuntimeError::Link(AdmissionError::Loop))
        ));
    }
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn receiver_message_routing_follows_the_outbound_link_through_loss_and_retry() {
    use crate::runtime::links::LinkEffect;

    let spoken = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({"mappings":{
            "peer-report":{"command":"A","action":"message","message":"Link report","destination":"peers","protected":false},
            "all-report":{"command":"B","action":"message","message":"Station report","destination":"local_and_links","protected":false}
        }}),
        &[],
        &CapturingMedia(spoken.clone()),
    );
    let dial = crate::command_language::prepare_runtime_action(
        &json!({"action":"connect","parameter":"2000"}),
    )
    .unwrap();
    let (_, LinkEffect::Connect(attempt)) = runtime
        .management_action(PORT.parse().unwrap(), "operator", &dial, clock())
        .unwrap()
    else {
        panic!("expected a transceive dial");
    };
    assert!(
        runtime
            .finish_connect(PORT, attempt, true, clock())
            .unwrap()
    );
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut owner = tx.acquire().unwrap();
    let mut rf_hears_report = || {
        let mut output = vec![0.0; 48_000];
        owner
            .state()
            .controller
            .process_audio(false, false, &[], &mut output);
        output.iter().any(|sample| (*sample - 0.25).abs() < 0.001)
    };
    let peer_report = |runtime: &mut Runtime, now_ms| {
        assert!(matches!(
            enter_mapping(runtime, PORT, None, "A#", now_ms),
            Ok(LinkEffect::None)
        ));
    };

    peer_report(&mut runtime, 1001);
    assert_eq!(*spoken.lock().unwrap(), ["Link report"]);
    assert!(!rf_hears_report());

    runtime.node(PORT).unwrap().links().ended("2000");
    peer_report(&mut runtime, 1002);
    runtime.peer_detached(PORT, "2000", 1003);
    assert!(
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .manager()
            .snapshot()
            .iter()
            .any(|peer| peer.name == "2000" && peer.retrying)
    );
    peer_report(&mut runtime, 1004);
    assert_eq!(*spoken.lock().unwrap(), ["Link report"]);

    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "B#", 1005),
        Ok(LinkEffect::None)
    ));
    assert_eq!(*spoken.lock().unwrap(), ["Link report", "Station report"]);
    assert!(rf_hears_report());
    drop(owner);
    assert!(runtime.stop(1006));
}

#[test]
fn registered_command_message_uses_the_port_recipe_and_queue_before_the_next_dial() {
    use crate::{command_language::prepare_runtime_action, runtime::links::LinkEffect};
    use serde_json::json;
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "message",
                "report",
                json!({"locales":{"en-US":{"text":"Ready","tts":"Ready","morse":"OK"}}}),
            ),
            (
                "macro",
                "order",
                json!({"actions":[{"action":"message","message":"{ report }","destination":"local"},{"action":"connect","parameter":"0099"}]}),
            ),
        ],
        &CapturingMedia(log.clone()),
    );
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let submit = |rt: &mut Runtime<()>, payload| {
        let action = prepare_runtime_action(&payload).unwrap();
        rt.management_action(port, "operator", &action, clock())
            .unwrap();
    };
    submit(
        &mut runtime,
        json!({"action":"message","message":"{ report }","destination":"peers"}),
    );
    assert!(log.lock().unwrap().is_empty());
    submit(&mut runtime, json!({"action":"call_macro","macro":"order"}));
    let Some((LinkEffect::None, admitted)) = runtime.advance_commands(PORT, clock()).unwrap()
    else {
        panic!("queued report")
    };
    assert_eq!(*log.lock().unwrap(), ["Ready"]);
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut owner = tx.acquire().unwrap();
    let mut output = [0.0; 16_000];
    owner
        .state()
        .controller
        .process_audio(false, false, &[], &mut output);
    assert!(output.iter().any(|sample| *sample != 0.0));
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    admitted.settle(true);
    let Some((LinkEffect::Connect(attempt), admitted)) =
        runtime.advance_commands(PORT, clock()).unwrap()
    else {
        panic!("next domain action")
    };
    assert_eq!(attempt.remote(), "0099");
    runtime.node(PORT).unwrap().links().cancel_connect(attempt);
    admitted.settle(true);
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    drop(owner);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn registered_retiring_generation_cancels_a_wait_without_dialing_its_replacement() {
    use crate::command_language::{MacroOutcome, prepare_runtime_action};
    use serde_json::json;
    let mut runtime = command_runtime(
        json!({}),
        &[(
            "macro",
            "wait",
            json!({"actions":[
        {"action":"pause","timing":{"duration_ms":20}},{"action":"connect","parameter":"00204"}]}),
        )],
    );
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let call = prepare_runtime_action(&json!({"action":"call_macro","macro":"wait"})).unwrap();
    let (_, links::LinkEffect::CommandQueued(reply)) = runtime
        .management_action(port, "operator", &call, clock())
        .unwrap()
    else {
        panic!("macro admission")
    };
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    assert!(runtime.stop(clock().now_ms + 1));
    assert_eq!(reply.outcome(), Some(MacroOutcome::Cancelled));
}

#[test]
fn registered_permanent_connect_is_idempotent_only_for_the_owned_active_mode() {
    use crate::{command_language::prepare_runtime_action, runtime::links::LinkEffect};
    use serde_json::json;
    let mut runtime = command_runtime(json!({}), &[]);
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let dial =
        prepare_runtime_action(&json!({"action":"connect_permanent","parameter":"00220"})).unwrap();
    let (_, LinkEffect::Connect(attempt)) = runtime
        .management_action(port, "operator", &dial, clock())
        .unwrap()
    else {
        panic!("first real dial")
    };
    assert!(
        runtime
            .finish_connect(PORT, attempt, true, clock())
            .unwrap()
    );
    assert!(matches!(
        runtime
            .management_action(port, "operator", &dial, clock())
            .unwrap()
            .1,
        LinkEffect::None
    ));
    let other = prepare_runtime_action(
        &json!({"action":"connect_permanent","parameter":"00220","mode":"monitor"}),
    )
    .unwrap();
    assert!(
        runtime
            .management_action(port, "operator", &other, clock())
            .is_err()
    );
    let pause = prepare_runtime_action(&json!({"action":"pause_permanent_links"})).unwrap();
    assert!(
        matches!(runtime.management_action(port,"operator",&pause,clock()).unwrap().1,LinkEffect::Detach(peers) if peers==["00220"])
    );
    runtime.peer_detached(PORT, "00220", clock().now_ms);
    let resume = prepare_runtime_action(&json!({"action":"resume_permanent_links"})).unwrap();
    runtime
        .management_action(port, "operator", &resume, clock())
        .unwrap();
    assert!(runtime.stop(clock().now_ms));
}

fn echo_dial_runtime(enabled: bool) -> Runtime<()> {
    command_runtime(
        json!({}),
        &[(
            "echolink",
            "",
            json!({"enabled":enabled,"node_number":555,"callsign":"N0CALL","max_stations":1}),
        )],
    )
}

fn manual_echo_call(
    runtime: &mut Runtime<()>,
    action: &str,
) -> Result<crate::runtime::links::LinkEffect, RuntimeError> {
    let action = crate::command_language::prepare_runtime_action(
        &json!({"action":action,"parameter":"3000220"}),
    )
    .unwrap();
    runtime
        .management_action(PORT.parse().unwrap(), "operator", &action, clock())
        .map(|(_, effect)| effect)
}

#[test]
fn pending_echo_rejects_disabled_accounts_before_dispatch() {
    let mut runtime = echo_dial_runtime(false);
    for action in ["connect", "connect_permanent"] {
        assert!(matches!(
            manual_echo_call(&mut runtime, action),
            Err(RuntimeError::Link(crate::link::AdmissionError::Denied))
        ));
    }
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn pending_echo_cancellation_keeps_capacity_until_work_returns() {
    use crate::runtime::links::LinkEffect;

    let mut runtime = echo_dial_runtime(true);
    let LinkEffect::Connect(pending) = manual_echo_call(&mut runtime, "connect").unwrap() else {
        panic!("expected manual EchoLink dial");
    };
    manual_echo_call(&mut runtime, "disconnect").unwrap();
    assert!(!pending.current());
    assert!(matches!(
        manual_echo_call(&mut runtime, "connect"),
        Err(RuntimeError::Link(crate::link::AdmissionError::Denied))
    ));
    drop(pending);
    let LinkEffect::Connect(next) = manual_echo_call(&mut runtime, "connect").unwrap() else {
        panic!("expected the released slot to be usable");
    };
    assert!(next.current());
    drop(next);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn registered_link_operations_only_affect_the_selected_protocol() {
    use crate::{command_language::prepare_runtime_action, runtime::links::LinkEffect};
    use serde_json::json;

    let mut runtime = command_runtime(
        json!({}),
        &[(
            "echolink",
            "",
            json!({"enabled":true, "node_number": 555, "callsign":"N0CALL"}),
        )],
    );
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    fn apply(
        runtime: &mut Runtime<()>,
        port: crate::config::resources::candidate::ResourceId,
        body: serde_json::Value,
    ) -> LinkEffect {
        runtime
            .management_action(
                port,
                "operator",
                &prepare_runtime_action(&body).unwrap(),
                clock(),
            )
            .unwrap()
            .1
    }
    for (action, number) in [
        ("connect_permanent", "00220"),
        ("connect_permanent", "3000220"),
        ("connect", "00221"),
        ("connect", "3000221"),
    ] {
        let LinkEffect::Connect(attempt) = apply(
            &mut runtime,
            port,
            json!({"action":action,"parameter":number}),
        ) else {
            panic!("expected dial");
        };
        assert!(
            runtime
                .finish_connect(PORT, attempt, true, clock())
                .unwrap()
        );
    }
    let pause = |kind| json!({"action":"pause_permanent_links","link_type":kind});
    assert!(
        matches!(apply(&mut runtime, port, pause("echolink")), LinkEffect::Detach(peers) if peers == ["3000220"])
    );
    assert!(
        matches!(apply(&mut runtime, port, pause("allstarlink")), LinkEffect::Detach(peers) if peers == ["00220"])
    );
    assert!(matches!(
        apply(
            &mut runtime,
            port,
            json!({"action":"resume_permanent_links","link_type":"echolink"})
        ),
        LinkEffect::None
    ));
    let statuses = runtime.node(PORT).unwrap().links().manager().snapshot();
    assert!(
        statuses
            .iter()
            .any(|link| link.name == "00220" && link.paused)
    );
    assert!(
        statuses
            .iter()
            .any(|link| link.name == "3000220" && !link.paused)
    );
    assert!(matches!(
        apply(&mut runtime, port, json!({"action":"disconnect_all","link_type":"echolink"})),
        LinkEffect::Detach(peers) if peers == ["3000221"]
    ));
    let statuses = runtime.node(PORT).unwrap().links().manager().snapshot();
    assert!(
        statuses
            .iter()
            .any(|link| link.name == "00221" && !link.retrying)
    );
    assert!(!statuses.iter().any(|link| link.name == "3000221"));
    runtime.peer_detached(PORT, "3000221", clock().now_ms);
    assert!(matches!(
        apply(
            &mut runtime,
            port,
            json!({"action":"connect","parameter":"3000221"})
        ),
        LinkEffect::Connect(_)
    ));
    assert!(matches!(
        apply(&mut runtime, port, json!({"action":"disconnect_all"})),
        LinkEffect::Detach(peers) if peers == ["00221"]
    ));
    for remote in ["00220", "3000220", "00221", "3000221"] {
        runtime.peer_detached(PORT, remote, clock().now_ms);
    }
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn registered_window_ending_behind_a_real_pending_action_never_runs_either_boundary() {
    use crate::{command_language::prepare_runtime_action, runtime::links::LinkEffect};
    use serde_json::json;
    let dial = |target| json!({"action":"connect","parameter":target});
    let mut runtime = command_runtime(
        json!({}),
        &[
            ("macro", "block", json!({"actions":[dial("0019")]})),
            ("macro", "start", json!({"actions":[dial("0011")]})),
            ("macro", "end", json!({"actions":[dial("0012")]})),
            (
                "event",
                "window",
                json!({"start":{"at":"every day at 0:02 in UTC","macro":"start"},"end":{"at":"every day at 0:03 in UTC","macro":"end"}}),
            ),
        ],
    );
    let tick = |second| RuntimeClock {
        wall_seconds: second,
        now_ms: clock().now_ms + ((second - 100) as u64) * 1000,
        ..clock()
    };
    let action = prepare_runtime_action(&json!({"action":"call_macro","macro":"block"})).unwrap();
    runtime
        .management_action(
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap(),
            "operator",
            &action,
            tick(101),
        )
        .unwrap();
    let Some((LinkEffect::Connect(attempt), receipt)) =
        runtime.advance_commands(PORT, tick(101)).unwrap()
    else {
        panic!("blocking real dial")
    };
    assert!(runtime.advance_commands(PORT, tick(122)).unwrap().is_none());
    assert!(runtime.advance_commands(PORT, tick(181)).unwrap().is_none());
    runtime.node(PORT).unwrap().links().cancel_connect(attempt);
    receipt.settle(true);
    for second in [182, 183, 184] {
        assert!(
            runtime
                .advance_commands(PORT, tick(second))
                .unwrap()
                .is_none()
        )
    }
    assert!(
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .manager()
            .snapshot()
            .is_empty()
    );
    assert!(runtime.stop(tick(185).now_ms));
}

#[test]
fn registered_management_radio_action_reaches_the_provider_without_rf_authority() {
    use crate::{command_language::prepare_runtime_action, runtime::links::LinkEffect};
    let mut runtime = command_runtime(serde_json::json!({}), &[]);
    let request = prepare_runtime_action(
        &serde_json::json!({"action":"radio","operation":"status","detail":"short"}),
    )
    .unwrap();
    let (_, LinkEffect::RemoteBase(operation)) = runtime
        .management_action(
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap(),
            "operator",
            &request,
            clock(),
        )
        .unwrap()
    else {
        panic!("native radio command")
    };
    assert!(!operation.receiver_source() && !operation.audible_source());
    assert!(operation.remote.is_some());
    drop(operation);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn registered_scheduler_warning_refreshes_boundary_arguments_after_a_pause() {
    use crate::runtime::links::LinkEffect;
    use serde_json::json;
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "macro",
                "connect",
                json!({"actions":[{"action":"connect","parameter":"00200"}]}),
            ),
            (
                "macro",
                "warn",
                json!({"actions":[{"action":"pause","timing":{"duration_ms":5000}},{"action":"message","message":"{ scheduled-link-change }","destination":"local"}]}),
            ),
            (
                "event",
                "dawn",
                json!({"start":{"at":"every day at 0:04 in UTC","macro":"connect","warnings":[{"at":"every day at 0:02 in UTC","macro":"warn"}]}}),
            ),
        ],
        &CapturingMedia(log.clone()),
    );
    let at = |s: i64| RuntimeClock {
        wall_seconds: s,
        now_ms: 1000 + ((s - 100) as u64) * 1000,
        ..clock()
    };
    assert!(runtime.advance_commands(PORT, at(120)).unwrap().is_none());
    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, at(130)).unwrap() else {
        panic!("captured warning")
    };
    receipt.settle(true);
    let spoken = log.lock().unwrap().join(" ");
    assert!(
        spoken.contains("\u{2068}1 minute, and 50 seconds\u{2069}")
            && spoken.contains("Connecting")
            && spoken.contains(&render::telemetry_speech("00200", &["00200"])),
        "{spoken}"
    );
    drop(spoken);
    assert!(runtime.advance_commands(PORT, at(131)).unwrap().is_none());
    assert!(runtime.stop(at(132).now_ms));
}

#[test]
fn registered_mixed_route_warning_preserves_kind_and_deadline_without_inventing_a_single_link() {
    use crate::runtime::links::LinkEffect;
    use serde_json::json;
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "message",
                "when",
                json!({"locales":{"en-US":{"text":"{ $event-kind } in { $time-remaining }","tts":"{ $event-kind } in { $time-remaining }","morse":"WARN"}}}),
            ),
            (
                "macro",
                "changes",
                json!({"actions":[{"action":"connect","parameter":"2000"},{"action":"disconnect_all"}]}),
            ),
            (
                "macro",
                "announce",
                json!({"actions":[{"action":"message","message":"{ when }","destination":"local"},{"action":"message","message":"{ scheduled-link-change }","destination":"local"}]}),
            ),
            (
                "event",
                "test",
                json!({"start":{"at":"every day at 0:04 in UTC","macro":"changes","warnings":[{"at":"every day at 0:02 in UTC","macro":"announce"}]}}),
            ),
        ],
        &CapturingMedia(log.clone()),
    );
    let at = RuntimeClock {
        wall_seconds: 120,
        ..clock()
    };
    let ordinary: Vec<_> = runtime
        .forecast_clock_speech(event_clock(119))
        .into_iter()
        .map(|source| source.text)
        .collect();
    let forecast: Vec<_> = runtime
        .forecast_clock_speech(at)
        .into_iter()
        .map(|source| source.text)
        .filter(|text| !ordinary.contains(text))
        .collect();
    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, at).unwrap() else {
        panic!("captured event bindings")
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, at).unwrap().is_none());
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        crate::command_language::MacroOutcome::Rejected
    );
    assert_eq!(
        log.lock().unwrap().as_slice(),
        ["\u{2066}start_warning\u{2069} in \u{2068}2 minutes\u{2069}"]
    );
    assert_eq!(*log.lock().unwrap(), forecast);
    assert!(runtime.stop(at.now_ms));
}

#[test]
fn clock_countdown_speech_is_forecast_only_for_the_pending_warning() {
    use crate::runtime::links::LinkEffect;

    let played = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "message",
                "countdown-clock",
                json!({
                    "speech":{"text":"Window clock { $time }, starts in { $time-remaining }."},
                    "morse":{"text":"WARN"}
                }),
            ),
            (
                "macro",
                "announce",
                json!({"actions":[
                    {"action":"message","message":"{ countdown-clock }","destination":"local"}
                ]}),
            ),
            (
                "macro",
                "start",
                json!({"actions":[
                    {"action":"message","message":"Window started.","destination":"local"}
                ]}),
            ),
            (
                "event",
                "window",
                json!({"start":{
                    "at":"every day at 0:04 in UTC","macro":"start",
                    "warnings":[{"at":"every day at 0:02 in UTC","macro":"announce"}]
                }}),
            ),
        ],
        &CapturingMedia(played.clone()),
    );
    let forecast = |runtime: &Runtime, at| {
        runtime
            .forecast_clock_speech(at)
            .into_iter()
            .map(|source| source.text)
            .filter(|text| text.contains("Window clock "))
            .collect::<Vec<_>>()
    };
    assert!(forecast(&runtime, event_clock(119)).is_empty());
    let due = event_clock(120);
    let expected = forecast(&runtime, due);
    let [warning] = expected.as_slice() else {
        panic!("expected one warning with a bound deadline")
    };
    let (time, remaining) = warning
        .split_once("Window clock ")
        .unwrap()
        .1
        .split_once(", starts in ")
        .unwrap();
    assert!(time.chars().any(|ch| ch.is_ascii_alphanumeric()));
    assert!(remaining.contains("2 minutes"));
    assert!(played.lock().unwrap().is_empty());

    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, due).unwrap() else {
        panic!("warning did not enter local playout");
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, due).unwrap().is_none());
    assert_eq!(*played.lock().unwrap(), expected);
    assert!(forecast(&runtime, due).is_empty());
    assert!(runtime.stop(due.now_ms));
}

#[test]
fn registered_end_warning_keeps_its_window_context_for_multiple_link_targets() {
    use crate::{command_language::MacroOutcome, runtime::links::LinkEffect};

    let spoken = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "message",
                "closing",
                json!({"locales":{"en-US":{"text":"{ $event-kind } in { $time-remaining }","tts":"{ $event-kind } in { $time-remaining }","morse":"WARN"}}}),
            ),
            (
                "macro",
                "open",
                json!({"actions":[{"action":"connect","parameter":"00200"}]}),
            ),
            (
                "macro",
                "close",
                json!({"actions":[{"action":"disconnect","parameter":"00200"},{"action":"disconnect","parameter":"00300"}]}),
            ),
            (
                "macro",
                "announce",
                json!({"actions":[{"action":"message","message":"{ closing }","destination":"local"},{"action":"message","message":"{ scheduled-link-change }","destination":"local"}]}),
            ),
            (
                "event",
                "net",
                json!({
                    "start":{"at":"every day at 0:02 in UTC","macro":"open"},
                    "end":{"at":"every day at 0:05 in UTC","macro":"close","warnings":[{"at":"every day at 0:03 in UTC","macro":"announce"}]}
                }),
            ),
        ],
        &CapturingMedia(spoken.clone()),
    );
    let start = event_clock(120);
    let Some((LinkEffect::Connect(open), receipt)) = runtime.advance_commands(PORT, start).unwrap()
    else {
        panic!("configured window start");
    };
    assert_eq!(open.remote(), "00200");
    runtime.node(PORT).unwrap().links().cancel_connect(open);
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, start).unwrap().is_none());

    let warning = event_clock(180);
    let forecast_at = |runtime: &Runtime, at| {
        runtime
            .forecast_clock_speech(at)
            .into_iter()
            .map(|source| source.text)
            .collect::<Vec<_>>()
    };
    let ordinary = forecast_at(&runtime, event_clock(179));
    let forecast: Vec<_> = forecast_at(&runtime, warning)
        .into_iter()
        .filter(|text| !ordinary.contains(text))
        .collect();
    assert_eq!(
        forecast,
        ["\u{2066}end_warning\u{2069} in \u{2068}2 minutes\u{2069}"]
    );
    assert!(spoken.lock().unwrap().is_empty());

    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, warning).unwrap() else {
        panic!("generic end warning");
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, warning).unwrap().is_none());
    assert_eq!(spoken.lock().unwrap().as_slice(), forecast);
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        MacroOutcome::Rejected,
        "route-specific wording requires a single link target"
    );
    assert_eq!(forecast_at(&runtime, warning), ordinary);
    assert!(runtime.stop(warning.now_ms));
}

#[test]
fn registered_queued_management_responses_keep_their_individual_terminal_outcomes() {
    use crate::command_language::{MacroOutcome, prepare_runtime_action};
    use crate::runtime::links::LinkEffect;
    use serde_json::json;
    let mut runtime = command_runtime(
        json!({}),
        &[(
            "macro",
            "dial",
            json!({"actions":[{"action":"connect","parameter":"2000"}]}),
        )],
    );
    let action = prepare_runtime_action(&json!({"action":"call_macro","macro":"dial"})).unwrap();
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let mut enqueue = || match runtime
        .management_action(port, "operator", &action, clock())
        .unwrap()
        .1
    {
        LinkEffect::CommandQueued(response) => response,
        _ => panic!("queued result"),
    };
    let first = enqueue();
    let second = enqueue();
    let third = enqueue();
    for (response, accept, outcome) in [
        (&first, false, MacroOutcome::Rejected),
        (&second, true, MacroOutcome::Completed),
    ] {
        assert!(response.outcome().is_none());
        let Some((LinkEffect::Connect(a), receipt)) =
            runtime.advance_commands(PORT, clock()).unwrap()
        else {
            panic!("ordered dial")
        };
        runtime.node(PORT).unwrap().links().cancel_connect(a);
        receipt.settle(accept);
        assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
        assert_eq!(response.outcome(), Some(outcome));
    }
    assert_eq!(first.outcome(), Some(MacroOutcome::Rejected));
    assert!(third.outcome().is_none());
    assert!(runtime.stop(clock().now_ms));
    assert_eq!(third.outcome(), Some(MacroOutcome::Cancelled));
}

#[test]
fn registered_injected_management_radio_reads_available_owner_without_grant_or_reply() {
    use crate::{
        command_language::{MacroOutcome, prepare_runtime_action},
        remote_base_command::RemoteDtmfAccess,
        runtime::links::LinkEffect,
    };
    use serde_json::json;
    for (available, protected) in [(true, false), (true, true), (false, false)] {
        let prepared = available.then(|| crate::remote_base_command::RemoteCommandConfiguration {
            prefix: String::new(),
            access: RemoteDtmfAccess::Disabled,
        });
        let mut runtime = command_runtime_media_settings(
            PORT,
            false,
            prepared,
            json!({"mappings":{"check":{"command":"A","action":"radio","operation":"status","detail":"short","protected":protected}}}),
            &[(
                "macro",
                "read",
                json!({"actions":[{"action":"execute_dtmf","digits":"A"}]}),
            )],
            &Media,
        );
        let call = prepare_runtime_action(&json!({"action":"call_macro","macro":"read"})).unwrap();
        let (_, LinkEffect::CommandQueued(response)) = runtime
            .management_action(
                "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap(),
                "manager",
                &call,
                clock(),
            )
            .unwrap()
        else {
            panic!("call")
        };
        let mut reached = false;
        for delta in [0, 3000, 3001, 3002] {
            let at = RuntimeClock {
                now_ms: clock().now_ms + delta,
                ..clock()
            };
            if let Some((effect, receipt)) = runtime.advance_commands(PORT, at).unwrap() {
                let LinkEffect::RemoteBase(operation) = effect else {
                    panic!("radio status")
                };
                assert!(
                    !operation.receiver_source()
                        && !operation.audible_source()
                        && operation.reply.is_none()
                );
                reached = true;
                receipt.settle(true);
            }
        }
        assert_eq!(reached, available && !protected);
        assert_eq!(response.outcome() == Some(MacroOutcome::Completed), reached);
        assert!(runtime.stop(clock().now_ms + 3003));
    }
}

#[test]
fn registered_peer_macro_formats_the_actual_ingress_across_a_pause() {
    use crate::{
        link::{PeerIdentity, PeerSignals},
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };
    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media_settings(
        PORT,
        true,
        None,
        json!({"mappings":{"call":{"command":"B","protected":false,"action":"call_macro","macro":"report"}}}),
        &[(
            "macro",
            "report",
            json!({"actions":[
                {"action":"pause","timing":{"duration_ms":12}},
                {"action":"message","message":"Peer { $peer-node-number } { $peer-protocol } { $peer-callsign } { $event-kind }","destination":"local"}
            ]}),
        )],
        &CapturingMedia(captured.clone()),
    );
    let original = PeerSignals::new();
    original.bind_peer_callsign("K0TEST");
    let reply = PeerSignals::redirected(&original.reply_target()).reply_target();
    runtime.incoming(PORT, "2000", true).unwrap();
    let links = runtime.node(PORT).unwrap().links();
    links
        .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), reply.clone())
        .unwrap();
    assert!(matches!(
        links
            .peer_text("2000", b"D 1000 8888 1 B", reply.clone(), false, 0, 10)
            .unwrap(),
        LinkEffect::None
    ));
    let LinkEffect::Digit(DigitOutcome::Mapped(input)) = links
        .peer_text("2000", b"D 1000 8888 2 #", reply.clone(), false, 0, 10)
        .unwrap()
    else {
        panic!("relayed macro mapping");
    };
    let at = |now_ms| RuntimeClock { now_ms, ..clock() };
    assert!(matches!(
        runtime.dispatch_mapping(PORT, input, at(10)).unwrap(),
        LinkEffect::CommandQueued(_)
    ));
    assert!(runtime.advance_commands(PORT, at(10)).unwrap().is_none());
    assert!(captured.lock().unwrap().is_empty());
    if let Some((effect, receipt)) = runtime.advance_commands(PORT, at(22)).unwrap() {
        assert!(matches!(effect, LinkEffect::None));
        receipt.settle(true);
    }
    assert_eq!(
        *captured.lock().unwrap(),
        [
            "Peer \u{2066}2,0,0,0\u{2069} \u{2066}allstarlink\u{2069} \u{2066}K,0,T,E,S,T\u{2069} \u{2066}command\u{2069}"
        ]
    );
    let links = runtime.node(PORT).unwrap().links();
    links.retire_source(&reply);
    links.ended("2000");
    runtime.peer_detached(PORT, "2000", 23);
    assert!(runtime.stop(23));
}

#[test]
fn registered_peer_macro_keeps_exact_private_radio_collector_through_pause() {
    use crate::{
        command_language::MacroOutcome,
        link::{PeerIdentity, PeerSignals},
        remote_base_command::RemoteDtmfAccess,
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };
    use serde_json::json;
    for retire in [false, true] {
        let mut runtime = command_runtime(
            json!({"mappings":{"call":{"command":"B","protected":false,"action":"call_macro","macro":"read"}}}),
            &[(
                "macro",
                "read",
                json!({"actions":[{"action":"pause","timing":{"duration_ms":12}},{"action":"radio","operation":"status","detail":"short"}]}),
            )],
        );
        let source = PeerSignals::new().reply_target();
        runtime.incoming(PORT, "2000", true).unwrap();
        let links = runtime.node(PORT).unwrap().links();
        links.configure_remote("6", RemoteDtmfAccess::Open).unwrap();
        links
            .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), source.clone())
            .unwrap();
        assert!(links.peer_digit("2000", 'B', 10, source.clone()).is_none());
        let Some(DigitOutcome::Mapped(input)) = links.peer_digit("2000", '#', 10, source.clone())
        else {
            panic!("peer mapping")
        };
        let at = |n| RuntimeClock {
            now_ms: n,
            ..clock()
        };
        let LinkEffect::CommandQueued(response) =
            runtime.dispatch_mapping(PORT, input, at(10)).unwrap()
        else {
            panic!("macro receipt")
        };
        assert!(runtime.advance_commands(PORT, at(10)).unwrap().is_none());
        let links = runtime.node(PORT).unwrap().links();
        assert!(links.expire_peer_digits(11).is_empty());
        if retire {
            runtime.retire_link_source(&source);
        }
        let effect = runtime.advance_commands(PORT, at(22)).unwrap();
        if retire {
            assert!(effect.is_none());
            assert_eq!(response.outcome(), Some(MacroOutcome::Cancelled));
        } else {
            let Some((LinkEffect::RemoteBase(op), receipt)) = effect else {
                panic!("private read from retained collector")
            };
            assert_eq!(op.reply.as_ref(), Some(&source));
            assert!(
                runtime
                    .node(PORT)
                    .unwrap()
                    .links()
                    .remote_authorized(&op, 22)
            );
            receipt.settle(true);
            assert!(runtime.advance_commands(PORT, at(23)).unwrap().is_none());
            assert_eq!(response.outcome(), Some(MacroOutcome::Completed));
        }
        runtime.node(PORT).unwrap().links().ended("2000");
        runtime.peer_detached(PORT, "2000", 24);
        assert!(runtime.stop(24));
    }
}

#[test]
fn registered_non_ingress_selection_preserves_the_receivers_own_target() {
    use crate::{
        command_language::{MacroOutcome, prepare_runtime_action},
        runtime::{
            dtmf::{DigitEvent, DigitOutcome},
            links::LinkEffect,
        },
    };
    use serde_json::json;
    let mut runtime = command_runtime(
        json!({"mappings":{"select":{"command":"A","protected":false,"action":"select_command_target"}}}),
        &[
            (
                "macro",
                "steal",
                json!({"actions":[{"action":"select_command_target","parameter":"3000"}]}),
            ),
            (
                "event",
                "boot",
                json!({"start":{"at":"controller_start","macro":"steal"}}),
            ),
        ],
    );
    runtime.incoming(PORT, "2000", true).unwrap();
    let mut outcome = None;
    for digit in "A2000#".chars() {
        outcome = runtime.digit(
            PORT,
            DigitEvent::Digit {
                digit,
                now_ms: clock().now_ms,
            },
        );
    }
    let Some(DigitOutcome::Mapped(input)) = outcome else {
        panic!("local selection")
    };
    let LinkEffect::VerifyCommandTarget(op) =
        runtime.dispatch_mapping(PORT, input, clock()).unwrap()
    else {
        panic!("directory check")
    };
    runtime.command(PORT, op, clock(), true).unwrap();
    let select =
        prepare_runtime_action(&json!({"action":"select_command_target","parameter":"4000"}))
            .unwrap();
    assert!(matches!(
        runtime.management_action(
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap(),
            "mgr",
            &select,
            clock()
        ),
        Err(RuntimeError::Unavailable)
    ));
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    assert_eq!(
        runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        MacroOutcome::Rejected
    );
    let Some(DigitOutcome::Operation(op)) = runtime.digit(
        PORT,
        DigitEvent::Digit {
            digit: '5',
            now_ms: clock().now_ms,
        },
    ) else {
        panic!("RF forwarded digit")
    };
    assert_eq!(op.command.node, "2000");
    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", clock().now_ms);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn receiver_macro_releases_selected_command_mode_after_one_addressed_digit() {
    use crate::{command_language::MacroOutcome, link::Protocol, runtime::links::LinkEffect};

    let mut runtime = command_runtime(
        json!({"mappings":{"route":{"command":"A","action":"call_macro","macro":"route-digit","protected":false}}}),
        &[(
            "macro",
            "route-digit",
            json!({"actions":[
                {"action":"select_command_target","parameter":"2000"},
                {"action":"send_command_digit","parameter":"2000","digit":"D"},
                {"action":"exit_command_mode"},
                {"action":"controller_query","operation":"link_status"}
            ]}),
        )],
    );
    for peer in ["2000", "3000"] {
        runtime.incoming(PORT, peer, true).unwrap();
    }
    let now = clock();
    let LinkEffect::CommandQueued(result) =
        enter_mapping(&mut runtime, PORT, None, "A#", now.now_ms).unwrap()
    else {
        panic!("receiver macro");
    };
    let Some((effect, receipt)) = runtime.advance_commands(PORT, now).unwrap() else {
        panic!("command target verification");
    };
    let (LinkEffect::VerifyCommandTarget(lookup), _) = effect.into_response() else {
        panic!("normal directory confirmation");
    };
    assert_eq!(lookup.command.node, "2000");
    assert!(matches!(
        runtime
            .command(PORT, lookup, now, true)
            .unwrap()
            .into_response(),
        (LinkEffect::SelectedRemote, _)
    ));
    receipt.settle(true);

    let Some((effect, receipt)) = runtime.advance_commands(PORT, now).unwrap() else {
        panic!("addressed digit");
    };
    let (LinkEffect::ForwardDigits(deliveries), _) = effect.into_response() else {
        panic!("one peer-directed command digit");
    };
    let [(peer, text)] = deliveries.as_slice() else {
        panic!("only the selected peer receives the digit");
    };
    assert_eq!(peer, "2000");
    assert!(matches!(
        Protocol::parse(text.as_bytes()),
        Some(Protocol::RemoteDigit { destination, source, digit: 'D', .. })
            if destination == "2000" && source == "1000"
    ));
    receipt.settle(true);

    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, now).unwrap() else {
        panic!("local exit needs no remote command");
    };
    receipt.settle(true);
    let Some((effect, receipt)) = runtime.advance_commands(PORT, now).unwrap() else {
        panic!("local status after exit");
    };
    assert!(matches!(
        effect.into_response(),
        (LinkEffect::Telemetry(LinkAction::Status, None), true)
    ));
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, now).unwrap().is_none());
    assert_eq!(result.outcome(), Some(MacroOutcome::Completed));
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*70#", now.now_ms + 1)
            .unwrap()
            .into_response(),
        (LinkEffect::Telemetry(LinkAction::Status, None), true)
    ));

    for peer in ["2000", "3000"] {
        runtime.node(PORT).unwrap().links().ended(peer);
        runtime.peer_detached(PORT, peer, now.now_ms + 2);
    }
    assert!(runtime.stop(now.now_ms + 2));
}

#[test]
fn registered_receiver_holds_symbols_until_its_verified_target_selection_completes() {
    use crate::runtime::{
        dtmf::{DigitEvent, DigitOutcome},
        links::LinkEffect,
    };

    let mut runtime = command_runtime(json!({}), &[]);
    runtime.incoming(PORT, "2000", true).unwrap();
    let LinkEffect::VerifyCommandTarget(own) =
        enter_mapping(&mut runtime, PORT, None, "*41000#", 1000).unwrap()
    else {
        panic!("receiver command mode selection request");
    };
    assert!(
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .begin_command_selection(&own, 1000)
            .is_none()
    );
    let LinkEffect::VerifyCommandTarget(request) =
        enter_mapping(&mut runtime, PORT, None, "*42000#", 1001).unwrap()
    else {
        panic!("receiver request for the connected peer");
    };
    let ticket = runtime
        .node(PORT)
        .unwrap()
        .links()
        .begin_command_selection(&request, 1001)
        .unwrap();
    let events = [
        DigitEvent::Digit {
            digit: '5',
            now_ms: 1002,
        },
        DigitEvent::Unkey { now_ms: 1003 },
    ];
    for event in events {
        assert!(runtime.digit(PORT, event).is_none());
    }
    let links = runtime.node(PORT).unwrap().links();
    assert!(links.command_selection_current(&request, &ticket, 1004));
    assert!(
        links
            .finish_command_selection(&request, &Arc::new(()))
            .is_none()
    );
    let held = links.finish_command_selection(&request, &ticket).unwrap();
    assert_eq!(
        held.iter()
            .map(super::dtmf::HeldDigit::event)
            .collect::<Vec<_>>(),
        events
    );
    assert!(!links.command_selection_current(&request, &ticket, 1004));

    let at = RuntimeClock {
        now_ms: 1004,
        ..clock()
    };
    let (selected, _) = runtime
        .command(PORT, request.clone(), at, true)
        .unwrap()
        .into_response();
    assert!(matches!(selected, LinkEffect::SelectedRemote));
    let links = runtime.node(PORT).unwrap().links();
    let Some(DigitOutcome::Operation(forward)) = links.replay_command_input(&request, &held[0])
    else {
        panic!("the pending digit now belongs to the verified peer");
    };
    assert_eq!(forward.command.node, "2000");
    assert_eq!(forward.digit, Some('5'));
    assert!(links.replay_command_input(&request, &held[1]).is_none());
    links.ended("2000");
    runtime.peer_detached(PORT, "2000", at.now_ms);
    assert!(runtime.stop(at.now_ms));
}

#[test]
fn expired_receiver_macro_lookup_cannot_reserve_the_collector_again() {
    use crate::{
        command_language::MacroOutcome,
        runtime::{dtmf::DigitEvent, links::LinkEffect},
    };

    let mut runtime = command_runtime(
        json!({
            "macro_limits": {"timing": {"max_duration_ms": 50}},
            "mappings": {"route": {
                "command": "A",
                "action": "call_macro",
                "macro": "select-peer",
                "protected": false
            }}
        }),
        &[(
            "macro",
            "select-peer",
            json!({"actions":[{"action":"select_command_target","parameter":"2000"}]}),
        )],
    );
    runtime.incoming(PORT, "2000", true).unwrap();
    let start = 1000;
    let deadline = start + 50;
    let at = |now_ms| RuntimeClock { now_ms, ..clock() };
    let LinkEffect::CommandQueued(response) =
        enter_mapping(&mut runtime, PORT, None, "A#", start).unwrap()
    else {
        panic!("receiver macro did not queue");
    };
    let (effect, receipt) = runtime.advance_commands(PORT, at(start)).unwrap().unwrap();
    let (LinkEffect::VerifyCommandTarget(request), _) = effect.into_response() else {
        panic!("expected deferred target verification");
    };
    let ticket = runtime
        .node(PORT)
        .unwrap()
        .links()
        .begin_command_selection(&request, start + 1)
        .unwrap();
    let symbol = DigitEvent::Digit {
        digit: '5',
        now_ms: start + 2,
    };
    assert!(runtime.digit(PORT, symbol).is_none());

    let links = runtime.node(PORT).unwrap().links();
    assert!(links.command_selection_current(&request, &ticket, deadline));
    assert!(!links.command_selection_current(&request, &ticket, deadline + 1));
    let held = links.finish_command_selection(&request, &ticket).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].event(), symbol);
    assert!(
        links
            .begin_command_selection(&request, deadline + 1)
            .is_none()
    );

    drop(receipt);
    assert!(
        runtime
            .advance_commands(PORT, at(deadline + 1))
            .unwrap()
            .is_none()
    );
    assert_eq!(response.outcome(), Some(MacroOutcome::Limit));
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*70#", deadline + 2)
            .unwrap()
            .into_response(),
        (LinkEffect::Telemetry(LinkAction::Status, None), true)
    ));

    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", deadline + 3);
    assert!(runtime.stop(deadline + 3));
}

#[test]
fn lost_or_full_receiver_input_retires_the_pending_target_lookup() {
    use crate::runtime::{dtmf::DigitEvent, links::LinkEffect};

    let digit = DigitEvent::Digit {
        digit: '5',
        now_ms: 1002,
    };
    for (held, invalidating_event) in [(1, DigitEvent::Lost), (256, digit)] {
        let mut runtime = command_runtime(json!({}), &[]);
        let LinkEffect::VerifyCommandTarget(request) =
            enter_mapping(&mut runtime, PORT, None, "*43000#", 1000).unwrap()
        else {
            panic!("receiver target lookup");
        };
        let links = runtime.node(PORT).unwrap().links();
        let ticket = links.begin_command_selection(&request, 1001).unwrap();
        assert!(links.begin_command_selection(&request, 1001).is_none());
        for _ in 0..held {
            assert!(runtime.digit(PORT, digit).is_none());
        }
        assert!(
            runtime
                .node(PORT)
                .unwrap()
                .links()
                .command_selection_current(&request, &ticket, 1002)
        );
        assert!(runtime.digit(PORT, invalidating_event).is_none());
        let links = runtime.node(PORT).unwrap().links();
        assert!(!links.command_selection_current(&request, &ticket, 1002));
        assert!(links.finish_command_selection(&request, &ticket).is_none());
        assert!(matches!(
            enter_mapping(&mut runtime, PORT, None, "*70#", 1003)
                .unwrap()
                .into_response(),
            (LinkEffect::Telemetry(LinkAction::Status, None), true)
        ));
        assert!(runtime.stop(1004));
    }
}

#[test]
fn an_overlong_receiver_command_discards_its_valid_prefix_and_suffix() {
    use crate::runtime::{dtmf::DigitEvent, links::LinkEffect};

    let mut runtime = command_runtime(json!({"maximum_digits":3}), &[]);
    for digit in "*700*70#".chars() {
        assert!(
            runtime
                .digit(
                    PORT,
                    DigitEvent::Digit {
                        digit,
                        now_ms: 1000
                    }
                )
                .is_none()
        );
    }
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*70#", 1001)
            .unwrap()
            .into_response(),
        (LinkEffect::Telemetry(LinkAction::Status, None), true)
    ));
    assert!(runtime.stop(1002));
}

#[test]
fn registered_receiver_replay_expiration_keeps_status_local() {
    use crate::{
        link::AdmissionError,
        runtime::{
            dtmf::{DigitEvent, DigitOutcome},
            links::LinkEffect,
        },
    };

    let mut runtime = command_runtime(json!({"inactivity_timeout_ms":17}), &[]);
    let LinkEffect::VerifyCommandTarget(request) =
        enter_mapping(&mut runtime, PORT, None, "*43000#", 1000).unwrap()
    else {
        panic!("receiver command mode selection request");
    };
    let links = runtime.node(PORT).unwrap().links();
    let ticket = links.begin_command_selection(&request, 1001).unwrap();
    for digit in "*70".chars() {
        assert!(
            runtime
                .digit(
                    PORT,
                    DigitEvent::Digit {
                        digit,
                        now_ms: 1002
                    }
                )
                .is_none()
        );
    }
    let unkey_at = 1019;
    assert!(
        runtime
            .digit(PORT, DigitEvent::Unkey { now_ms: unkey_at })
            .is_none()
    );
    let links = runtime.node(PORT).unwrap().links();
    let held = links.finish_command_selection(&request, &ticket).unwrap();
    let [status @ .., unkey] = held.as_slice() else {
        panic!("held command and unkey");
    };
    assert_eq!(status.len(), 3);
    assert_eq!(unkey.event(), DigitEvent::Unkey { now_ms: unkey_at });
    let now = RuntimeClock {
        now_ms: 1022,
        ..clock()
    };
    assert!(matches!(
        runtime.command(PORT, request.clone(), now, false),
        Err(RuntimeError::Link(AdmissionError::Denied))
    ));
    let links = runtime.node(PORT).unwrap().links();
    for input in status {
        assert!(links.expire_command_input(&request, 1002).is_none());
        assert!(links.replay_command_input(&request, input).is_none());
    }
    assert!(links.expire_command_input(&request, unkey_at - 1).is_none());
    let Some(DigitOutcome::Mapped(mapping)) = links.expire_command_input(&request, unkey_at) else {
        panic!("the held command expires at receipt time before replaying unkey");
    };
    assert!(matches!(
        runtime
            .dispatch_mapping(PORT, mapping, now)
            .unwrap()
            .into_response(),
        (LinkEffect::Telemetry(LinkAction::Status, None), true)
    ));
    let links = runtime.node(PORT).unwrap().links();
    assert!(links.replay_command_input(&request, unkey).is_none());
    assert!(runtime.stop(now.now_ms));
}

#[test]
fn registered_peer_replay_expires_status_and_completes_radio_command_on_unkey() {
    use crate::{
        link::{AdmissionError, PeerIdentity, PeerSignals},
        remote_base_command::{RemoteCommand, RemoteCommandConfiguration, RemoteDtmfAccess},
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };

    let mut runtime = command_runtime_media_settings(
        PORT,
        false,
        Some(RemoteCommandConfiguration {
            prefix: "6".into(),
            access: RemoteDtmfAccess::Open,
        }),
        json!({"inactivity_timeout_ms":17,"mappings":{
            "check":{"command":"A","action":"radio","operation":"status","detail":"short","protected":false}
        }}),
        &[],
        &Media,
    );
    runtime.incoming(PORT, "2000", true).unwrap();
    let reply = PeerSignals::new().reply_target();
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), reply.clone())
        .unwrap();
    let LinkEffect::VerifyCommandTarget(request) =
        enter_mapping(&mut runtime, PORT, Some(&reply), "*43000#", 1000).unwrap()
    else {
        panic!("peer command mode selection request");
    };
    let links = runtime.node(PORT).unwrap().links();
    let ticket = links.begin_command_selection(&request, 1001).unwrap();
    for digit in "*70".chars() {
        assert!(
            links
                .peer_digit("2000", digit, 1002, reply.clone())
                .is_none()
        );
    }
    assert!(links.peer_remote_unkey(1003, reply.clone()).is_empty());
    assert!(links.peer_digit("2000", 'A', 1020, reply.clone()).is_none());
    assert!(links.peer_remote_unkey(1021, reply.clone()).is_empty());
    let held = links.finish_command_selection(&request, &ticket).unwrap();
    assert_eq!(held.len(), 6);
    let at = |now_ms| RuntimeClock { now_ms, ..clock() };
    assert!(matches!(
        runtime.command(PORT, request.clone(), at(1022), false),
        Err(RuntimeError::Link(AdmissionError::Denied))
    ));

    let mut effects = Vec::new();
    for input in &held {
        let now_ms = input.received_at_ms();
        let links = runtime.node(PORT).unwrap().links();
        for outcome in [
            links.expire_command_input(&request, now_ms),
            links.replay_command_input(&request, input),
        ]
        .into_iter()
        .flatten()
        {
            let DigitOutcome::Mapped(mapping) = outcome else {
                panic!("unverified selection must keep commands on the original collector");
            };
            effects.push((
                now_ms,
                runtime.dispatch_mapping(PORT, mapping, at(1022)).unwrap(),
            ));
        }
    }
    let [
        (1020, LinkEffect::Telemetry(LinkAction::Status, Some(status))),
        (1021, LinkEffect::RemoteBase(radio)),
    ] = effects.as_slice()
    else {
        panic!("expected receipt-time status expiry followed by radio status on unkey");
    };
    assert_eq!(status, &reply);
    assert_eq!(radio.reply.as_ref(), Some(&reply));
    assert_eq!(radio.remote, Some(RemoteCommand::Status { long: false }));
    let links = runtime.node(PORT).unwrap().links();
    links.retire_source(&reply);
    links.ended("2000");
    runtime.peer_detached(PORT, "2000", 1022);
    assert!(runtime.stop(1022));
}

#[test]
fn registered_numeric_alias_waits_for_requester_then_fans_out_only_to_configured_audience() {
    use crate::{
        audio::LinkAudioQueue,
        link::{AudioPeer, LinkAudio, Mode, PeerIdentity, PeerInput, PeerSignals, SourcePosition},
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };
    use serde_json::json;
    struct Input(Arc<PeerSignals>);
    impl PeerInput for Input {
        fn source_rate(&self) -> u32 {
            48000
        }
        fn signals(&self) -> &PeerSignals {
            &self.0
        }
        fn available(&self) -> u64 {
            0
        }
        fn render(&mut self, output: &mut [f32]) -> Option<usize> {
            output.fill(0.);
            Some(0)
        }
    }
    for route in ["local", "peers", "local_and_links"] {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut rt = command_runtime_media_settings(
            PORT,
            true,
            None,
            json!({"mappings":{"alias":{"command":"A","protected":false,"action":"message"}}}),
            &[
                (
                    "message",
                    "report",
                    json!({"dtmf_id":"7","locales":{"en-US":{"text":"Ready","tts":"Ready","morse":"OK"}},"playback":{"destination":route}}),
                ),
                (
                    "telemetry-settings",
                    "",
                    json!({"courtesy_tone":{"sequence":""}}),
                ),
            ],
            &CapturingMedia(log.clone()),
        );
        let mut add = |name: &str| {
            let sig = Arc::new(PeerSignals::new());
            rt.incoming(PORT, name, true).unwrap();
            rt.node(PORT)
                .unwrap()
                .links()
                .attach_ingress(
                    PeerIdentity::from_operator(name).unwrap(),
                    sig.reply_target(),
                )
                .unwrap();
            let (out, read) = LinkAudioQueue::new(4096, 64).unwrap().into_endpoints();
            (
                AudioPeer::new(name, Mode::TRANSCEIVE, Input(sig.clone()), out, 256, 0).unwrap(),
                sig,
                read,
            )
        };
        let (first, caller, mut first_out) = add("2000");
        let (second, _, mut other_out) = add("3000");
        // A live token from an unrelated transport cannot impersonate this link's D envelope.
        assert!(
            rt.node(PORT)
                .unwrap()
                .links()
                .peer_text(
                    "2000",
                    b"D 1000 2000 1 A",
                    PeerSignals::new().reply_target(),
                    false,
                    0,
                    9
                )
                .is_err()
        );
        let (mut mixer, mut distributor) = LinkAudio::new(vec![first, second], 256).unwrap();
        let (_, mut tx) = rt.node(PORT).unwrap().register_audio().unwrap();
        let mut owner = tx.acquire().unwrap();
        let mut outcome = None;
        for digit in "A7#".chars() {
            outcome =
                rt.node(PORT)
                    .unwrap()
                    .links()
                    .peer_digit("2000", digit, 10, caller.reply_target());
        }
        let Some(DigitOutcome::Mapped(input)) = outcome else {
            panic!("numeric alias")
        };
        assert!(matches!(
            rt.dispatch_mapping(PORT, input, clock()),
            Ok(LinkEffect::None)
        ));
        let mut render = || {
            let mut rf = [0.; 256];
            let mut a = [0.; 256];
            let mut b = [0.; 256];
            let key = mixer
                .process(
                    &mut owner.state().controller,
                    false,
                    &mut rf,
                    SourcePosition::default(),
                )
                .unwrap();
            distributor.dispatch(1);
            first_out.read(&mut a);
            other_out.read(&mut b);
            let heard = |x: &[f32]| x.iter().any(|s| (*s - 0.25).abs() < 0.001);
            (heard(&rf), heard(&a), heard(&b), key)
        };
        caller.set_radio_keyed(true);
        let (rf, a, b, _) = render();
        assert_eq!((rf, a, b), (false, false, false));
        caller.set_radio_keyed(false);
        for local_operator in [false, true] {
            if local_operator {
                rt.queue_message_response(PORT, "7", None, true).unwrap();
            }
            let mut heard = (false, false, false, false);
            for _ in 0..128 {
                let (rf, a, b, key) = render();
                if local_operator {
                    rt.prepare_messages(clock());
                    if route == "peers" {
                        assert!(!key, "a peers-only message cannot key the operator's RF");
                    }
                }
                heard.0 |= rf;
                heard.1 |= a;
                heard.2 |= b;
                heard.3 |= key && (rf || a || b);
            }
            assert_eq!(
                heard,
                (
                    route != "peers",
                    route != "local",
                    route != "local",
                    route != "peers"
                ),
                "{route}, local operator: {local_operator}"
            );
        }
        drop(owner);
        rt.node(PORT).unwrap().links().ended("2000");
        rt.node(PORT).unwrap().links().ended("3000");
        rt.peer_detached(PORT, "2000", 50);
        rt.peer_detached(PORT, "3000", 50);
        assert!(rt.stop(50));
    }
}

#[test]
fn registered_reload_releases_same_instant_order_after_retiring_queued_work() {
    use crate::{
        command_language::prepare_runtime_action,
        runtime::{DeviceUpdate, links::LinkEffect},
    };

    struct Staged(Arc<AtomicBool>);
    impl DeviceHandoff for Staged {
        fn quiesce(&mut self) -> bool {
            true
        }
        fn close(&mut self) {}
        fn open(&mut self, _: &GenerationSettings) -> bool {
            true
        }
        fn poll_update(&mut self, _: &GenerationSettings) -> Result<DeviceUpdate, RuntimeError> {
            Ok(DeviceUpdate::Staged)
        }
        fn poll_finish_update(&mut self, _: bool) -> Result<bool, RuntimeError> {
            Ok(self.0.load(Ordering::Acquire))
        }
    }
    let dial = |target| json!({"actions":[{"action":"connect","parameter":target}]});
    let configuration = |gain| {
        station_fixture::configuration(
            &[(PORT, "North")],
            &[
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"input_gain_db":gain}}),
                ),
                (
                    PORT,
                    ResourceKind::Allstarlink,
                    "",
                    json!({"node_number":1000}),
                ),
                (
                    PORT,
                    ResourceKind::Macro,
                    "block",
                    json!({"actions":[{"action":"pause","timing":{"duration_ms":21000}}]}),
                ),
                (PORT, ResourceKind::Macro, "first", dial("00201")),
                (PORT, ResourceKind::Macro, "second", dial("00202")),
                (
                    PORT,
                    ResourceKind::Event,
                    "first",
                    json!({"start":{"at":"every day at 0:02 in UTC","macro":"first"},"sequence_number":1}),
                ),
                (
                    PORT,
                    ResourceKind::Event,
                    "second",
                    json!({"start":{"at":"every day at 0:02 in UTC","macro":"second"},"sequence_number":2}),
                ),
            ],
        )
    };
    let tick = |second: i64| RuntimeClock {
        wall_seconds: second,
        now_ms: clock().now_ms + (second - 100) as u64 * 1000,
        ..clock()
    };
    for finish_during_handoff in [false, true] {
        let ready = Arc::new(AtomicBool::new(false));
        let device = |_: &str, _: &ResolvedNodeSettings| {
            Ok(Box::new(Staged(ready.clone())) as Box<dyn DeviceHandoff>)
        };
        let mut runtime =
            station_fixture::start(configuration(0), &Media, adapter, device, tick(100)).unwrap();
        let block =
            prepare_runtime_action(&json!({"action":"call_macro","macro":"block"})).unwrap();
        runtime
            .management_action(PORT.parse().unwrap(), "operator", &block, tick(100))
            .unwrap();
        assert!(runtime.advance_commands(PORT, tick(100)).unwrap().is_none());
        assert!(runtime.advance_commands(PORT, tick(120)).unwrap().is_none());
        station_fixture::reload(
            &mut runtime,
            configuration(-6),
            &Media,
            adapter,
            device,
            tick(120),
        )
        .unwrap();
        assert!(runtime.reload_pending());
        if finish_during_handoff {
            assert!(runtime.advance_commands(PORT, tick(121)).unwrap().is_none());
            let Some((LinkEffect::Connect(first), receipt)) =
                runtime.advance_commands(PORT, tick(121)).unwrap()
            else {
                panic!("the incumbent must still own the first scheduled macro");
            };
            assert_eq!(first.remote(), "00201");
            runtime.node(PORT).unwrap().links().cancel_connect(first);
            receipt.settle(true);
            assert!(runtime.advance_commands(PORT, tick(121)).unwrap().is_none());
        }

        ready.store(true, Ordering::Release);
        assert_eq!(runtime.poll_reload(tick(122)), Ok(true));
        let Some((LinkEffect::Connect(second), receipt)) =
            runtime.advance_commands(PORT, tick(122)).unwrap()
        else {
            panic!(
                "the successor was stranded after reload, incumbent completed={finish_during_handoff}"
            );
        };
        assert_eq!(second.remote(), "00202");
        runtime.node(PORT).unwrap().links().cancel_connect(second);
        receipt.settle(true);
        assert!(runtime.advance_commands(PORT, tick(122)).unwrap().is_none());
        assert!(runtime.stop(tick(122).now_ms));
    }
}

#[test]
fn pending_device_staging_commit_and_uncertain_reverse_retain_the_transaction() {
    let mut devices = station_fixture::DevicePlans::default();
    use crate::runtime::DeviceUpdate;
    #[derive(Default)]
    struct Progress {
        staged: bool,
        finish: bool,
        reverse_failed: bool,
        drained: bool,
        attempts: Vec<&'static str>,
    }
    struct Pending(Arc<Mutex<Progress>>);
    impl DeviceHandoff for Pending {
        fn quiesce(&mut self) -> bool {
            let mut state = self.0.lock().unwrap();
            state.attempts.push("quiesce");
            state.drained
        }
        fn close(&mut self) {
            self.0.lock().unwrap().attempts.push("close");
        }
        fn open(&mut self, settings: &GenerationSettings) -> bool {
            self.0.lock().unwrap().attempts.push("open");
            settings.device != "fail"
        }
        fn poll_update(&mut self, _: &GenerationSettings) -> Result<DeviceUpdate, RuntimeError> {
            let mut state = self.0.lock().unwrap();
            state.attempts.push("stage");
            Ok(if state.staged {
                DeviceUpdate::Staged
            } else {
                DeviceUpdate::Pending
            })
        }
        fn poll_finish_update(&mut self, commit: bool) -> Result<bool, RuntimeError> {
            let mut state = self.0.lock().unwrap();
            state
                .attempts
                .push(if commit { "commit" } else { "reverse" });
            if !commit && state.reverse_failed {
                Err(RuntimeError::Restore)
            } else {
                Ok(state.finish)
            }
        }
    }
    enum Shutdown {
        DuringCommit,
        AfterReverseFailure,
        None,
    }

    for shutdown in [
        Shutdown::DuringCommit,
        Shutdown::AfterReverseFailure,
        Shutdown::None,
    ] {
        let state = Arc::new(Mutex::new(Progress::default()));
        let device = |_: &str, _: &ResolvedNodeSettings| {
            Ok(Box::new(Pending(state.clone())) as Box<dyn DeviceHandoff>)
        };
        let configuration = |gain: i32, fail: bool| {
            let mut ports = vec![(PORT, "1000")];
            let mut resources = vec![(
                PORT,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"first","input_gain_db":gain}}),
            )];
            if fail {
                ports.push((SECOND, "2000"));
                resources.push((
                    SECOND,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"fail"}}),
                ));
            }
            station_fixture::configuration(&ports, &resources)
        };
        let original = configuration(0, false);
        let replacement = configuration(-6, false);
        let media = FenceMedia::default();
        let mut runtime = devices
            .start(original.clone(), &Media, adapter, device, clock())
            .unwrap();
        let previous = runtime.revision();
        devices
            .reload(
                &mut runtime,
                replacement.clone(),
                &media,
                adapter,
                device,
                clock(),
            )
            .unwrap();
        assert!(runtime.reload_pending());
        assert_eq!(runtime.revision(), previous);
        assert_eq!(
            runtime.confirm_station_replacements(&original),
            Err(RuntimeError::Rejected)
        );
        state.lock().unwrap().staged = true;
        assert_eq!(runtime.poll_reload(clock()), Ok(false));
        assert_eq!(runtime.revision(), previous);
        assert!(state.lock().unwrap().attempts.contains(&"commit"));
        if matches!(shutdown, Shutdown::DuringCommit) {
            let adapter_candidate = adapter(PORT, runtime.settings(PORT).unwrap()).unwrap();
            let now = clock().now_ms;
            assert_eq!(
                runtime.replace_adapter(PORT, adapter_candidate, now),
                Err(RuntimeError::Busy)
            );
            state.lock().unwrap().attempts.clear();
            assert!(!runtime.stop(now));
            assert!(runtime.reload_pending());
            assert_eq!(runtime.revision(), previous);
            assert_eq!(state.lock().unwrap().attempts, ["quiesce"]);

            state.lock().unwrap().drained = true;
            assert!(runtime.stop(now + 1));
            assert!(!runtime.reload_pending());
            assert_eq!(runtime.revision(), previous);
            assert_eq!(
                state.lock().unwrap().attempts,
                ["quiesce", "quiesce", "close"]
            );
            continue;
        }
        state.lock().unwrap().finish = true;
        assert_eq!(runtime.poll_reload(clock()), Ok(true));
        assert!(runtime.revision() > previous);
        assert_eq!(
            runtime.confirm_station_replacements(&original),
            Err(RuntimeError::Rejected)
        );
        assert_eq!(runtime.confirm_station_replacements(&replacement), Ok(()));
        assert!(runtime.detached(PORT, previous));
        let incumbent = runtime.revision();
        let owner = media.latest_for(PORT);
        {
            let mut steps = state.lock().unwrap();
            steps.finish = false;
            steps.drained = false;
            steps.attempts.clear();
        }
        devices
            .reload(
                &mut runtime,
                configuration(0, true),
                &Media,
                adapter,
                device,
                clock(),
            )
            .unwrap();
        assert_eq!(runtime.revision(), incumbent);
        assert!(runtime.reload_pending());
        assert!(state.lock().unwrap().attempts.contains(&"reverse"));
        assert!(owner.admits_new_work());
        state.lock().unwrap().reverse_failed = true;
        assert_eq!(runtime.poll_reload(clock()), Ok(false));
        assert!(runtime.reload_pending());
        assert!(!owner.admits_new_work());
        if matches!(shutdown, Shutdown::AfterReverseFailure) {
            assert!(!runtime.stop(0));
            assert_eq!(
                runtime.confirm_station_replacements(&replacement),
                Err(RuntimeError::Rejected)
            );
            state.lock().unwrap().drained = true;
            assert!(runtime.stop(0));
            continue;
        }
        state.lock().unwrap().drained = true;
        assert_eq!(runtime.poll_reload(clock()), Err(RuntimeError::Restore));
        assert!(runtime.detached(PORT, incumbent));
        runtime.reclaim();
        state.lock().unwrap().attempts.clear();
        devices
            .reload(
                &mut runtime,
                configuration(-6, false),
                &media,
                adapter,
                device,
                clock(),
            )
            .unwrap();
        assert!(!runtime.reload_pending());
        assert!(state.lock().unwrap().attempts.contains(&"open"));
        assert!(media.latest_for(PORT).admits_new_work());
        assert!(!owner.admits_new_work());
        assert!(runtime.node(PORT).unwrap().work().is_some());
        assert!(runtime.stop(0));
    }
}

#[test]
fn receiver_and_equipment_commands_stay_with_their_confirmed_port_owner() {
    use crate::{
        command_language::{
            CommandSource, InvocationContext, MacroOutcome, prepare_runtime_action,
        },
        config::resources::candidate::ResourceScope,
        runtime::{
            dtmf::{DigitEvent, DigitOutcome},
            links::LinkEffect,
        },
        site::SiteCommand,
    };

    let configuration = |digit| {
        station_fixture::configuration(
            &[(PORT, "north"), (SECOND, "south")],
            &[
                (
                    SITE,
                    ResourceKind::Command,
                    "",
                    json!({"mappings":{"mute":{"command":digit,"protected":false,
                        "action":"rx_mute_toggle","target":"port"}}}),
                ),
                (
                    SITE,
                    ResourceKind::Macro,
                    "local-mute",
                    json!({"actions":[{"action":"rx_mute_toggle","target":"port"}]}),
                ),
            ],
        )
    };
    let device = |_: &str, _: &ResolvedNodeSettings| {
        Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>)
    };
    let mut runtime =
        station_fixture::start(configuration("A"), &Media, adapter, device, clock()).unwrap();
    let collect = |runtime: &mut Runtime<()>, digit, now: RuntimeClock| {
        assert!(
            runtime
                .digit(
                    PORT,
                    DigitEvent::Digit {
                        digit,
                        now_ms: now.now_ms,
                    },
                )
                .is_none()
        );
        let Some(DigitOutcome::Mapped(input)) =
            runtime.digit(PORT, DigitEvent::Unkey { now_ms: now.now_ms })
        else {
            panic!("completed receiver mapping on unkey");
        };
        input
    };
    let port = PORT.parse().unwrap();
    let inhibit =
        prepare_runtime_action(&json!({"action":"set_transmit_inhibit","enabled":true})).unwrap();
    let permit = |runtime: &mut Runtime<()>, now| {
        let (_, LinkEffect::SiteCommand(SiteCommand::Inhibit(true), permit)) = runtime
            .management_action(port, "operator", &inhibit, now)
            .unwrap()
        else {
            panic!("equipment command from an admitted port");
        };
        permit
    };
    let muted = |runtime: &mut Runtime<()>, local| {
        runtime.node(local).unwrap().radio_receive_status().muted
    };
    let incumbent = runtime.node(PORT).unwrap().command_work().unwrap();
    let sibling = runtime.node(SECOND).unwrap().command_work().unwrap();
    assert_eq!(incumbent.id(), sibling.id());

    // A shared revision number does not make the two active command owners interchangeable.
    let wrong_port = collect(&mut runtime, 'A', clock());
    assert!(matches!(
        runtime.dispatch_mapping(SECOND, wrong_port, clock()),
        Err(RuntimeError::Rejected)
    ));
    let pending = permit(&mut runtime, clock());
    assert!(pending.current(Some(clock().now_ms)));
    assert!(matches!(
        runtime.equipment_macro(SECOND, "local-mute", Some(&pending), clock()),
        Err(RuntimeError::Rejected)
    ));
    assert!(runtime.advance_commands(SECOND, clock()).unwrap().is_none());
    assert!(!muted(&mut runtime, PORT) && !muted(&mut runtime, SECOND));

    let buffered = collect(&mut runtime, 'A', clock());
    let action =
        prepare_runtime_action(&json!({"action":"rx_mute_toggle","target":"port"})).unwrap();
    let admitted = action
        .admit(
            &InvocationContext {
                owner: ResourceScope::Port(port),
                source: CommandSource::Management("operator".into()),
                generation: incumbent.clone(),
                requires_grant: false,
                authorization: None,
            },
            false,
        )
        .unwrap();
    let later = RuntimeClock {
        now_ms: clock().now_ms + 1,
        ..clock()
    };
    station_fixture::reload(
        &mut runtime,
        configuration("B"),
        &Media,
        adapter,
        device,
        later,
    )
    .unwrap();
    assert_ne!(
        runtime.node(PORT).unwrap().command_work().unwrap().id(),
        incumbent.id()
    );
    assert!(!pending.current(Some(later.now_ms)));
    assert!(matches!(
        runtime.dispatch_mapping(PORT, buffered, later),
        Err(RuntimeError::Rejected)
    ));
    assert!(matches!(
        runtime.management_invocation(admitted, later),
        Err(RuntimeError::Rejected)
    ));
    assert!(matches!(
        runtime.equipment_macro(PORT, "local-mute", Some(&pending), later),
        Err(RuntimeError::Rejected)
    ));
    assert!(runtime.advance_commands(PORT, later).unwrap().is_none());
    assert!(!muted(&mut runtime, PORT) && !muted(&mut runtime, SECOND));

    let fresh = collect(&mut runtime, 'B', later);
    assert!(matches!(
        runtime.dispatch_mapping(PORT, fresh, later),
        Ok(LinkEffect::None)
    ));
    assert!(muted(&mut runtime, PORT) && !muted(&mut runtime, SECOND));
    let pending = permit(&mut runtime, later);
    let LinkEffect::CommandQueued(completion) = runtime
        .equipment_macro(PORT, "local-mute", Some(&pending), later)
        .unwrap()
    else {
        panic!("replacement owner admits its own equipment continuation");
    };
    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, later).unwrap() else {
        panic!("expected the local receiver mute command");
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, later).unwrap().is_none());
    assert_eq!(completion.outcome(), Some(MacroOutcome::Completed));
    assert!(!muted(&mut runtime, PORT) && !muted(&mut runtime, SECOND));
    assert!(runtime.stop(later.now_ms));
}

#[test]
fn equipment_macro_retains_callers_deadline_after_a_wait() {
    use crate::command_language::{MacroOutcome, prepare_runtime_action};
    use serde_json::json;
    let mut runtime = command_runtime(
        json!({"macro_limits":{"timing":{"max_duration_ms":10}}}),
        &[
            (
                "macro",
                "parent",
                json!({"actions":[{"action":"pause","timing":{"duration_ms":5}},
            {"action":"set_transmit_inhibit","enabled":true}]}),
            ),
            (
                "macro",
                "child",
                json!({"actions":[{"action":"pause","timing":{"duration_ms":5}},
            {"action":"connect","parameter":"00204"}]}),
            ),
        ],
    );
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let now = |delta| RuntimeClock {
        now_ms: clock().now_ms + delta,
        ..clock()
    };
    let parent = prepare_runtime_action(&json!({"action":"call_macro","macro":"parent"})).unwrap();
    let (_, links::LinkEffect::CommandQueued(_)) = runtime
        .management_action(port, "operator", &parent, now(0))
        .unwrap()
    else {
        panic!("parent admission")
    };
    assert!(runtime.advance_commands(PORT, now(0)).unwrap().is_none());
    let Some((links::LinkEffect::SiteCommand(_, permit), receipt)) =
        runtime.advance_commands(PORT, now(5)).unwrap()
    else {
        panic!("site action from actual parent")
    };
    let links::LinkEffect::CommandQueued(child) = runtime
        .equipment_macro(PORT, "child", Some(&permit), now(5))
        .unwrap()
    else {
        panic!("child admission")
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, now(5)).unwrap().is_none());
    assert!(runtime.advance_commands(PORT, now(5)).unwrap().is_none());
    let effect = runtime.advance_commands(PORT, now(11)).unwrap();
    assert!(
        effect.is_none(),
        "expired equipment child emitted a domain effect"
    );
    assert_eq!(child.outcome(), Some(MacroOutcome::Limit));
    assert!(runtime.stop(now(12).now_ms));
}

#[test]
fn busy_dial_speech_reaches_only_the_originating_radio_while_peer_routes_are_live() {
    use crate::{
        audio::LinkAudioQueue,
        link::{
            AudioPeer, LinkAudio, Mode, PeerInput, PeerSignals, PhoneAccountId, PhoneCallId,
            PhoneSource, SourcePosition,
        },
    };

    struct Quiet(PeerSignals);
    impl PeerInput for Quiet {
        fn source_rate(&self) -> u32 {
            48_000
        }
        fn signals(&self) -> &PeerSignals {
            &self.0
        }
        fn available(&self) -> u64 {
            0
        }
        fn render(&mut self, out: &mut [f32]) -> Option<usize> {
            out.fill(0.0);
            None
        }
    }

    let messages = Arc::new(Mutex::new(Vec::new()));
    let devices = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(
            &[(PORT, "1000")],
            &[
                (
                    PORT,
                    ResourceKind::Radio,
                    "",
                    json!({"duplex_mode": "full"}),
                ),
                (
                    PORT,
                    ResourceKind::TxSignaling,
                    "",
                    json!({"ptt": {"timing": {"hang_ms": 0}}}),
                ),
                (
                    PORT,
                    ResourceKind::RxSignaling,
                    "",
                    json!({"timing": {"kerchunk_max_ms": 0}}),
                ),
            ],
        ),
        &CapturingMedia(messages.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(devices.clone())) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let call = PhoneSource::new(
        PhoneAccountId::new("private").unwrap(),
        1,
        PhoneCallId::new([3; 16]).unwrap(),
        1,
        3,
    )
    .unwrap();
    let private = PeerSignals::for_phone(call.clone());
    assert!(private.authenticate_phone());
    let (wire_peer, mut from_peer) = LinkAudioQueue::new(960, 8).unwrap().into_endpoints();
    let (wire_call, mut from_call) = LinkAudioQueue::new(960, 8).unwrap().into_endpoints();
    let peer = AudioPeer::new(
        "2000",
        Mode::TRANSCEIVE,
        Quiet(PeerSignals::new()),
        wire_peer,
        960,
        0,
    )
    .unwrap();
    let handset = AudioPeer::for_phone(
        &call,
        &private.reply_target(),
        Mode::phone(true),
        Quiet(private),
        wire_call,
        960,
    )
    .unwrap();
    let (mut mixer, mut dispatch) = LinkAudio::new(vec![peer, handset], 960).unwrap();
    let (mut rx, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut station = rx.acquire_pair(&mut tx).unwrap();
    let controller = &mut station.transmit().controller;
    let mut origin = [0.125; 960];
    mixer
        .process(controller, true, &mut origin, SourcePosition::default())
        .unwrap();
    dispatch.dispatch(1);
    for output in [&mut from_peer, &mut from_call] {
        let mut pcm = [0.0; 960];
        assert!(output.read_span(&mut pcm).is_some());
        assert!(
            pcm.contains(&0.125),
            "local carrier reaches each connected recipient"
        );
    }

    let before = messages.lock().unwrap().len();
    runtime
        .queue_phone_dial_failure(PORT, 486, || true)
        .unwrap();
    let mut audible = false;
    let mut leaked = false;
    for _ in 0..40 {
        origin.fill(0.0);
        let keyed = mixer
            .process(controller, false, &mut origin, SourcePosition::default())
            .unwrap();
        audible |= keyed && origin.iter().any(|&x| x > 0.1);
        dispatch.dispatch(1);
        for output in [&mut from_peer, &mut from_call] {
            let mut pcm = [0.0; 960];
            if output.read_span(&mut pcm).is_some() {
                leaked |= pcm.iter().any(|&x| x != 0.0);
            }
        }
    }
    drop(station);
    assert!(runtime.stop(0));
    assert_eq!(&messages.lock().unwrap()[before..], &["The line is busy."]);
    assert!(
        audible,
        "the originating station actually rendered the 486 speech stream"
    );
    assert!(
        !leaked,
        "neither the network destination nor the separate caller may hear the reply"
    );
}

#[test]
fn permanent_group_config_is_expanded_into_ordered_routes() {
    let configuration = station_fixture::configuration(
        &[(PORT, "524950")],
        &[(
            PORT,
            ResourceKind::PermanentGroup,
            "blind-hams",
            json!({
                "remote_node":["506315","506312","506310","506311","506313","506314"],
                "group_name":"The Blind Hams Network"
            }),
        )],
    );
    let mut runtime = station_fixture::start(
        configuration,
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    let events = crate::runtime::scheduler::EventScheduler::new(1, vec![], None).unwrap();
    assert!(!runtime.node(PORT).unwrap().apply_event_groups(&events));
    let routes = runtime
        .node(PORT)
        .unwrap()
        .links()
        .schedule()
        .unwrap()
        .route_specs();
    assert_eq!(
        routes
            .iter()
            .map(|route| route.remote.as_str())
            .collect::<Vec<_>>(),
        ["506315", "506312", "506310", "506311", "506313", "506314"]
    );
    assert!(routes.iter().all(|route| {
        route.group_label.as_deref() == Some("blind-hams")
            && route.group_name.as_deref() == Some("The Blind Hams Network")
    }));
    assert_eq!(
        routes
            .iter()
            .map(|route| route.group_priority)
            .collect::<Vec<_>>(),
        (0..6).map(Some).collect::<Vec<_>>()
    );
    assert!(runtime.stop(0));
}

#[path = "coffee_transition_tests.rs"]
mod coffee_transition;

#[test]
fn webrtc_ingress_checks_exact_session_and_current_endpoint() {
    use crate::link::{AdmissionError, PeerIdentity, PeerSignals, ProtocolId};
    let mut runtime = command_runtime(json!({}), &[]);
    runtime.incoming(PORT, "2000", true).unwrap();
    let id = uuid::Uuid::from_u128(1);
    let identity = PeerIdentity::webrtc(id);
    let endpoint = PeerSignals::for_webrtc(id);
    let regular = PeerSignals::new();
    let replacement = PeerSignals::redirected(&endpoint.reply_target());
    let links = runtime.node(PORT).unwrap().links();
    let attach =
        |links: &mut crate::runtime::links::NodeLinkControl, identity, signals: &PeerSignals| {
            links.attach_ingress(identity, signals.reply_target())
        };

    assert!(identity.operator_alias().is_none());
    let mute_target = format!("webrtc:{id}");
    assert_eq!(
        PeerIdentity::mute_target(&mute_target),
        Ok(identity.clone())
    );
    assert!(PeerIdentity::from_operator(&mute_target).is_err());
    assert!(PeerIdentity::parse(ProtocolId::WebRtc, "2000").is_err());
    assert_eq!(
        attach(links, identity.clone(), &regular),
        Err(AdmissionError::Denied)
    );
    assert_eq!(
        attach(
            links,
            PeerIdentity::from_operator("2000").unwrap(),
            &endpoint
        ),
        Err(AdmissionError::Denied)
    );
    attach(links, identity.clone(), &endpoint).unwrap();
    assert_eq!(
        attach(links, identity.clone(), &replacement),
        Err(AdmissionError::Stale)
    );

    let old_epoch = endpoint.receive_epoch();
    endpoint.set_radio_keyed(true);
    replacement.set_radio_keyed(true);
    endpoint.revoke_webrtc_receive();
    assert_eq!(replacement.receive_epoch(), endpoint.receive_epoch());
    assert!(!replacement.output_radio_keyed(endpoint.receive_epoch()));
    assert!(!endpoint.output_radio_keyed(old_epoch));
    endpoint.end();
    attach(links, identity.clone(), &replacement).unwrap();
    assert_eq!(links.ingress_receive_status().count(), 1);
    assert!(!links.ingress_receive_status().next().unwrap().1.active);
}

#[test]
fn receiver_and_peer_recall_their_own_previous_link_destinations() {
    use crate::{
        link::{PeerIdentity, PeerSignals},
        runtime::links::LinkEffect,
    };
    let mut runtime = command_runtime(json!({}), &[]);
    runtime.incoming(PORT, "2000", true).unwrap();
    let reply = PeerSignals::new().reply_target();
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), reply.clone())
        .unwrap();

    for (source, dial, expected) in [
        (None, "*200123#", "00123"),
        (Some(&reply), "*24000#", "4000"),
    ] {
        assert!(matches!(
            enter_mapping(&mut runtime, PORT, source, "*40#", 1000),
            Err(RuntimeError::Rejected)
        ));
        let LinkEffect::Connect(attempt) =
            enter_mapping(&mut runtime, PORT, source, dial, 1001).unwrap()
        else {
            panic!("link monitor dial");
        };
        assert_eq!(attempt.remote(), expected);
        runtime.node(PORT).unwrap().links().cancel_connect(attempt);
    }
    for (source, expected) in [(None, "00123"), (Some(&reply), "4000")] {
        let LinkEffect::VerifyCommandTarget(request) =
            enter_mapping(&mut runtime, PORT, source, "*40#", 1002).unwrap()
        else {
            panic!("recalled target for directory verification");
        };
        assert_eq!(request.command.node, expected);
        assert_eq!(request.reply.as_ref(), source);
    }
    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", 1003);
    assert!(runtime.stop(1003));
}

#[test]
fn management_dtmf_status_feedback_reports_rejection_and_expiry() {
    use crate::{
        command_language::{MacroOutcome, prepare_runtime_action},
        runtime::links::LinkEffect,
    };

    let status = prepare_runtime_action(&json!({"action":"execute_dtmf","digits":"*70#"})).unwrap();
    let port = PORT.parse().unwrap();
    let at = |now_ms| RuntimeClock { now_ms, ..clock() };
    for (outcome, text) in [
        (MacroOutcome::Rejected, "Requested operation is unavailable"),
        (MacroOutcome::Limit, "Command failed"),
    ] {
        let mut runtime = command_runtime(
            json!({"macro_limits":{"timing":{"max_duration_ms":50}}}),
            &[],
        );
        let (_, LinkEffect::CommandQueued(response)) = runtime
            .management_action(port, "operator", &status, at(1000))
            .unwrap()
        else {
            panic!("queued status request");
        };
        let (effect, receipt) = runtime.advance_commands(PORT, at(1000)).unwrap().unwrap();
        assert!(matches!(
            effect.into_response(),
            (LinkEffect::Telemetry(LinkAction::Status, None), true)
        ));
        assert!(runtime.advance_commands(PORT, at(1050)).unwrap().is_none());
        assert!(runtime.command_feedback(PORT, &response).is_none());
        if outcome == MacroOutcome::Rejected {
            receipt.settle(false);
            assert!(runtime.advance_commands(PORT, at(1050)).unwrap().is_none());
        } else {
            assert!(runtime.advance_commands(PORT, at(1051)).unwrap().is_none());
            receipt.settle(true);
        }
        assert_eq!(response.outcome(), Some(outcome));
        assert_eq!(
            runtime.command_feedback(PORT, &response).as_deref(),
            Some(text)
        );
        assert!(runtime.stop(1052));
    }
}

#[test]
fn linked_peers_inject_status_digits_and_receive_their_own_reply() {
    use crate::{
        command_language::MacroOutcome,
        link::{PeerIdentity, PeerSignals},
        runtime::links::LinkEffect,
    };

    let mut runtime = command_runtime(
        json!({"mappings":{
            "status-digits":{"command":"A","action":"execute_dtmf","digits":"*70#","protected":false}
        }}),
        &[],
    );
    runtime.incoming(PORT, "2000", true).unwrap();
    let peer = PeerSignals::new();
    let reply = peer.reply_target();
    runtime
        .node(PORT)
        .unwrap()
        .links()
        .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), reply.clone())
        .unwrap();
    let LinkEffect::CommandQueued(request) =
        enter_mapping(&mut runtime, PORT, Some(&reply), "A#", clock().now_ms).unwrap()
    else {
        panic!("linked peer's mapped digit sequence should be admitted");
    };
    let (effect, receipt) = runtime.advance_commands(PORT, clock()).unwrap().unwrap();
    let (effect, local_operator) = effect.into_response();
    assert!(!local_operator);
    let LinkEffect::Telemetry(LinkAction::Status, Some(target)) = effect else {
        panic!("expected an addressed status reply");
    };
    assert_eq!(target, reply);
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    assert_eq!(request.outcome(), Some(MacroOutcome::Completed));
    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", clock().now_ms);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn management_dtmf_receipt_keeps_the_controller_link_status_text() {
    use crate::{command_language::prepare_runtime_action, runtime::links::LinkEffect};
    let mut runtime = command_runtime(serde_json::json!({}), &[]);
    let port = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let action =
        prepare_runtime_action(&serde_json::json!({"action":"execute_dtmf","digits":"*70#"}))
            .unwrap();
    let (_, LinkEffect::CommandQueued(response)) = runtime
        .management_action(port, "operator", &action, clock())
        .unwrap()
    else {
        panic!("DTMF application command queued");
    };
    assert!(runtime.command_feedback(PORT, &response).is_none());
    let Some((effect, admission)) = runtime.advance_commands(PORT, clock()).unwrap() else {
        panic!("mapped status command");
    };
    assert!(matches!(
        effect.into_response(),
        (
            LinkEffect::Telemetry(crate::command::LinkAction::Status, None),
            true
        )
    ));
    admission.settle(true);
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    assert!(
        runtime
            .command_feedback(PORT, &response)
            .unwrap()
            .to_ascii_lowercase()
            .contains("no links")
    );

    let other =
        prepare_runtime_action(&serde_json::json!({"action":"execute_dtmf","digits":"123#"}))
            .unwrap();
    let (_, LinkEffect::CommandQueued(other_response)) = runtime
        .management_action(port, "operator", &other, clock())
        .unwrap()
    else {
        panic!("non-command queued for evaluation");
    };
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    assert!(runtime.command_feedback(PORT, &other_response).is_none());
    assert!(runtime.command_feedback(PORT, &response).is_some());
}

#[test]
fn mapped_status_with_an_overlong_display_keeps_the_completed_command_receipt() {
    use crate::{
        command_language::{MacroOutcome, prepare_runtime_action},
        messages::{CatalogError, LinkDisplayMode, Message, MessageCatalog},
        runtime::links::LinkEffect,
    };
    // This complete English source fits the catalog's sample node "2000". A real six-digit
    // node makes the configured display 128 bytes; the other two forms are the stock ones.
    let (head, status) = crate::messages::ENGLISH
        .split_once("link-status =\n")
        .unwrap();
    let (_, tail) = status.split_once("    .tts =").unwrap();
    let english = format!(
        "{head}link-status =\n    .text = The remote node is connected to this station. Please use the following node number when reporting the status of the link: {{ $peer }}\n    .tts ={tail}"
    );
    let catalog = MessageCatalog::from_sources("en-US", &english, None).unwrap();
    assert_eq!(
        catalog.format(&Message::LinkStatus {
            count: 1,
            peer: "524951",
            mode: LinkDisplayMode::Transceive
        }),
        Err(CatalogError::OutputTooLong)
    );
    let config = station_fixture::configuration_with_catalog(
        &[(PORT, "North")],
        &[(
            PORT,
            ResourceKind::Allstarlink,
            "",
            json!({"node_number":1000}),
        )],
        &english,
    );
    let mut runtime = station_fixture::start(
        config,
        &Media,
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    )
    .unwrap();
    runtime.incoming(PORT, "524951", true).unwrap();
    let action = prepare_runtime_action(&json!({"action":"execute_dtmf","digits":"*70#"})).unwrap();
    let (_, LinkEffect::CommandQueued(response)) = runtime
        .management_action(PORT.parse().unwrap(), "operator", &action, clock())
        .unwrap()
    else {
        panic!("expected the mapped status command")
    };
    let (effect, receipt) = runtime.advance_commands(PORT, clock()).unwrap().unwrap();
    assert!(matches!(
        effect.into_response(),
        (LinkEffect::Telemetry(LinkAction::Status, None), true)
    ));
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    assert_eq!(response.outcome(), Some(MacroOutcome::Completed));
    assert_eq!(
        runtime.command_feedback(PORT, &response).as_deref(),
        Some("Command completed")
    );
    runtime.node(PORT).unwrap().links().ended("524951");
    runtime.peer_detached(PORT, "524951", clock().now_ms);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn injected_dtmf_retains_rf_provenance_and_cues_a_pending_nested_status_macro() {
    use crate::{command_language::prepare_runtime_action, runtime::links::LinkEffect};

    let mut runtime = command_runtime(
        json!({"mappings":{"status":{"command":"*95","protected":false,"action":"call_macro","macro":"outer"}}}),
        &[
            (
                "macro",
                "outer",
                json!({"actions":[{"action":"pause","timing":{"duration_ms":25}},{"action":"call_macro","macro":"status"}]}),
            ),
            (
                "macro",
                "status",
                json!({"actions":[{"action":"link_status"}]}),
            ),
        ],
    );
    let port = PORT.parse().unwrap();
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut owner = tx.acquire().unwrap();
    let clock_at = |now_ms| RuntimeClock { now_ms, ..clock() };
    let mut command_keys_rf = || {
        let mut output = [0.0; 4800];
        owner
            .state()
            .controller
            .process_audio(false, false, &[], &mut output)
    };

    for (request, operator, start) in [
        (json!({"action":"call_macro","macro":"outer"}), false, 1000),
        (json!({"action":"execute_dtmf","digits":"*95#"}), true, 1100),
    ] {
        let action = prepare_runtime_action(&request).unwrap();
        assert!(matches!(
            runtime.management_action(port, "operator", &action, clock_at(start)),
            Ok((_, LinkEffect::CommandQueued(_)))
        ));
        assert!(
            runtime
                .advance_commands(PORT, clock_at(start))
                .unwrap()
                .is_none()
        );
        assert_eq!(command_keys_rf(), operator);
        let Some((effect, admission)) = runtime
            .advance_commands(PORT, clock_at(start + 25))
            .unwrap()
        else {
            panic!("nested status reply");
        };
        assert!(
            matches!(effect.into_response(), (LinkEffect::Telemetry(LinkAction::Status, None), actual) if actual == operator)
        );
        admission.settle(true);
        assert!(
            runtime
                .advance_commands(PORT, clock_at(start + 26))
                .unwrap()
                .is_none()
        );
    }

    drop(owner);
    assert!(runtime.stop(1200));
}

#[test]
fn telemetry_enable_macro_changes_named_playback_on_the_invoking_port() {
    use crate::command_language::{MacroOutcome, prepare_runtime_action};
    use crate::runtime::links::LinkEffect;
    use ResourceKind::{Macro, Tail};
    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = station_fixture::start(
        station_fixture::configuration(&[(PORT, "North"), (SECOND, "South")], &[
            (SITE, Tail, "net-tail", json!({"content":"Net tail","enabled":false})),
            (PORT, Macro, "begin-net", json!({"actions":[
                {"action":"set_telemetry_enabled","kind":"tail","name":"net-tail","enabled":true}
            ]})),
            (PORT, Macro, "end-net", json!({"actions":[
                {"action":"set_telemetry_enabled","kind":"tail","name":"net-tail","enabled":false}
            ]})),
            (SITE, ResourceKind::Radio, "", json!({"duplex_mode":"full"})),
            (SITE, ResourceKind::TxSignaling, "", json!({"ptt":{"timing":{"hang_ms":0}}})),
            (SITE, ResourceKind::RxSignaling, "", json!({"timing":{"kerchunk_max_ms":0}})),
        ]),
        &CapturingMedia(captured.clone()),
        adapter,
        |_, _| Ok(Box::new(Device(Arc::new(Mutex::new(Vec::new())))) as Box<dyn DeviceHandoff>),
        clock(),
    ).unwrap();
    let start_macro = |runtime: &mut Runtime<()>, name| {
        let action = prepare_runtime_action(&json!({"action":"call_macro","macro":name})).unwrap();
        let (_, effect) = runtime
            .management_action(PORT.parse().unwrap(), "operator", &action, clock())
            .unwrap();
        assert!(matches!(effect, LinkEffect::CommandQueued(_)));
        let (effect, receipt) = runtime.advance_commands(PORT, clock()).unwrap().unwrap();
        assert!(matches!(effect, LinkEffect::None));
        receipt.settle(true);
        assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
        let completion = runtime
            .node(PORT)
            .unwrap()
            .take_command_completion()
            .unwrap();
        assert_eq!(completion.outcome, MacroOutcome::Completed);
    };
    let mut handles =
        [PORT, SECOND].map(|port| runtime.node(port).unwrap().register_audio().unwrap());
    let traffic = |(rx, tx): &mut RuntimeAudioOwners<()>| {
        let mut generation = rx.acquire_pair(tx).unwrap();
        let controller = &mut generation.transmit().controller;
        controller.process_audio(true, false, &[], &mut [0.0; 960]);
        controller.process_audio(false, false, &[], &mut [0.0; 960]);
    };
    traffic(&mut handles[0]);
    runtime.prepare_messages(clock());
    assert!(captured.lock().unwrap().is_empty());
    start_macro(&mut runtime, "begin-net");
    for handle in &mut handles {
        traffic(handle);
    }
    runtime.prepare_messages(clock());
    assert_eq!(*captured.lock().unwrap(), ["Net tail"]);
    start_macro(&mut runtime, "end-net");
    traffic(&mut handles[0]);
    runtime.prepare_messages(clock());
    assert_eq!(*captured.lock().unwrap(), ["Net tail"]);
    drop(handles);
    assert!(runtime.stop(0));
}

#[test]
fn dispatch_operator_phone_dial_and_hangup_preserve_their_own_authority() {
    use crate::{
        command_language::{PhoneHangupTarget, prepare_runtime_action},
        link::{PeerIdentity, PeerSignals},
        runtime::{dtmf::DigitEvent, links::LinkEffect},
        site::SiteCommand,
    };
    use argon2::{Argon2, PasswordHasher, password_hash::SaltString};

    let mut runtime = command_runtime(json!({}), &[]);
    let digest = Argon2::default()
        .hash_password(b"1234", &SaltString::from_b64("c29tZXNhbHQ").unwrap())
        .unwrap()
        .to_string();
    runtime.incoming(PORT, "2000", true).unwrap();
    let peer = PeerSignals::new();
    let reply = peer.reply_target();
    let links = runtime.node(PORT).unwrap().links();
    links.configure_admin(&digest, &digest, 100);
    links
        .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), reply.clone())
        .unwrap();

    for digit in "*6805550100#".chars() {
        assert!(
            runtime
                .digit(
                    PORT,
                    DigitEvent::Digit {
                        digit,
                        now_ms: 1000
                    }
                )
                .is_none()
        );
    }
    enter_mapping(&mut runtime, PORT, None, "*8001234#", 1001).unwrap();
    let LinkEffect::PhoneDial(number, dial_permit) =
        enter_mapping(&mut runtime, PORT, None, "*6805550100#", 1002).unwrap()
    else {
        panic!("unlocked RF dial");
    };
    assert_eq!(number.as_str(), "5550100");
    assert!(dial_permit.rf_operator());
    assert!(dial_permit.phone_reply().is_none());
    assert!(dial_permit.current(Some(1100)));
    assert!(!dial_permit.current(Some(1101)));

    enter_mapping(&mut runtime, PORT, Some(&reply), "*8001234#", 1003).unwrap();
    for digits in ["*6805550100#", "*681#"] {
        assert!(matches!(
            enter_mapping(&mut runtime, PORT, Some(&reply), digits, 1004),
            Err(RuntimeError::Rejected)
        ));
    }
    let LinkEffect::PhoneHangup(PhoneHangupTarget::UniqueOutgoing, hangup_permit) =
        enter_mapping(&mut runtime, PORT, None, "*681#", 1005).unwrap()
    else {
        panic!("RF hangup targets the originating port's outgoing call");
    };
    assert!(hangup_permit.rf_operator());
    assert!(hangup_permit.current(Some(1005)));
    let LinkEffect::SiteCommand(SiteCommand::Inhibit(true), inhibit_permit) =
        enter_mapping(&mut runtime, PORT, None, "*910#", 1005).unwrap()
    else {
        panic!("RF inhibit belongs to the same directly unlocked source");
    };
    assert!(inhibit_permit.rf_operator());
    assert!(inhibit_permit.current(Some(1100)));
    enter_mapping(&mut runtime, PORT, None, "*801#", 1006).unwrap();
    assert!(!dial_permit.current(Some(1006)));
    assert!(!hangup_permit.current(Some(1006)));
    assert!(!inhibit_permit.current(Some(1006)));

    let hangup =
        prepare_runtime_action(&json!({"action":"phone_hangup","parameter":"all"})).unwrap();
    let (owner, effect) = runtime
        .management_action(PORT.parse().unwrap(), "operator", &hangup, clock())
        .unwrap();
    assert_eq!(owner, PORT);
    let LinkEffect::PhoneHangup(PhoneHangupTarget::All, permit) = effect else {
        panic!("typed hangup can address all calls on its port");
    };
    assert!(permit.current(Some(1006)));
    assert!(!permit.rf_operator());
    assert!(permit.phone_reply().is_none());

    peer.end();
    runtime.node(PORT).unwrap().links().ended("2000");
    runtime.peer_detached(PORT, "2000", 1007);
    assert!(runtime.stop(1007));
    assert!(!permit.current(Some(1007)));
}

#[test]
fn authenticated_phone_message_feedback_returns_pcm_only_to_its_caller() {
    use crate::{
        audio::PcmRead,
        link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource},
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({"mappings":{
            "notice":{"command":"A","action":"message","message":"{ notice }","destination":"local","protected":false},
            "recorded_notice":{"command":"B","action":"message","protected":false}
        }}),
        &[(
            "message",
            "notice",
            json!({
                "dtmf_id":"7",
                "locales":{"en-US":{"text":"Private notice.","tts":"Private notice.","morse":"NOTICE"}},
                "playback":{"destination":"peers"}
            }),
        )],
        &CapturingMedia(spoken.clone()),
    );
    let source = PhoneSource::new(
        PhoneAccountId::new("voice").unwrap(),
        1,
        PhoneCallId::new([19; 16]).unwrap(),
        1,
        1,
    )
    .unwrap();
    let caller = PeerSignals::for_reverse_phone(source.clone());
    assert!(caller.authenticate_phone());
    let reply = caller.reply_target();
    for command in ["A#", "B7#"] {
        let links = runtime.node(PORT).unwrap().links();
        let mut completed = command
            .chars()
            .filter_map(|digit| links.phone_digit(&source, digit, 1000, reply.clone()));
        let Some(DigitOutcome::Mapped(input)) = completed.next() else {
            panic!("expected the caller's configured message command for {command}");
        };
        assert!(completed.next().is_none());
        let LinkEffect::PrivatePhoneMedia(target, mut stream) =
            runtime.dispatch_mapping(PORT, input, clock()).unwrap()
        else {
            panic!("expected a private message stream for {command}");
        };
        assert_eq!(target, reply);
        let mut private = [0.0; 960];
        assert_eq!(stream.render(&mut private), PcmRead::Samples(960));
        assert!(private.iter().all(|&sample| sample == 0.25));
    }
    assert_eq!(
        *spoken.lock().unwrap(),
        ["Private notice.", "Private notice."]
    );
    let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
    let mut rf = vec![0.0; 12_016];
    tx.acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(false, false, &[], &mut rf);
    assert!(rf.iter().all(|&sample| sample == 0.0));
    assert!(runtime.stop(0));
}

#[test]
fn dispatch_reverse_phone_attachment_and_voice_menu_are_caller_private() {
    use crate::{
        command_language::{HostAction, prepare_runtime_action},
        link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource},
        phone_dtmf::PhoneDtmfAction,
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };

    let mut runtime = command_runtime(
        json!({"mappings":{"query":{"command":"A","action":"controller_query","operation":"link_status","protected":false}}}),
        &[],
    );
    let source = PhoneSource::new(
        PhoneAccountId::new("voice").unwrap(),
        1,
        PhoneCallId::new([14; 16]).unwrap(),
        1,
        1,
    )
    .unwrap();
    let caller = PeerSignals::for_reverse_phone(source.clone());
    let reply = caller.reply_target();
    let complete = |runtime: &mut Runtime, digits: &str, now_ms| {
        let links = runtime.node(PORT).unwrap().links();
        let mut completed = None;
        for symbol in digits.chars() {
            if let Some(outcome) = links.phone_digit(&source, symbol, now_ms, reply.clone()) {
                assert!(completed.replace(outcome).is_none());
            }
        }
        completed
    };
    assert!(complete(&mut runtime, "*3#", 1000).is_none());
    assert!(caller.authenticate_phone());
    let Some(DigitOutcome::Mapped(attach)) = complete(&mut runtime, "*3#", 1001) else {
        panic!("authenticated caller attachment");
    };
    let at = |now_ms| RuntimeClock { now_ms, ..clock() };
    let LinkEffect::PrivatePhoneControl(target, HostAction::PhoneGrammar(action), attach_permit) =
        runtime.dispatch_mapping(PORT, attach, at(1001)).unwrap()
    else {
        panic!("bare transceive attaches this caller, without dialing a link");
    };
    assert_eq!(target, reply);
    assert!(matches!(&*action, PhoneDtmfAction::Attach(None)));
    assert_eq!(attach_permit.phone_reply(), Some(&reply));
    assert!(!attach_permit.rf_operator());

    let LinkEffect::VoiceMenu(false, rf_permit) =
        enter_mapping(&mut runtime, PORT, None, "*87#", 1002).unwrap()
    else {
        panic!("RF voice menu belongs to the calling receiver");
    };
    assert!(rf_permit.rf_operator());
    assert!(rf_permit.phone_reply().is_none());
    let Some(DigitOutcome::Mapped(exit)) = complete(&mut runtime, "*88#", 1003) else {
        panic!("caller exit binding");
    };
    let LinkEffect::VoiceMenu(true, exit_permit) =
        runtime.dispatch_mapping(PORT, exit, at(1003)).unwrap()
    else {
        panic!("exact caller's voice menu exit");
    };
    assert_eq!(exit_permit.phone_reply(), Some(&reply));
    assert!(!exit_permit.rf_operator());

    let Some(DigitOutcome::Mapped(query)) = complete(&mut runtime, "A#", 1004) else {
        panic!("caller's link status binding");
    };
    assert!(matches!(
        runtime.dispatch_mapping(PORT, query, at(1004)).unwrap().into_response(),
        (LinkEffect::Telemetry(LinkAction::Status, Some(target)), false) if target == reply
    ));
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "A#", 1004)
            .unwrap()
            .into_response(),
        (LinkEffect::Telemetry(LinkAction::Status, None), true)
    ));

    let direct = prepare_runtime_action(&json!({"action":"enter_voice_menu"})).unwrap();
    assert!(matches!(
        runtime.management_action(PORT.parse().unwrap(), "operator", &direct, clock()),
        Err(RuntimeError::Rejected)
    ));
    caller.end();
    assert!(!attach_permit.current(Some(1004)));
    assert!(!exit_permit.current(Some(1004)));
    assert!(rf_permit.current(Some(1004)));
    assert!(runtime.stop(1004));
}

#[test]
fn dispatch_link_rejection_cues_the_operator_without_dialing_or_forwarding() {
    use crate::{
        audio::PcmRead,
        command_language::prepare_runtime_action,
        link::{AdmissionError, PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource},
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };

    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({"mappings":{"remote_digit":{"command":"A","action":"send_command_digit","digit":"D","protected":false}}}),
        &[],
        &CapturingMedia(messages.clone()),
    );
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "*31000#", 1000),
        Ok(LinkEffect::None)
    ));
    assert!(matches!(
        enter_mapping(&mut runtime, PORT, None, "A3123456#", 1001),
        Ok(LinkEffect::None)
    ));
    assert_eq!(
        *messages.lock().unwrap(),
        [
            "Connection to node,1,0,0,0 rejected because it would create a link loop",
            "Remote commands are not supported for node,3,1,2,3,4,5,6",
        ]
    );

    let source = PhoneSource::new(
        PhoneAccountId::new("voice").unwrap(),
        1,
        PhoneCallId::new([15; 16]).unwrap(),
        1,
        1,
    )
    .unwrap();
    let caller = PeerSignals::for_reverse_phone(source.clone());
    assert!(caller.authenticate_phone());
    let reply = caller.reply_target();
    let links = runtime.node(PORT).unwrap().links();
    let input = "*31000#"
        .chars()
        .filter_map(|digit| links.phone_digit(&source, digit, 1002, reply.clone()))
        .collect::<Vec<_>>();
    let [DigitOutcome::Mapped(input)] = <[_; 1]>::try_from(input).unwrap() else {
        panic!("one authenticated caller's self-connect command");
    };
    let LinkEffect::PrivatePhoneMedia(target, mut stream) = runtime
        .dispatch_mapping(
            PORT,
            input,
            RuntimeClock {
                now_ms: 1002,
                ..clock()
            },
        )
        .unwrap()
    else {
        panic!("loop rejection goes back to the exact caller");
    };
    assert_eq!(target, reply);
    let mut output = [0.0; 960];
    assert_eq!(stream.render(&mut output), PcmRead::Samples(960));
    assert!(output.iter().any(|sample| *sample != 0.0));
    let status = messages.lock().unwrap().clone();
    assert_eq!(status.len(), 3);
    assert_eq!(status[0], status[2]);

    let request = prepare_runtime_action(
        &json!({"action":"send_command_digit","parameter":"3123456","digit":"D"}),
    )
    .unwrap();
    assert!(matches!(
        runtime.management_action(PORT.parse().unwrap(), "operator", &request, clock()),
        Err(RuntimeError::Link(AdmissionError::UnsupportedRoute))
    ));
    assert_eq!(*messages.lock().unwrap(), status);
    assert!(
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .manager()
            .snapshot()
            .is_empty()
    );
    assert!(runtime.next_link().is_none());
    assert!(runtime.stop(1003));
}

#[test]
fn link_rejection_feedback_follows_the_requesting_peer_or_injected_digits() {
    use crate::{
        command_language::MacroOutcome,
        link::{PeerIdentity, PeerSignals},
        runtime::{dtmf::DigitOutcome, links::LinkEffect},
    };

    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({"mappings":{"test_loop":{"command":"A","action":"call_macro","macro":"test_loop","protected":false}}}),
        &[
            ("echolink", "", json!({"telemetry":"demand"})),
            (
                "macro",
                "test_loop",
                json!({"actions":[{"action":"execute_dtmf","digits":"*31000#"}]}),
            ),
        ],
        &CapturingMedia(messages.clone()),
    );
    let caller = PeerSignals::new().reply_target();
    let other = PeerSignals::new().reply_target();
    for (remote, reply) in [("3002000", &caller), ("3002001", &other)] {
        runtime.incoming(PORT, remote, true).unwrap();
        runtime
            .node(PORT)
            .unwrap()
            .links()
            .attach_ingress(PeerIdentity::from_operator(remote).unwrap(), reply.clone())
            .unwrap();
        assert!(!runtime.echo_telemetry_allows(PORT, reply, clock().now_ms));
    }

    let links = runtime.node(PORT).unwrap().links();
    let input = "*31000#"
        .chars()
        .find_map(|digit| {
            match links.peer_digit("3002000", digit, clock().now_ms, caller.clone()) {
                Some(DigitOutcome::Mapped(input)) => Some(input),
                _ => None,
            }
        })
        .expect("self-connect command from the active EchoLink peer");
    assert!(matches!(
        runtime.dispatch_mapping(PORT, input, clock()),
        Ok(LinkEffect::None)
    ));
    assert!(runtime.echo_telemetry_allows(PORT, &caller, clock().now_ms));
    assert!(!runtime.echo_telemetry_allows(PORT, &other, clock().now_ms));
    let rejection = "Connection to node,1,0,0,0 rejected because it would create a link loop";
    assert_eq!(*messages.lock().unwrap(), [rejection]);

    let LinkEffect::CommandQueued(response) =
        enter_mapping(&mut runtime, PORT, None, "A#", clock().now_ms).unwrap()
    else {
        panic!("queued local self-connect macro");
    };
    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, clock()).unwrap() else {
        panic!("specific rejection already queued for the injected command");
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
    assert_eq!(response.outcome(), Some(MacroOutcome::Completed));
    assert_eq!(*messages.lock().unwrap(), [rejection, rejection]);
    assert!(runtime.next_link().is_none());
    for remote in ["3002000", "3002001"] {
        runtime.node(PORT).unwrap().links().ended(remote);
        runtime.peer_detached(PORT, remote, clock().now_ms);
    }
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn local_announcement_rejects_an_overlong_reference_without_playing_its_prefix() {
    use crate::command_language::prepare_runtime_action;

    let name = format!("test-{}", "a".repeat(58));
    let spoken = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[(
            "message",
            &name,
            json!({"speech":{"text":"Station ready."},"morse":{"text":"READY"}}),
        )],
        &CapturingMedia(spoken.clone()),
    );
    let announce = |runtime: &mut Runtime, reference: &str| {
        let action = prepare_runtime_action(&json!({
            "action":"message", "message":format!("{{ {reference} }}"), "destination":"local"
        }))
        .unwrap();
        runtime.management_action(PORT.parse().unwrap(), "operator", &action, clock())
    };

    assert!(matches!(
        announce(&mut runtime, &format!("{name}x")),
        Err(RuntimeError::Rejected)
    ));
    assert!(spoken.lock().unwrap().is_empty());
    assert!(matches!(
        announce(&mut runtime, &name),
        Ok((_, links::LinkEffect::None))
    ));
    assert_eq!(*spoken.lock().unwrap(), ["Station ready."]);
    assert!(runtime.stop(clock().now_ms));
}

#[test]
fn clock_forecast_uses_the_selected_port_message_and_captured_minute() {
    use crate::command_language::prepare_runtime_action;

    let played = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "message",
                "station-clock",
                json!({
                    "speech":{"text":"Station clock { $time }."}, "morse":{"text":"TIME"}
                }),
            ),
            (
                "message",
                "station-ready",
                json!({
                    "speech":{"text":"Station ready."}, "morse":{"text":"READY"}
                }),
            ),
        ],
        &CapturingMedia(played.clone()),
    );
    let first = clock();
    let next = RuntimeClock {
        now_ms: first.now_ms + 60_000,
        wall_seconds: first.wall_seconds + 60,
        civil: Some((
            CivilTime::new(2026, 9, 15, Weekday::Tuesday, 9, 8).unwrap(),
            0,
        )),
        ..first
    };
    let forecast = |at| {
        runtime
            .forecast_clock_speech(at)
            .into_iter()
            .map(|source| source.text)
            .filter(|text| text.starts_with("Station "))
            .collect::<Vec<_>>()
    };
    let earlier = forecast(first);
    let later = forecast(next);
    for speech in [&earlier, &later] {
        assert_eq!(speech.len(), 1);
        assert!(speech[0].starts_with("Station clock "));
    }
    assert_ne!(earlier, later);
    assert_eq!(forecast(first), earlier);
    use crate::config::resources::candidate::ResourceScope;
    let port = PORT.parse().unwrap();
    let scoped = runtime.forecast_selected_clock_speech(first);
    assert!(
        scoped
            .iter()
            .map(|(_, source)| source.clone())
            .eq(runtime.forecast_clock_speech(first))
    );
    assert!(!scoped.is_empty());
    let active = runtime.modular_configuration().unwrap();
    let expected = &active.scopes[&ResourceScope::Port(port)].messages;
    for (origin, _) in &scoped {
        assert_eq!(origin.port(), port);
        assert!(origin.admits_new_work());
        assert!(std::ptr::eq(origin.messages(), expected.as_ref()));
    }
    assert!(
        runtime
            .forecast_clock_speech(RuntimeClock {
                civil: None,
                ..next
            })
            .is_empty()
    );
    assert!(played.lock().unwrap().is_empty());

    let action = prepare_runtime_action(
        &json!({"action":"message","message":"station-clock","destination":"local"}),
    )
    .unwrap();
    runtime
        .management_action(PORT.parse().unwrap(), "operator", &action, next)
        .unwrap();
    assert_eq!(*played.lock().unwrap(), later);
    scoped[0].0.retire();
    assert!(runtime.forecast_selected_clock_speech(first).is_empty());
    assert!(!runtime.forecast_clock_speech(first).is_empty());
    assert!(runtime.stop(next.now_ms));
}

fn scheduled_link_warning_runtime(messages: Arc<Mutex<Vec<String>>>) -> Runtime<()> {
    command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "macro",
                "connect",
                json!({"actions":[{"action":"connect","parameter":"00200"}]}),
            ),
            (
                "macro",
                "warning",
                json!({"actions":[{"action":"call_macro","macro":"warning-speech"}]}),
            ),
            (
                "macro",
                "warning-speech",
                json!({"actions":[{"action":"message","message":"{ scheduled-link-change }","destination":"local"}]}),
            ),
            (
                "event",
                "dawn",
                json!({"start":{"at":"every day at 0:04 in UTC","macro":"connect","warnings":[{"at":"every day at 0:02 in UTC","macro":"warning"}]}}),
            ),
        ],
        &CapturingMedia(messages),
    )
}

#[test]
fn scheduled_speech_forecast_counts_pauses_and_nested_calls_against_the_macro_limits() {
    for (max_actions, max_depth, include_nested) in [(3, 2, false), (4, 1, false), (4, 2, true)] {
        let played = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = command_runtime_media(
            PORT,
            json!({"macro_limits":{"max_actions":max_actions,"max_depth":max_depth}}),
            &[
                (
                    "macro",
                    "dispatch",
                    json!({"actions":[
                        {"action":"message","message":"Forecast first.","destination":"local"},
                        {"action":"pause","timing":{"duration_ms":10}},
                        {"action":"call_macro","macro":"nested"}
                    ]}),
                ),
                (
                    "macro",
                    "nested",
                    json!({"actions":[
                        {"action":"message","message":"Forecast nested.","destination":"local"}
                    ]}),
                ),
                (
                    "event",
                    "dawn",
                    json!({"start":{"at":"every day at 0:02 in UTC","macro":"dispatch"}}),
                ),
            ],
            &CapturingMedia(played.clone()),
        );
        let speech = runtime.forecast_clock_speech(event_clock(120));
        let event_speech: Vec<_> = speech
            .iter()
            .map(|s| s.text.as_str())
            .filter(|text| text.starts_with("Forecast "))
            .collect();
        let expected: &[&str] = if include_nested {
            &["Forecast first.", "Forecast nested."]
        } else {
            &["Forecast first."]
        };
        assert_eq!(
            event_speech, expected,
            "{max_actions} actions, depth {max_depth}"
        );
        assert!(played.lock().unwrap().is_empty());
        assert!(runtime.stop(event_clock(120).now_ms));
    }
}

#[test]
fn scheduled_window_end_forecasts_the_closing_message_and_polls_link_status_in_order() {
    use crate::{command::LinkAction, runtime::links::LinkEffect};

    let played = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "message",
                "closing",
                json!({"locales":{"en-US":{
                    "text":"Schedule state { $event-kind }.",
                    "tts":"Schedule state { $event-kind }.",
                    "morse":"WINDOW CLOSED"
                }}}),
            ),
            (
                "macro",
                "open",
                json!({"actions":[{"action":"link_status"}]}),
            ),
            (
                "macro",
                "close",
                json!({"actions":[
                    {"action":"link_status"},
                    {"action":"message","message":"{ closing }","destination":"local"}
                ]}),
            ),
            (
                "event",
                "window",
                json!({
                    "start":{"at":"every day at 0:02 in UTC","macro":"open"},
                    "end":{"at":"every day at 0:03 in UTC","macro":"close"}
                }),
            ),
        ],
        &CapturingMedia(played.clone()),
    );
    let request_link_status = |runtime: &mut Runtime, at| {
        let Some((LinkEffect::Telemetry(LinkAction::Status, None), receipt)) =
            runtime.advance_commands(PORT, at).unwrap()
        else {
            panic!("scheduled link status");
        };
        receipt.settle(true);
    };
    let opening = event_clock(120);
    request_link_status(&mut runtime, opening);
    assert!(runtime.advance_commands(PORT, opening).unwrap().is_none());

    let forecast = |runtime: &Runtime, at| {
        runtime
            .forecast_clock_speech(at)
            .into_iter()
            .map(|source| source.text)
            .filter(|text| text.starts_with("Schedule state "))
            .collect::<Vec<_>>()
    };
    let closing = event_clock(180);
    assert!(forecast(&runtime, event_clock(179)).is_empty());
    let end_speech = forecast(&runtime, closing);
    assert_eq!(end_speech, ["Schedule state \u{2066}end\u{2069}."]);
    assert!(played.lock().unwrap().is_empty());

    request_link_status(&mut runtime, closing);
    assert!(played.lock().unwrap().is_empty());
    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, closing).unwrap() else {
        panic!("scheduled closing message");
    };
    receipt.settle(true);
    assert!(runtime.advance_commands(PORT, closing).unwrap().is_none());
    assert_eq!(*played.lock().unwrap(), end_speech);
    assert!(forecast(&runtime, closing).is_empty());
    assert!(runtime.stop(closing.now_ms));
}

#[test]
fn warning_at_its_start_boundary_is_silent_in_forecast_and_playback() {
    let played = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = command_runtime_media(
        PORT,
        json!({}),
        &[
            (
                "macro",
                "start",
                json!({"actions":[{"action":"message","message":"Event started.","destination":"local"}]}),
            ),
            (
                "macro",
                "warning",
                json!({"actions":[{"action":"message","message":"Event starts soon.","destination":"local"}]}),
            ),
            (
                "event",
                "dawn",
                json!({"start":{"at":"every day at 0:02 in UTC","macro":"start","warnings":[{"at":"every day at 0:02 in UTC","macro":"warning"}]}}),
            ),
        ],
        &CapturingMedia(played.clone()),
    );
    let due = event_clock(120);
    assert!(
        runtime
            .forecast_clock_speech(RuntimeClock { civil: None, ..due })
            .is_empty()
    );
    let forecast: Vec<_> = runtime
        .forecast_clock_speech(due)
        .into_iter()
        .map(|source| source.text)
        .filter(|text| text.starts_with("Event "))
        .collect();
    assert_eq!(forecast, ["Event started."]);
    assert!(played.lock().unwrap().is_empty());

    for _ in 0..2 {
        let Some((links::LinkEffect::None, receipt)) = runtime.advance_commands(PORT, due).unwrap()
        else {
            panic!("expected a scheduled message action");
        };
        receipt.settle(true);
        assert!(runtime.advance_commands(PORT, due).unwrap().is_none());
    }
    assert_eq!(*played.lock().unwrap(), forecast);
    assert!(runtime.stop(due.now_ms));
}

#[test]
fn scheduled_operator_queries_stop_their_macro_and_preserve_the_next_station_status_event() {
    use crate::{command::LinkAction, command_language::MacroOutcome, runtime::links::LinkEffect};

    for operation in ["link_status", "status"] {
        let played = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = command_runtime_media(
            PORT,
            json!({}),
            &[
                (
                    "macro",
                    "query",
                    json!({"actions":[
                        {"action":"controller_query","operation":operation},
                        {"action":"message","message":"After operator query.","destination":"local"}
                    ]}),
                ),
                (
                    "event",
                    "query",
                    json!({"start":{"at":"every day at 0:02 in UTC","macro":"query"}}),
                ),
                (
                    "macro",
                    "station-status",
                    json!({"actions":[{"action":"link_status"}]}),
                ),
                (
                    "event",
                    "station-status",
                    json!({"start":{"at":"every day at 0:03 in UTC","macro":"station-status"}}),
                ),
            ],
            &CapturingMedia(played.clone()),
        );
        let query = event_clock(120);
        assert!(runtime.advance_commands(PORT, query).unwrap().is_none());
        assert_eq!(
            runtime
                .node(PORT)
                .unwrap()
                .take_command_completion()
                .unwrap()
                .outcome,
            MacroOutcome::Rejected,
            "{operation}"
        );
        assert!(played.lock().unwrap().is_empty());

        let next = event_clock(180);
        let Some((LinkEffect::Telemetry(LinkAction::Status, None), receipt)) =
            runtime.advance_commands(PORT, next).unwrap()
        else {
            panic!("the next station status event must still dispatch after {operation}");
        };
        receipt.settle(true);
        assert!(runtime.advance_commands(PORT, next).unwrap().is_none());
        assert_eq!(
            runtime
                .node(PORT)
                .unwrap()
                .take_command_completion()
                .unwrap()
                .outcome,
            MacroOutcome::Completed
        );
        assert!(runtime.stop(next.now_ms));
    }
}

#[test]
fn dispatch_forecasts_nested_warning_speech_without_consuming_the_event() {
    use crate::runtime::links::LinkEffect;

    let messages = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = scheduled_link_warning_runtime(messages.clone());
    let at = event_clock;
    let forecasts = |runtime: &Runtime, seconds| {
        runtime
            .forecast_clock_speech(at(seconds))
            .into_iter()
            .map(|source| source.text)
            .filter(|text| text.contains("Connecting"))
            .collect::<Vec<_>>()
    };
    assert!(forecasts(&runtime, 119).is_empty());
    let unsynchronized = RuntimeClock {
        civil: None,
        ..at(120)
    };
    assert!(runtime.forecast_clock_speech(unsynchronized).is_empty());
    let forecast = forecasts(&runtime, 120);
    let [spoken] = forecast.as_slice() else {
        panic!("one pending link-change warning");
    };
    assert!(spoken.contains("2 minutes"));
    assert!(spoken.contains(&render::telemetry_speech("00200", &["00200"])));
    assert_eq!(forecasts(&runtime, 120), forecast);
    assert!(messages.lock().unwrap().is_empty());

    let Some((LinkEffect::None, receipt)) = runtime.advance_commands(PORT, at(120)).unwrap() else {
        panic!("normal event admission still sees the warning exactly once");
    };
    receipt.settle(true);
    assert_eq!(*messages.lock().unwrap(), forecast);
    assert!(forecasts(&runtime, 120).is_empty());
    assert!(runtime.advance_commands(PORT, at(121)).unwrap().is_none());
    assert!(runtime.stop(at(122).now_ms));
}

#[test]
fn scheduled_warning_uses_the_playback_clock_before_its_first_sample() {
    for (playback_second, refreshed, audible) in
        [(120, false, true), (130, true, true), (240, false, false)]
    {
        let messages = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = scheduled_link_warning_runtime(messages.clone());
        let (_, mut audio) = runtime.node(PORT).unwrap().register_audio().unwrap();
        let mut generation = audio.acquire().unwrap();
        let controller = &mut generation.state().controller;
        // Establish the controller's normal quarter-second idle interval before admission.
        controller.process_audio(false, false, &[], &mut [0.0; 12_000]);
        let Some((links::LinkEffect::None, receipt)) =
            runtime.advance_commands(PORT, event_clock(120)).unwrap()
        else {
            panic!("scheduled warning was not queued");
        };
        receipt.settle(true);
        let initial = messages.lock().unwrap().clone();
        assert_eq!(initial.len(), 1);
        assert!(initial[0].contains("2 minutes"));

        let mut output = [0.0; 960];
        controller.process_audio(false, false, &[], &mut output);
        assert!(output.iter().all(|sample| *sample == 0.0));
        runtime.prepare_messages(event_clock(playback_second));
        controller.process_audio(false, false, &[], &mut output);
        assert!(
            output
                .iter()
                .all(|sample| *sample == if audible { 0.25 } else { 0.0 }),
            "playback at {playback_second}"
        );
        if refreshed {
            let prepared = messages.lock().unwrap();
            assert_eq!(prepared.len(), 2);
            assert!(prepared[1].contains("1 minute, and 50 seconds"));
        } else {
            assert_eq!(*messages.lock().unwrap(), initial);
        }
        drop(generation);
        assert!(runtime.stop(event_clock(playback_second).now_ms));
    }
}

#[test]
fn clock_forecast_preserves_morse_when_announcer_uses_an_empty_spoken_form() {
    let at = event_clock(120);
    let scope = crate::config::resources::candidate::ResourceScope::Port(PORT.parse().unwrap());
    for (pattern, spoken) in [(r#"{ "" }"#, ""), ("Station clock.", "Station clock.")] {
        let media = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = command_runtime_media(
            PORT,
            json!({}),
            &[(
                "message",
                "time-announcement",
                json!({"locales":{"en-US":{
                    "text":"Station time", "morse":"TIME", "tts":pattern
                }}}),
            )],
            &CapturingMedia(media.clone()),
        );
        let catalog = &runtime.modular_configuration().unwrap().scopes[&scope]
            .messages
            .catalog;
        let rendered = crate::time::TimeAnnouncement::format_with_fragments(
            9,
            7,
            crate::time::TimeFormat::TwelveHour,
            catalog,
        )
        .unwrap();
        assert_eq!(
            (rendered.text(), rendered.morse(), rendered.speech()),
            ("Station time", "TIME", spoken)
        );
        let forecast = runtime.forecast_clock_speech(at);
        assert!(forecast.iter().all(|source| !source.text.is_empty()));
        assert_eq!(
            forecast
                .iter()
                .filter(|source| source.text == "Station clock.")
                .count(),
            usize::from(!spoken.is_empty())
        );
        assert!(media.lock().unwrap().is_empty());
        assert!(runtime.stop(at.now_ms));
    }
}
