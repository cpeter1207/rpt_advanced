use super::*;
use crate::{
    fixture::station::{self, LOCAL, SITE},
    host::tests::{clock, services},
    link::session::tests::{Input, private_phone_peer_on},
    management::{access::AccessProvisioning, native::AccountCredentials},
    media::text::tests::{SpeechFixture, preparer},
    phone::PhoneLogin,
};
use serde_json::json;
use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const OWNER: &str = "d9b08a5d-d8e7-4dc7-a429-fc1cb9081180";

fn keypad(host: &mut Host, source: &PhoneSource, now: &mut RuntimeClock, digits: &str) {
    for digit in digits.chars() {
        now.now_ms += 1;
        assert!(host.private_voice_phone_digit(source, digit, now.now_ms, *now));
    }
}

fn radio_keypad(host: &mut Host, now: &mut RuntimeClock, digits: &str) {
    for digit in digits.chars() {
        now.now_ms += 1;
        assert!(host.private_voice_rf_digit(
            LOCAL,
            DigitEvent::Digit {
                digit,
                now_ms: now.now_ms
            },
            *now,
        ));
    }
}

#[track_caller]
fn until(host: &mut Host, now: &mut RuntimeClock, condition: impl Fn(&Host) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !condition(host) {
        assert!(
            Instant::now() < deadline,
            "phone IVR fixture did not advance"
        );
        now.now_ms += 1;
        host.pump_voice(*now);
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn phone_ivr_keeps_drafts_private_marks_playback_and_publishes_announcements() {
    exercise_phone_ivr(false);
}

#[test]
fn phone_ivr_edits_only_port_announcements_and_preserves_audio_on_interval_change() {
    exercise_phone_ivr(true);
}

fn exercise_phone_ivr(edit_existing: bool) {
    const MAX_MESSAGES: usize = 3;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let directory = std::env::temp_dir().join(format!(
        "rpt-ivr-review-{}",
        rptadv_peer_support::working_files::transaction::new_identity().unwrap()
    ));
    let store = Arc::new(
        VoiceStore::open(
            directory.join("voice"),
            voice_storage::Limits {
                max_messages: MAX_MESSAGES,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let socket = directory.join("accounts");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let access = Access::new(
        serde_json::from_value::<AccessProvisioning>(json!({
            "account_socket":socket, "issuer":"https://fixture.local"
        }))
        .unwrap(),
    );
    let shutdown = AtomicBool::new(false);
    let account_enabled = AtomicBool::new(true);
    let voice_allowed = AtomicBool::new(true);
    let announcements_allowed = AtomicBool::new(true);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !shutdown.load(Ordering::Acquire) {
                let Ok((mut peer, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                let mut input = Vec::new();
                peer.read_to_end(&mut input).unwrap();
                let request: serde_json::Value = serde_json::from_slice(&input).unwrap();
                let result = match request["op"].as_str().unwrap() {
                    "authority" => {
                        assert_eq!(request["id"], OWNER);
                        let mut grants = Vec::new();
                        if announcements_allowed.load(Ordering::Acquire) {
                            grants.push(json!({"permission":"announcement_management","port":LOCAL}));
                        }
                        if voice_allowed.load(Ordering::Acquire) {
                            grants.push(json!({"permission":"voice_messaging"}));
                        }
                        json!({
                            "account_id":OWNER, "username":"operator", "managed":true,
                            "enabled":account_enabled.load(Ordering::Acquire), "effective_grants":grants
                        })
                    }
                    "policy-edit" => {
                        let grants = request["value"]["grants"].as_array().unwrap();
                        let permits = |permission: &str| {
                            grants.iter().any(|grant| grant["permission"] == permission)
                        };
                        voice_allowed.store(permits("voice_messaging"), Ordering::Release);
                        announcements_allowed.store(
                            permits("announcement_management"),
                            Ordering::Release,
                        );
                        json!({})
                    }
                    operation => panic!("unexpected account fixture operation: {operation}"),
                };
                peer.write_all(&serde_json::to_vec(&json!({"result":result})).unwrap())
                    .unwrap();
            }
        });
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _stop = Stop(&shutdown);
        let mut rows = vec![
            (
                LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                LOCAL,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            ),
            (
                SITE,
                ResourceKind::Mailbox,
                "100",
                json!({"first_name":"Radio","callsign":"N0TEST","owner_account":OWNER}),
            ),
        ];
        if edit_existing {
            let commands = rpt_advanced_core::command_language::CommandLanguage::standard();
            let optional = ["disconnect_links", "reconnect_links", "echo_telemetry"];
            let disabled = commands
                .mappings
                .into_iter()
                .filter(|(key, mapping)| {
                    mapping.command.contains('7') && !optional.contains(&key.as_str())
                })
                .map(|(key, _)| (key, json!({"binding_enabled":false})))
                .collect::<serde_json::Map<_, _>>();
            rows.extend([
                (
                    LOCAL,
                    ResourceKind::Command,
                    "",
                    json!({"terminator":"7","mappings":disabled}),
                ),
                (
                    LOCAL,
                    ResourceKind::Announcement,
                    "first",
                    json!({
                        "name":"First notice","enabled":false,"content":"First notice"
                    }),
                ),
                (
                    LOCAL,
                    ResourceKind::Announcement,
                    "second",
                    json!({
                        "enabled":false,"content":"Second notice"
                    }),
                ),
                (
                    SITE,
                    ResourceKind::Announcement,
                    "site-only",
                    json!({
                        "enabled":false,"content":"Site announcement"
                    }),
                ),
            ]);
        }
        let configuration = station::prepare(&[(LOCAL, "1000", json!({}))], &rows);
        let port: ResourceId = LOCAL.parse().unwrap();
        let scope = ResourceScope::Port(port);
        let mailbox = configuration.runtime().scopes[&scope].mailboxes.effective["100"]
            .binding
            .id;
        let pin = rpt_advanced_core::config::hash_mailbox_pin("1234", &[3; 16]).unwrap();
        let version = "ff000000-0000-4000-8000-000000000001".parse().unwrap();
        let credentials =
            AccountCredentials::fixture(&[(mailbox, CredentialSlot::Pin, version, pin.as_bytes())]);
        let speech = Arc::<SpeechFixture>::default();
        let mut now = clock();
        let mut host = Host::fixture_start_with_credentials(
            configuration,
            preparer(Arc::clone(&speech)),
            services(),
            Instant::now(),
            now,
            None,
            credentials,
        )
        .unwrap();
        assert_eq!(
            host.voice_mode(LOCAL, None, false, now.now_ms),
            Err(RuntimeError::Unavailable)
        );
        let access = Arc::new(access);
        host.install_voice_services(Arc::clone(&store), Some(Arc::clone(&access)));
        let (published, announcements) = mpsc::channel();
        host.install_voice_announcement_publisher(Arc::new(
            move |owner, scope, member, minutes, audio| {
                published
                    .send((owner, scope, member, minutes, audio))
                    .unwrap();
                Ok(())
            },
        ));

        let (phone, state) = private_phone_peer_on(LOCAL);
        state.lock().unwrap().continuous_async = true;
        let source = host.phone_calls.admit(phone, now.now_ms).unwrap();
        let reply = host.phone_reply(&source).unwrap();
        host.phone_calls
            .start_transport(&source, &reply, &mut host.peer_io)
            .unwrap();
        let profiles = &host.runtime.modular_configuration().unwrap().scopes[&scope].mailboxes;
        let credentials = host.radio_preparation.credentials.as_ref().unwrap();
        assert_eq!(
            host.phone_calls
                .authenticate_scoped(
                    &source,
                    &reply,
                    profiles,
                    |mailbox| credentials.get(mailbox.binding.id, CredentialSlot::Pin),
                    ("100", "1234"),
                    now.now_ms
                )
                .unwrap(),
            PhoneLogin::Authenticated
        );
        host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
            .unwrap();
        let key = Source::Phone(source.clone());
        if edit_existing {
            keypad(&mut host, &source, &mut now, "*88#");
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));
            keypad(&mut host, &source, &mut now, "*887");
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(!reply.ended());
            assert!(!reply.phone_media_allowed());
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();

            // A keypad digit that arrives before the next service turn first
            // completes the expired command, even with a remapped terminator.
            let timeout = host.runtime.modular_configuration().unwrap().scopes[&scope]
                .commands
                .language
                .inactivity_timeout_ms;
            keypad(&mut host, &source, &mut now, "*88");
            now.now_ms += timeout;
            keypad(&mut host, &source, &mut now, "1");
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(reply.phone_authenticated());
            assert!(!reply.phone_media_allowed());
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();

            // The periodic service turn must also execute an expired Exit
            // when the caller does not send another digit.
            keypad(&mut host, &source, &mut now, "*88");
            now.now_ms += timeout - 1;
            host.pump_voice(now);
            assert!(host.voice.sessions.contains_key(&key));
            now.now_ms += 1;
            host.pump_voice(now);
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(reply.phone_authenticated());
            assert!(!reply.phone_media_allowed());
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();

            keypad(&mut host, &source, &mut now, "1#*37");
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Folders));
            assert!(!reply.phone_media_allowed());
            keypad(&mut host, &source, &mut now, "*0#*37");
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(reply.phone_media_allowed());
            assert!(!host.phone_calls.pending_radio_attachments().is_empty());
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();
            assert!(!reply.phone_media_allowed());
        }
        if !edit_existing {
            let replaced = host.voice.sessions[&key].prompt.clone().unwrap();
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();
            assert!(!replaced.pending());
            let exited = host.voice.sessions[&key].prompt.clone().unwrap();
            host.voice_mode(LOCAL, Some(&reply), true, now.now_ms)
                .unwrap();
            assert!(!exited.pending());
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(!reply.phone_media_allowed());

            access
                .fixture_policy_edit(json!([{"permission":"voice_messaging"}]))
                .unwrap();
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();
            keypad(&mut host, &source, &mut now, "4#");
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));
            assert!(announcements.try_recv().is_err());
            access
                .fixture_policy_edit(json!([
                    {"permission":"voice_messaging"},
                    {"permission":"announcement_management"}
                ]))
                .unwrap();
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();

            keypad(&mut host, &source, &mut now, "1#1#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Waiting(..)
            ));
            keypad(&mut host, &source, &mut now, "1#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Waiting(..)
            ));
            until(&mut host, &mut now, |host| {
                matches!(host.voice.sessions[&key].stage, Stage::Inbox)
            });
            assert!(host.voice.sessions[&key].inbox.is_empty());
            assert!(host.voice.sessions[&key].playing.is_none());

            keypad(&mut host, &source, &mut now, "*0#*0#2#999#");
            let missing_destination = &host.voice.sessions[&key];
            assert!(matches!(missing_destination.stage, Stage::Menu));
            assert!(missing_destination.followup.is_some());
            assert!(store.list(mailbox, unix_ms()).unwrap().is_empty());
        }
        let ready = |host: &Host| {
            host.voice
                .sessions
                .get(&key)
                .is_some_and(|s| matches!(s.stage, Stage::Record { started: true, .. }))
        };
        let review = |host: &Host| {
            host.voice
                .sessions
                .get(&key)
                .is_some_and(|s| matches!(s.stage, Stage::Review(_)))
        };
        keypad(&mut host, &source, &mut now, "2#100##");
        assert!(
            !ready(&host),
            "the finish key during the prompt must not arm capture"
        );
        until(&mut host, &mut now, ready);
        assert!(!reply.phone_media_allowed());
        let capture = |host: &mut Host, now: &mut RuntimeClock, level, delivered| {
            state
                .lock()
                .unwrap()
                .input
                .push_back(Input::Audio(vec![level; 1_600]));
            until(host, now, |_| state.lock().unwrap().input.is_empty());
            keypad(host, &source, now, "#");
            assert!(review(host));
            assert_eq!(store.list(mailbox, unix_ms()).unwrap().len(), delivered);
        };
        capture(&mut host, &mut now, 0.15, 0);
        keypad(&mut host, &source, &mut now, "1#");
        assert!(host.voice.sessions[&key].followup.is_some());
        until(&mut host, &mut now, |host| {
            host.voice.sessions[&key].followup.is_none()
        });
        keypad(&mut host, &source, &mut now, "2#");
        assert!(!ready(&host));
        until(&mut host, &mut now, ready);
        capture(&mut host, &mut now, 0.25, 0);
        keypad(&mut host, &source, &mut now, "*0#");
        assert!(matches!(
            host.voice.sessions[&key].stage,
            Stage::Destination
        ));
        assert!(store.list(mailbox, unix_ms()).unwrap().is_empty());
        keypad(&mut host, &source, &mut now, "100#");
        until(&mut host, &mut now, ready);
        capture(&mut host, &mut now, 0.35, 0);
        keypad(&mut host, &source, &mut now, "3#");
        until(&mut host, &mut now, |host| {
            matches!(host.voice.sessions[&key].stage, Stage::Menu)
                && host.voice.sessions[&key].followup.is_none()
        });
        let messages = store.list(mailbox, unix_ms()).unwrap();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].unread);

        keypad(&mut host, &source, &mut now, "1#1#");
        let inbox = |host: &Host| matches!(host.voice.sessions[&key].stage, Stage::Inbox);
        until(&mut host, &mut now, inbox);
        keypad(&mut host, &source, &mut now, "2#");
        assert!(store.list(mailbox, unix_ms()).unwrap()[0].unread);
        if !edit_existing {
            keypad(&mut host, &source, &mut now, "1#");
            let empty = &host.voice.sessions[&key];
            assert!(matches!(empty.stage, Stage::Inbox));
            assert_eq!(empty.index, empty.inbox.len());
            assert!(empty.playing.is_none());
            assert!(store.list(mailbox, unix_ms()).unwrap()[0].unread);
        }

        keypad(&mut host, &source, &mut now, "*0#1#");
        until(&mut host, &mut now, inbox);
        keypad(&mut host, &source, &mut now, "1#");
        assert!(store.list(mailbox, unix_ms()).unwrap()[0].unread);
        if !edit_existing {
            until(&mut host, &mut now, |host| {
                host.voice.sessions[&key]
                    .playing
                    .as_ref()
                    .is_some_and(|(_, receipt)| receipt.pending())
            });
            let receipt = host.voice.sessions[&key]
                .playing
                .as_ref()
                .unwrap()
                .1
                .clone();

            // Starting to dial Skip must stop playback before its terminator.
            keypad(&mut host, &source, &mut now, "2");
            assert!(!receipt.pending());
            assert!(!receipt.played());
            assert!(host.voice.sessions[&key].playing.is_none());
            keypad(&mut host, &source, &mut now, "#");
            assert!(store.list(mailbox, unix_ms()).unwrap()[0].unread);

            keypad(&mut host, &source, &mut now, "*0#1#");
            until(&mut host, &mut now, inbox);
            keypad(&mut host, &source, &mut now, "1#");
        }
        until(&mut host, &mut now, |_| {
            !store.list(mailbox, unix_ms()).unwrap()[0].unread
        });
        keypad(&mut host, &source, &mut now, "3#");
        until(&mut host, &mut now, |_| {
            store.list(mailbox, unix_ms()).unwrap()[0].saved
        });
        assert_eq!(
            store.list(mailbox, unix_ms()).unwrap()[0].id,
            messages[0].id
        );
        assert!(!reply.phone_media_allowed());
        until(&mut host, &mut now, |host| {
            let phone = &host.voice.sessions[&key];
            inbox(host) && phone.prompt.is_none() && phone.followup.is_none()
        });

        if !edit_existing {
            // Save moves the reviewed message out of the inbox and into Saved.
            keypad(&mut host, &source, &mut now, "*0#2#");
            until(&mut host, &mut now, inbox);
            let saved = &host.voice.sessions[&key].inbox;
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].id, messages[0].id);
            assert!(saved[0].saved);
            assert!(!saved[0].unread);
        }
        keypad(&mut host, &source, &mut now, "*0#");
        assert!(matches!(host.voice.sessions[&key].stage, Stage::Folders));
        keypad(&mut host, &source, &mut now, "*0#");
        assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));
        assert!(host.voice_permitted(
            &host.voice.sessions[&key],
            Permission::AnnouncementManagement
        ));
        keypad(&mut host, &source, &mut now, "4#1#");
        if edit_existing {
            let choices: Vec<_> = host
                .voice_announcements(port)
                .map(|(id, name)| (id, name.to_owned()))
                .collect();
            assert_eq!(
                choices.len(),
                2,
                "site-only announcements are outside this port's menu"
            );
            let first = choices[0].0;
            let second = choices[1].0;
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::AnnouncementChoice(0)
            ));
            keypad(&mut host, &source, &mut now, "*0#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Announcement
            ));
            assert!(matches!(
                announcements.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            keypad(&mut host, &source, &mut now, "1#1#1#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::AnnouncementChoice(0)
            ));
            keypad(&mut host, &source, &mut now, "2#*0#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::AnnouncementChoice(0)
            ));
            keypad(&mut host, &source, &mut now, "2#11#");
            until(&mut host, &mut now, |host| {
                matches!(host.voice.sessions[&key].stage, Stage::Menu)
            });
            let (owner, target, member, minutes, audio) = announcements.try_recv().unwrap();
            assert_eq!(owner.to_string(), OWNER);
            assert_eq!((target, member, minutes), (scope, Some(first), 11));
            assert!(
                audio.is_empty(),
                "changing the interval must retain the stored audio"
            );

            keypad(&mut host, &source, &mut now, "4#1#1#3#7#");
            until(&mut host, &mut now, ready);
            capture(&mut host, &mut now, 0.4, 1);
            keypad(&mut host, &source, &mut now, "3#");
            until(&mut host, &mut now, |host| {
                matches!(host.voice.sessions[&key].stage, Stage::Menu)
            });
            let (owner, target, member, minutes, audio) = announcements.try_recv().unwrap();
            assert_eq!(owner.to_string(), OWNER);
            assert_eq!((target, member, minutes), (scope, Some(second), 7));
            assert!(
                voice_storage::decode_clip(&audio, 48_000)
                    .unwrap()
                    .samples
                    .iter()
                    .any(|sample| sample.abs() > 0.1)
            );
            keypad(&mut host, &source, &mut now, "4#");
        }
        assert!(matches!(
            host.voice.sessions[&key].stage,
            Stage::Announcement
        ));
        if !edit_existing {
            keypad(&mut host, &source, &mut now, "0#14#");
            until(&mut host, &mut now, ready);
            capture(&mut host, &mut now, 0.2, 1);
            keypad(&mut host, &source, &mut now, "*0#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Interval {
                    member: None,
                    record: true
                }
            ));
            keypad(&mut host, &source, &mut now, "*0#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Announcement
            ));
            assert!(matches!(
                announcements.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
        }
        keypad(&mut host, &source, &mut now, "0#15#");
        until(&mut host, &mut now, ready);
        capture(&mut host, &mut now, 0.4, 1);
        assert!(matches!(
            announcements.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        keypad(&mut host, &source, &mut now, "3#");
        until(&mut host, &mut now, |host| {
            matches!(host.voice.sessions[&key].stage, Stage::Menu)
        });
        let (owner, target, edit, minutes, audio) = announcements.try_recv().unwrap();
        assert_eq!(owner.to_string(), OWNER);
        assert_eq!((target, edit, minutes), (scope, None, 15));
        let decoded = voice_storage::decode_clip(&audio, 48_000).unwrap();
        assert!(decoded.samples.iter().any(|sample| sample.abs() > 0.1));
        assert!(!reply.phone_media_allowed());

        let idle_ms = host.runtime.modular_configuration().unwrap().scopes[&scope]
            .policy
            .voice_inactivity_ms;
        let rf = Source::Rf(LOCAL.into());
        host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
        let prompt = host.voice.sessions[&rf].prompt.clone().unwrap();
        now.now_ms += idle_ms;
        host.pump_voice(now);
        assert!(prompt.pending(), "the RF login prompt is still queued");
        assert!(host.voice.sessions.contains_key(&rf));

        // Deliver the RF player's successful completion at the controlled clock.
        prompt.complete();
        host.pump_voice(now);
        now.now_ms += idle_ms - 1;
        host.pump_voice(now);
        assert!(host.voice.sessions.contains_key(&rf));
        now.now_ms += 1;
        host.pump_voice(now);
        assert!(!host.voice.sessions.contains_key(&rf));
        assert!(host.voice.sessions.contains_key(&key));

        assert!(!host.private_voice_rf_digit(LOCAL, DigitEvent::Lost, now));
        host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
        radio_keypad(&mut host, &mut now, "9");
        assert!(host.private_voice_rf_digit(LOCAL, DigitEvent::Lost, now));
        let digit_timeout = host.runtime.modular_configuration().unwrap().scopes[&scope]
            .commands
            .language
            .inactivity_timeout_ms;
        for attempt in 1..=3 {
            if attempt == 1 {
                radio_keypad(&mut host, &mut now, "100");
                now.now_ms += digit_timeout - 1;
                host.pump_voice(now);
                assert!(matches!(host.voice.sessions[&rf].stage, Stage::Login));
                now.now_ms += 1;
                host.pump_voice(now);
                assert!(matches!(host.voice.sessions[&rf].stage, Stage::Pin(_)));
                assert!(host.voice.sessions[&rf].digits.symbols().is_empty());
                radio_keypad(&mut host, &mut now, "4321#");
            } else {
                radio_keypad(&mut host, &mut now, "100#4321#");
            }
            if attempt < 3 {
                let session = &host.voice.sessions[&rf];
                assert!(matches!(session.stage, Stage::Login));
                assert_eq!(session.failures, attempt);
            }
        }
        assert!(!host.voice.sessions.contains_key(&rf));
        assert_eq!(store.list(mailbox, unix_ms()).unwrap().len(), 1);

        host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
        let mailbox_prompt = host.voice.sessions[&rf].prompt.clone().unwrap();
        radio_keypad(&mut host, &mut now, "*#");
        assert!(mailbox_prompt.pending());
        assert!(matches!(host.voice.sessions[&rf].stage, Stage::Login));

        radio_keypad(&mut host, &mut now, "100");
        assert!(!mailbox_prompt.pending() && !mailbox_prompt.played());
        now.now_ms += digit_timeout;
        // The first key of Back arrives before the next routine timer turn.
        radio_keypad(&mut host, &mut now, "*");
        assert!(matches!(&host.voice.sessions[&rf].stage, Stage::Pin(number) if number == "100"));
        radio_keypad(&mut host, &mut now, "0#");
        let login = &host.voice.sessions[&rf];
        assert!(matches!(login.stage, Stage::Login));
        assert_eq!(login.mailbox, None);
        assert_eq!(login.failures, 0);

        radio_keypad(&mut host, &mut now, "100#12#");
        let pin_wait = &host.voice.sessions[&rf];
        assert!(matches!(&pin_wait.stage, Stage::Pin(number) if number == "100"));
        assert_eq!(pin_wait.mailbox, None);
        radio_keypad(&mut host, &mut now, "1234#");
        assert!(matches!(host.voice.sessions[&rf].stage, Stage::Menu));
        // Back has no parent here, and reverse patch is a phone-only choice.
        radio_keypad(&mut host, &mut now, "*0#3#");
        assert!(matches!(host.voice.sessions[&rf].stage, Stage::Menu));
        assert!(!reply.phone_media_allowed());
        assert!(host.phone_calls.pending_radio_attachments().is_empty());
        radio_keypad(&mut host, &mut now, "2#100#");
        let recording = |host: &Host| {
            matches!(
                host.voice.sessions[&rf].stage,
                Stage::Record { started: true, .. }
            )
        };
        until(&mut host, &mut now, recording);
        struct RestoreCarrier(bool);
        impl Drop for RestoreCarrier {
            fn drop(&mut self) {
                crate::fixture::REVIEW_CARRIER.store(self.0, Ordering::Release);
            }
        }
        let _carrier = RestoreCarrier(crate::fixture::REVIEW_CARRIER.swap(true, Ordering::AcqRel));
        let captured = |host: &Host| matches!(&host.voice.sessions[&rf].stage, Stage::Record { frames, .. } if frames.len() >= 480);
        until(&mut host, &mut now, captured);
        let before_back = store.list(mailbox, unix_ms()).unwrap();
        assert_eq!(before_back.len(), 1);
        radio_keypad(&mut host, &mut now, "*0#");
        crate::fixture::REVIEW_CARRIER.store(false, Ordering::Release);
        now.now_ms += 1;
        assert!(host.private_voice_rf_digit(LOCAL, DigitEvent::Unkey { now_ms: now.now_ms }, now));
        assert!(matches!(host.voice.sessions[&rf].stage, Stage::Destination));
        assert_eq!(store.list(mailbox, unix_ms()).unwrap(), before_back);
        assert!(!reply.phone_media_allowed());

        radio_keypad(&mut host, &mut now, "100#");
        until(&mut host, &mut now, recording);
        crate::fixture::REVIEW_CARRIER.store(true, Ordering::Release);
        until(&mut host, &mut now, captured);
        crate::fixture::REVIEW_CARRIER.store(false, Ordering::Release);
        now.now_ms += 1;
        assert!(host.private_voice_rf_digit(LOCAL, DigitEvent::Unkey { now_ms: now.now_ms }, now));
        until(&mut host, &mut now, |host| {
            matches!(host.voice.sessions[&rf].stage, Stage::Menu)
                && store.list(mailbox, unix_ms()).unwrap().len() == 2
        });
        let entries = store.list(mailbox, unix_ms()).unwrap();
        let new = entries
            .iter()
            .find(|entry| entry.id != messages[0].id)
            .unwrap();
        assert!(new.unread);
        let clip = store.audio(mailbox, new.id, unix_ms()).unwrap();
        assert!(
            !voice_storage::decode_clip(&clip, 48_000)
                .unwrap()
                .samples
                .is_empty()
        );

        store
            .deposit(mailbox, mailbox, 48_000, &[0.1; 960], unix_ms())
            .unwrap();
        let full = store.list(mailbox, unix_ms()).unwrap();
        assert_eq!(full.len(), MAX_MESSAGES);
        keypad(&mut host, &source, &mut now, "2#100#");
        until(&mut host, &mut now, ready);
        capture(&mut host, &mut now, 0.45, MAX_MESSAGES);
        keypad(&mut host, &source, &mut now, "3#");
        until(&mut host, &mut now, |host| {
            let session = &host.voice.sessions[&key];
            matches!(session.stage, Stage::Menu) && session.followup.is_some()
        });
        assert_eq!(store.list(mailbox, unix_ms()).unwrap(), full);

        keypad(&mut host, &source, &mut now, "1#1#");
        until(&mut host, &mut now, inbox);
        let session = &host.voice.sessions[&key];
        assert_eq!(session.inbox.len(), 2);
        let skipped = session.inbox[0].id;
        let next = session.inbox[1].id;
        keypad(&mut host, &source, &mut now, "2#");
        let session = &host.voice.sessions[&key];
        assert_eq!(session.index, 1);
        let removed = session.inbox[session.index].id;
        assert_eq!(removed, next);
        assert_ne!(removed, skipped);
        assert_eq!(store.list(mailbox, unix_ms()).unwrap(), full);
        keypad(&mut host, &source, &mut now, "4#");
        until(&mut host, &mut now, inbox);
        let retained: Vec<_> = full
            .into_iter()
            .filter(|entry| entry.id != removed)
            .collect();
        assert_eq!(store.list(mailbox, unix_ms()).unwrap(), retained);
        let session = &host.voice.sessions[&key];
        assert_eq!(session.inbox.len(), 1);
        assert_eq!(session.index, session.inbox.len());
        assert_eq!(session.inbox[0].id, skipped);
        assert!(session.inbox[0].unread);

        keypad(&mut host, &source, &mut now, "*0#*0#2#100#");
        until(&mut host, &mut now, ready);
        capture(&mut host, &mut now, 0.5, MAX_MESSAGES - 1);
        keypad(&mut host, &source, &mut now, "3#");
        until(&mut host, &mut now, |host| {
            matches!(host.voice.sessions[&key].stage, Stage::Menu)
                && store.list(mailbox, unix_ms()).unwrap().len() == MAX_MESSAGES
        });
        let mut final_inbox = store.list(mailbox, unix_ms()).unwrap();
        assert!(retained.iter().all(|entry| final_inbox.contains(entry)));
        assert!(
            final_inbox
                .iter()
                .any(|entry| entry.unread && !retained.contains(entry))
        );
        assert!(!reply.phone_media_allowed());

        if !edit_existing {
            keypad(&mut host, &source, &mut now, "1#1#");
            until(&mut host, &mut now, inbox);
            let session = &host.voice.sessions[&key];
            let stale = session.inbox[session.index].id;
            keypad(&mut host, &source, &mut now, "9#");
            let session = &host.voice.sessions[&key];
            assert!(matches!(session.stage, Stage::Inbox));
            assert_eq!(session.inbox[session.index].id, stale);
            assert!(session.playing.is_none());

            // The same mailbox can change through another reader while the phone retains a list.
            store.delete(mailbox, stale, unix_ms()).unwrap();
            final_inbox.retain(|entry| entry.id != stale);
            keypad(&mut host, &source, &mut now, "1#");
            until(&mut host, &mut now, |host| {
                let session = &host.voice.sessions[&key];
                matches!(session.stage, Stage::Menu) && session.followup.is_some()
            });
            assert!(host.voice.sessions[&key].playing.is_none());
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);
            assert!(!reply.phone_media_allowed());
        } else {
            keypad(&mut host, &source, &mut now, "1#1#");
            until(&mut host, &mut now, inbox);
            let listed = &host.voice.sessions[&key].inbox;
            assert_eq!(listed.len(), 2);
            let (first, next) = (listed[0].id, listed[1].id);
            keypad(&mut host, &source, &mut now, "4#");
            until(&mut host, &mut now, inbox);
            let session = &host.voice.sessions[&key];
            assert_eq!(session.index, 0);
            assert_eq!(session.inbox.len(), 1);
            assert_eq!(session.inbox[session.index].id, next);
            assert!(session.inbox[session.index].unread);
            final_inbox.retain(|entry| entry.id != first);
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);
            assert!(reply.phone_authenticated() && !reply.phone_media_allowed());
            keypad(&mut host, &source, &mut now, "*0#*0#");
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));
        }

        keypad(&mut host, &source, &mut now, "2#100#");
        until(&mut host, &mut now, ready);
        capture(&mut host, &mut now, 0.25, final_inbox.len());
        let draft = &host.voice.sessions[&key];
        assert!(matches!(draft.stage, Stage::Review(_)));
        let prompt = draft.prompt.clone().unwrap();
        if !edit_existing {
            // The same operator can manage announcements over RF while the
            // telephone session holds a voicemail draft.
            radio_keypad(&mut host, &mut now, "4#");
            assert!(matches!(
                host.voice.sessions[&rf].stage,
                Stage::Announcement
            ));
            access
                .fixture_policy_edit(json!([
                    {"permission":"voice_messaging"},
                    {"permission":"announcement_management"}
                ]))
                .unwrap();
            host.pump_voice(now);
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Review(_)));
            assert_eq!(
                host.voice.sessions[&key].authority_revision,
                access.authority_revision()
            );

            access
                .fixture_policy_edit(json!([{"permission":"announcement_management"}]))
                .unwrap();
            host.pump_voice(now);
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(!prompt.pending());
            assert!(!reply.ended());
            assert!(!reply.phone_media_allowed());
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);
            assert!(matches!(
                host.voice.sessions[&rf].stage,
                Stage::Announcement
            ));
            assert_eq!(
                host.voice.sessions[&rf].authority_revision,
                access.authority_revision()
            );
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();
            keypad(&mut host, &source, &mut now, "1#2#4#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Announcement
            ));
            assert!(!reply.phone_media_allowed());
            keypad(&mut host, &source, &mut now, "*0#1#2#");
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));

            account_enabled.store(false, Ordering::Release);
            // A command can arrive before the next account reconciliation turn.
            keypad(&mut host, &source, &mut now, "3#");
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));
            assert!(host.voice.sessions[&key].followup.is_some());
            assert!(!reply.phone_media_allowed());
            access.fixture_policy_edit(json!([])).unwrap();
            host.pump_voice(now);
            assert!(host.phone_reply(&source).is_none());
            assert!(!host.voice.sessions.contains_key(&rf));
            host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
            radio_keypad(&mut host, &mut now, "100#1234#");
            let retry = &host.voice.sessions[&rf];
            assert!(matches!(retry.stage, Stage::Login));
            assert_eq!(retry.mailbox, None);
            let retry_prompt = retry.prompt.as_ref().unwrap().clone();
            until(&mut host, &mut now, |_| retry_prompt.played());

            account_enabled.store(true, Ordering::Release);
            radio_keypad(&mut host, &mut now, "100#1234#");
            let no_grants = &host.voice.sessions[&rf];
            assert_eq!(no_grants.mailbox, Some(mailbox));
            assert!(matches!(no_grants.stage, Stage::Menu));
            assert!(matches!(
                host.main_voice_prompt(no_grants),
                Prompt::Unavailable
            ));
            radio_keypad(&mut host, &mut now, "1#2#4#");
            assert!(matches!(host.voice.sessions[&rf].stage, Stage::Menu));
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);
            host.voice_mode(LOCAL, None, true, now.now_ms).unwrap();
        } else {
            assert!(host.retire_phone(&source));
        }
        assert!(!host.voice.sessions.contains_key(&key));
        assert!(!prompt.pending());
        assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);
        assert!(host.fixture_stop(now.now_ms));
    });
    drop(store);
    std::fs::remove_dir_all(directory).unwrap();
}
