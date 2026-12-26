use super::*;
use crate::{
    fixture::station::{self, LOCAL, SITE},
    host::tests::{clock, services},
    link::session::tests::{Input, private_phone_peer_on},
    management::{access::AccessProvisioning, native::AccountCredentials},
    media::text::tests::{SpeechFixture, preparer, prompt_preparer},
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

thread_local! {
    pub(super) static REFUSE_STORAGE_WORKERS: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

impl Host {
    pub(crate) fn fixture_exchange_voice_store(
        &mut self,
        store: Option<Arc<VoiceStore>>,
    ) -> Option<Arc<VoiceStore>> {
        std::mem::replace(&mut self.voice.store, store)
    }
}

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
    exercise_phone_ivr(IvrCase::Publish);
}

#[test]
fn phone_ivr_edits_only_port_announcements_and_preserves_audio_on_interval_change() {
    exercise_phone_ivr(IvrCase::Edit);
}

#[test]
fn removing_a_port_cancels_an_admitted_rf_inbox_read() {
    exercise_phone_ivr(IvrCase::RetirePort);
}

enum IvrCase {
    Publish,
    Edit,
    RetirePort,
}

fn exercise_phone_ivr(case: IvrCase) {
    let edit_existing = matches!(case, IvrCase::Edit);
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
                (
                    LOCAL,
                    ResourceKind::Tail,
                    "first",
                    json!({"name":"First tail","enabled":false,"content":"Tail notice"}),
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
            prompt_preparer(Arc::clone(&speech)),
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
        let (phone, state) = private_phone_peer_on(LOCAL);
        state.lock().unwrap().continuous_async = true;
        let source = host.phone_calls.admit(phone, now.now_ms).unwrap();
        let reply = host.phone_reply(&source).unwrap();
        host.phone_calls
            .start_transport(&source, &reply, &mut host.peer_io)
            .unwrap();
        if matches!(case, IvrCase::RetirePort) {
            host.install_voice_services(Arc::clone(&store), Some(Arc::clone(&access)));
            host.pump_voice(now);
            assert_eq!(host.phone_reply(&source).as_ref(), Some(&reply));
            assert!(!reply.phone_authenticated() && !reply.ended());
            assert!(host.retire_phone(&source));

            let rf = Source::Rf(LOCAL.into());
            host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
            radio_keypad(&mut host, &mut now, "100#1234#1#");
            assert!(matches!(host.voice.sessions[&rf].stage, Stage::Folders));
            assert_eq!(host.voice.sessions[&rf].mailbox, Some(mailbox));

            // Hold the accepted folder read until the configured port has been removed.
            let (dispatch, queued) = mpsc::channel();
            let worker = host.voice.worker.replace(dispatch).unwrap();
            radio_keypad(&mut host, &mut now, "1#");
            host.voice.worker = Some(worker);
            let read = queued.try_recv().expect("submitted RF inbox read");
            host.fixture_reload(station::prepare(&[], &[]), now)
                .unwrap();
            assert!(host.runtime.node(LOCAL).is_none());
            let session = &host.voice.sessions[&rf];
            assert!(!session.exact.is_current());
            let Stage::Waiting(Permission::VoiceMessaging, result) = &session.stage else {
                panic!("expected the retired port's queued inbox read");
            };
            read();
            assert!(matches!(
                result.try_recv(),
                Ok(Err(voice_storage::Error::Unavailable))
            ));
            host.pump_voice(now);
            assert!(!host.voice.sessions.contains_key(&rf));
            assert!(store.list(mailbox, unix_ms()).unwrap().is_empty());
            assert!(host.fixture_stop(now.now_ms));
            return;
        }
        let authenticate = |host: &mut Host, source: &PhoneSource, reply: &PeerReply, now_ms| {
            let profiles = &host.runtime.modular_configuration().unwrap().scopes[&scope].mailboxes;
            let credentials = host.radio_preparation.credentials.as_ref().unwrap();
            assert_eq!(
                host.phone_calls
                    .authenticate_scoped(
                        source,
                        reply,
                        profiles,
                        |mailbox| credentials.get(mailbox.binding.id, CredentialSlot::Pin),
                        ("100", "1234"),
                        now_ms
                    )
                    .unwrap(),
                PhoneLogin::Authenticated
            );
        };
        authenticate(&mut host, &source, &reply, now.now_ms);
        let key = Source::Phone(source.clone());
        assert!(!host.voice_after_phone_login(LOCAL, &reply, now).unwrap());
        assert!(reply.phone_authenticated());
        assert!(!host.voice.sessions.contains_key(&key));

        if matches!(case, IvrCase::Publish) {
            // An install with no successful worker must not publish a dead queue.
            REFUSE_STORAGE_WORKERS.set(true);
            host.install_voice_services(Arc::clone(&store), Some(Arc::clone(&access)));
            assert!(host.voice.store.is_none());
            assert!(host.voice.access.is_none());
            assert!(host.voice.worker.is_none());
            assert!(!host.voice_after_phone_login(LOCAL, &reply, now).unwrap());
        }
        host.install_voice_services(Arc::clone(&store), Some(Arc::clone(&access)));
        assert!(host.voice_after_phone_login(LOCAL, &reply, now).unwrap());
        assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));
        if edit_existing {
            assert!(matches!(
                host.main_voice_prompt(&host.voice.sessions[&key]),
                Prompt::Menu {
                    voice: true,
                    announcement: false,
                    phone: true
                }
            ));
            keypad(&mut host, &source, &mut now, "4#");
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));
        }
        let (published, announcements) = mpsc::sync_channel(1);
        let refused = Arc::new(AtomicBool::new(false));
        let busy = Arc::clone(&refused);
        host.install_voice_announcement_publisher(Arc::new(
            move |owner, scope, member, minutes, audio| {
                published
                    .try_send((owner, scope, member, minutes, audio))
                    .map_err(|error| {
                        if matches!(error, mpsc::TrySendError::Full(_)) {
                            busy.store(true, Ordering::Release);
                        }
                        voice_storage::Error::Unavailable
                    })
            },
        ));
        host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
            .unwrap();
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

            // An overlong entry never executes, and its timeout permits a fresh command.
            keypad(&mut host, &source, &mut now, &"0".repeat(64));
            assert!(host.voice.sessions[&key].digits.symbols().is_empty());
            now.now_ms += timeout;
            host.pump_voice(now);
            let session = &host.voice.sessions[&key];
            assert!(matches!(session.stage, Stage::Menu));
            assert!(!session.digits.expired(now.now_ms));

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
            let media = &host.runtime.modular_configuration().unwrap().scopes[&scope].media;
            let first = media.members[&(ResourceKind::Announcement, "first".into())]
                .0
                .id;
            let second = media.members[&(ResourceKind::Announcement, "second".into())]
                .0
                .id;
            let tail = media.members[&(ResourceKind::Tail, "first".into())].0.id;
            assert_ne!(tail, first);
            let choices: Vec<_> = host.voice_announcements(port).collect();
            assert_eq!(choices, [(first, "First notice"), (second, "second")]);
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
            keypad(&mut host, &source, &mut now, "9#");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Announcement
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
            keypad(&mut host, &source, &mut now, "9#");
            assert!(ready(&host), "an unassigned entry leaves recording active");
            capture(&mut host, &mut now, 0.4, 1);
            keypad(&mut host, &source, &mut now, "9#");
            assert!(review(&host));
            assert!(matches!(
                announcements.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            keypad(&mut host, &source, &mut now, "3#");
            until(&mut host, &mut now, |host| {
                matches!(host.voice.sessions[&key].stage, Stage::Menu)
            });
            // Leave the accepted replacement outstanding while the caller records a new notice.
            keypad(&mut host, &source, &mut now, "4#0#19#");
            until(&mut host, &mut now, ready);
            capture(&mut host, &mut now, 0.25, 1);
            keypad(&mut host, &source, &mut now, "3#");
            until(&mut host, &mut now, |host| {
                matches!(host.voice.sessions[&key].stage, Stage::Menu)
                    && refused.load(Ordering::Acquire)
            });
            let unavailable = host.voice.sessions[&key].prompt.clone().unwrap();
            until(&mut host, &mut now, |_| unavailable.played());
            assert!(reply.phone_authenticated() && !reply.phone_media_allowed());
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

            // Over-level provider PCM must not become a stored announcement.
            keypad(&mut host, &source, &mut now, "0#16#");
            until(&mut host, &mut now, ready);
            capture(&mut host, &mut now, 1.25, 1);
            let Stage::Review(draft) = &host.voice.sessions[&key].stage else {
                panic!("expected the captured announcement");
            };
            assert!(
                draft
                    .audio
                    .samples()
                    .iter()
                    .any(|sample| sample.abs() > 1.0)
            );
            keypad(&mut host, &source, &mut now, "3#");
            until(&mut host, &mut now, |host| {
                host.voice.sessions[&key].followup.is_some()
                    && matches!(host.voice.sessions[&key].stage, Stage::Menu)
            });
            let unavailable = host.voice.sessions[&key].prompt.clone().unwrap();
            until(&mut host, &mut now, |_| unavailable.played());
            assert!(matches!(
                announcements.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            assert!(reply.phone_authenticated() && !reply.phone_media_allowed());
            keypad(&mut host, &source, &mut now, "4#");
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

        // Finished and interrupted login prompts both start the idle interval on this turn.
        if edit_existing {
            prompt.cancel();
        } else {
            prompt.complete();
        }
        host.pump_voice(now);
        assert_eq!(prompt.played(), !edit_existing);
        assert!(host.voice.sessions[&rf].prompt.is_none());
        now.now_ms += idle_ms - 1;
        host.pump_voice(now);
        assert!(host.voice.sessions.contains_key(&rf));
        now.now_ms += 1;
        host.pump_voice(now);
        assert!(!host.voice.sessions.contains_key(&rf));
        assert!(host.voice.sessions.contains_key(&key));

        if edit_existing {
            host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
            radio_keypad(&mut host, &mut now, &"0".repeat(33));
            assert_eq!(host.voice.sessions[&rf].digits.symbols().len(), 33);
            radio_keypad(&mut host, &mut now, "#");
            let session = &host.voice.sessions[&rf];
            assert!(matches!(session.stage, Stage::Login));
            assert_eq!(session.failures, 0);
            assert!(session.mailbox.is_none());
            assert!(session.digits.symbols().is_empty());
            host.voice_mode(LOCAL, None, true, now.now_ms).unwrap();
        }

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
        if !edit_existing {
            // A cancelled recording instruction must never arm RF capture.
            let before = store.list(mailbox, unix_ms()).unwrap();
            radio_keypad(&mut host, &mut now, "2#100#");
            let session = &host.voice.sessions[&rf];
            assert!(matches!(
                session.stage,
                Stage::Record { started: false, .. }
            ));
            let instruction = session.prompt.clone().unwrap();
            assert!(instruction.pending());
            instruction.cancel();
            host.pump_voice(now);
            assert!(!instruction.played());
            assert!(!host.voice.sessions.contains_key(&rf));
            assert!(host.voice.sessions.contains_key(&key));
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), before);
            host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
            radio_keypad(&mut host, &mut now, "100#1234#");
        }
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

        if !edit_existing {
            radio_keypad(&mut host, &mut now, "100#");
            until(&mut host, &mut now, recording);
            crate::fixture::REVIEW_CARRIER.store(true, Ordering::Release);
            until(&mut host, &mut now, captured);

            // Leave the control owner idle while the RF callbacks fill all 256 capture spans.
            let start = crate::fixture::REVIEW_CALLBACKS.load(Ordering::Acquire);
            let deadline = Instant::now() + Duration::from_secs(6);
            while crate::fixture::REVIEW_CALLBACKS.load(Ordering::Acquire) - start < 257 {
                assert!(Instant::now() < deadline, "fixture RF callbacks stalled");
                thread::sleep(Duration::from_millis(1));
            }
            host.pump_voice(now);
            crate::fixture::REVIEW_CARRIER.store(false, Ordering::Release);
            let session = &host.voice.sessions[&rf];
            assert!(matches!(session.stage, Stage::Menu));
            let unavailable = session.prompt.clone().unwrap();
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), before_back);
            until(&mut host, &mut now, |_| unavailable.played());
            radio_keypad(&mut host, &mut now, "2#");
        }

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
        let first = session.inbox[0].id;
        let second = session.inbox[1].id;
        let (removed, remaining) = if edit_existing {
            // Hold the synthetic egress callback before it can finish this short clip.
            let egress = state.lock().unwrap();
            keypad(&mut host, &source, &mut now, "1#");
            until(&mut host, &mut now, |host| {
                host.voice.sessions[&key].playing.is_some()
            });
            let (id, playback) = host.voice.sessions[&key].playing.as_ref().unwrap();
            assert_eq!(*id, first);
            assert!(playback.pending());
            playback.cancel();
            drop(egress);

            now.now_ms += 1;
            host.pump_voice(now);
            let session = &host.voice.sessions[&key];
            assert!(matches!(session.stage, Stage::Inbox));
            assert!(session.playing.is_none());
            assert_eq!(session.inactive_since, now.now_ms);
            assert_eq!(session.inbox[session.index].id, first);
            assert!(session.inbox[session.index].unread);
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), full);
            (first, second)
        } else {
            keypad(&mut host, &source, &mut now, "2#");
            let session = &host.voice.sessions[&key];
            assert_eq!(session.index, 1);
            assert_eq!(session.inbox[session.index].id, second);
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), full);
            (second, first)
        };
        assert_ne!(removed, remaining);
        keypad(&mut host, &source, &mut now, "4#");
        until(&mut host, &mut now, inbox);
        let retained: Vec<_> = full
            .into_iter()
            .filter(|entry| entry.id != removed)
            .collect();
        assert_eq!(store.list(mailbox, unix_ms()).unwrap(), retained);
        let session = &host.voice.sessions[&key];
        assert_eq!(session.inbox.len(), 1);
        assert_eq!(session.index, usize::from(!edit_existing));
        assert_eq!(session.inbox[0].id, remaining);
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
            // A storage worker can leave after accepting the folder read but before
            // returning its result. The caller can retry without losing this call.
            let (dispatch, queued) = mpsc::channel();
            let pool = host.voice.worker.replace(dispatch).unwrap();
            keypad(&mut host, &source, &mut now, "1#1#");
            let folder_read = queued.try_recv().expect("submitted folder read");
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Waiting(_, _)
            ));
            keypad(&mut host, &source, &mut now, "4#");
            assert!(matches!(queued.try_recv(), Err(mpsc::TryRecvError::Empty)));
            host.voice.worker = Some(pool);
            drop(folder_read);
            host.pump_voice(now);
            let session = &host.voice.sessions[&key];
            assert!(matches!(session.stage, Stage::Menu));
            assert!(session.playing.is_none() && session.followup.is_some());
            let unavailable = session.prompt.clone().unwrap();
            until(&mut host, &mut now, |host| {
                unavailable.played() && host.voice.sessions[&key].followup.is_none()
            });
            assert!(reply.phone_authenticated() && !reply.phone_media_allowed());
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);

            keypad(&mut host, &source, &mut now, "1#1#");
            until(&mut host, &mut now, inbox);
            let session = &host.voice.sessions[&key];
            assert_eq!(
                session
                    .inbox
                    .iter()
                    .map(|entry| entry.id)
                    .collect::<Vec<_>>(),
                final_inbox
                    .iter()
                    .filter(|entry| !entry.saved)
                    .map(|entry| entry.id)
                    .collect::<Vec<_>>()
            );
            let stale = session.inbox[session.index].id;
            keypad(&mut host, &source, &mut now, "9#");
            let session = &host.voice.sessions[&key];
            assert!(matches!(session.stage, Stage::Inbox));
            assert_eq!(session.inbox[session.index].id, stale);
            assert!(session.playing.is_none());

            // Schedule a real deletion, but hold its dispatch until the account change arrives.
            let (dispatch, queued) = mpsc::channel();
            let pool = host.voice.worker.replace(dispatch).unwrap();
            keypad(&mut host, &source, &mut now, "4#");
            host.voice.worker = Some(pool);
            let delete_message = queued.try_recv().unwrap();
            assert!(matches!(
                host.voice.sessions[&key].stage,
                Stage::Waiting(Permission::VoiceMessaging, _)
            ));
            access
                .fixture_policy_edit(json!([{"permission":"announcement_management"}]))
                .unwrap();
            delete_message();
            let waiter = &host.voice.sessions[&key];
            let Stage::Waiting(_, result) = &waiter.stage else {
                unreachable!()
            };
            assert!(matches!(
                result.try_recv(),
                Ok(Err(voice_storage::Error::Unavailable))
            ));
            host.pump_voice(now);
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(reply.phone_authenticated() && !reply.phone_media_allowed());
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);

            access
                .fixture_policy_edit(json!([
                    {"permission":"voice_messaging"},
                    {"permission":"announcement_management"}
                ]))
                .unwrap();
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();
            keypad(&mut host, &source, &mut now, "1#1#");
            until(&mut host, &mut now, inbox);
            let session = &host.voice.sessions[&key];
            assert_eq!(session.inbox[session.index].id, stale);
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
            assert!(session.playing.is_none());
            let recorded = store.audio(mailbox, next, unix_ms()).unwrap();

            // Revoking inbox access while an unread message is selected retires the IVR.
            access
                .fixture_policy_edit(json!([{"permission":"announcement_management"}]))
                .unwrap();
            host.pump_voice(now);
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(reply.phone_authenticated() && !reply.ended() && !reply.phone_media_allowed());
            host.voice_mode(LOCAL, Some(&reply), false, now.now_ms)
                .unwrap();
            keypad(&mut host, &source, &mut now, "1#");
            let denied = &host.voice.sessions[&key];
            assert!(matches!(denied.stage, Stage::Menu));
            assert!(denied.playing.is_none());
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);
            assert_eq!(store.audio(mailbox, next, unix_ms()).unwrap(), recorded);

            access
                .fixture_policy_edit(json!([
                    {"permission":"voice_messaging"},
                    {"permission":"announcement_management"}
                ]))
                .unwrap();
            host.pump_voice(now);
            keypad(&mut host, &source, &mut now, "1#1#");
            until(&mut host, &mut now, inbox);
            let restored = &host.voice.sessions[&key];
            assert_eq!(restored.inbox[restored.index].id, next);
            assert!(restored.inbox[restored.index].unread);
            keypad(&mut host, &source, &mut now, "*0#*0#");
            assert!(matches!(host.voice.sessions[&key].stage, Stage::Menu));
        }

        if edit_existing {
            // The final key can arrive after a role edit and before the next reconciliation turn.
            for (open, choice, retained) in [
                ("1#1#", "1#", "announcement_management"),
                ("2#", "100#", "announcement_management"),
                ("4#", "1#", "voice_messaging"),
                ("2#100#", "3#", "announcement_management"),
            ] {
                keypad(&mut host, &source, &mut now, open);
                if open == "1#1#" {
                    until(&mut host, &mut now, inbox);
                } else if open == "2#100#" {
                    until(&mut host, &mut now, ready);
                    // Removing announcement management leaves this voicemail recording active.
                    access
                        .fixture_policy_edit(json!([{"permission":"voice_messaging"}]))
                        .unwrap();
                    host.pump_voice(now);
                    assert!(ready(&host));
                    assert_eq!(
                        host.voice.sessions[&key].authority_revision,
                        access.authority_revision()
                    );
                    capture(&mut host, &mut now, 0.25, final_inbox.len());
                }
                assert!(matches!(
                    (open, &host.voice.sessions[&key].stage),
                    ("1#1#", Stage::Inbox)
                        | ("2#", Stage::Destination)
                        | ("4#", Stage::Announcement)
                        | ("2#100#", Stage::Review(_))
                ));
                access
                    .fixture_policy_edit(json!([{"permission":retained}]))
                    .unwrap();
                keypad(&mut host, &source, &mut now, choice);
                let session = &host.voice.sessions[&key];
                assert!(matches!(session.stage, Stage::Menu), "{open} {choice}");
                assert!(session.playing.is_none() && session.followup.is_some());
                assert!(reply.phone_authenticated() && !reply.phone_media_allowed());
                assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);
                assert!(matches!(
                    announcements.try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                ));
                access
                    .fixture_policy_edit(json!([
                        {"permission":"voice_messaging"},
                        {"permission":"announcement_management"}
                    ]))
                    .unwrap();
                host.pump_voice(now);
            }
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
            // Leave room for this submission so the mailbox limit cannot mask a late deposit.
            let removed = final_inbox.pop().unwrap();
            store.delete(mailbox, removed.id, unix_ms()).unwrap();
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);

            let (dispatch, queued) = mpsc::channel();
            let worker = host.voice.worker.replace(dispatch).unwrap();
            keypad(&mut host, &source, &mut now, "3#");
            host.voice.worker = Some(worker);
            let deposit = queued.try_recv().expect("submitted recording job");
            let session = &host.voice.sessions[&key];
            let Stage::Waiting(Permission::VoiceMessaging, result) = &session.stage else {
                panic!("expected a pending mailbox deposit");
            };

            state.lock().unwrap().source_closed = true;
            let deadline = Instant::now() + Duration::from_secs(2);
            while !reply.ended() {
                assert!(
                    Instant::now() < deadline,
                    "the provider did not close the call"
                );
                thread::sleep(Duration::from_millis(1));
            }
            assert!(session.exact.is_current());
            deposit();
            assert!(matches!(
                result.try_recv(),
                Ok(Err(voice_storage::Error::Unavailable))
            ));
            host.pump_voice(now);
            assert!(!host.voice.sessions.contains_key(&key));
            assert!(host.voice.sessions.contains_key(&rf));
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);
            assert!(host.retire_phone(&source));
        }
        assert!(!host.voice.sessions.contains_key(&key));
        assert!(!prompt.pending());
        assert_eq!(store.list(mailbox, unix_ms()).unwrap(), final_inbox);

        if edit_existing {
            let (peer, _state) = crate::link::session::tests::private_phone_peer_with_call(
                LOCAL,
                b"00000000000000000000000000000042",
                42,
            );
            let caller = host.phone_calls.admit(peer, now.now_ms).unwrap();
            let target = host.phone_reply(&caller).unwrap();
            let mut egress = host
                .phone_calls
                .fixture_reply_queue(&caller, &target)
                .unwrap();
            authenticate(&mut host, &caller, &target, now.now_ms);
            let session = Source::Phone(caller.clone());

            // Model a paused private egress consumer while a real mailbox operation finishes.
            // Listing changes nothing, a successful deletion stays committed, and a second
            // viewer can remove the clip before playback starts.
            for choice in [None, Some("4#"), Some("1#")] {
                host.voice_mode(LOCAL, Some(&target), false, now.now_ms)
                    .unwrap();
                let seeded = choice.map(|_| {
                    store
                        .deposit(mailbox, mailbox, 8_000, &[0.25; 800], unix_ms())
                        .unwrap()
                });
                let mut expected = store.list(mailbox, unix_ms()).unwrap();
                keypad(&mut host, &caller, &mut now, "1#1#");
                if let Some((digits, seeded)) = choice.zip(seeded) {
                    until(&mut host, &mut now, |h| {
                        matches!(h.voice.sessions[&session].stage, Stage::Inbox)
                    });
                    let index = host.voice.sessions[&session]
                        .inbox
                        .iter()
                        .position(|item| item.id == seeded.id)
                        .unwrap();
                    for _ in 0..index {
                        keypad(&mut host, &caller, &mut now, "2#");
                    }
                    let menu = &host.voice.sessions[&session];
                    let id = menu.inbox[menu.index].id;
                    assert_eq!(id, seeded.id);
                    if digits == "1#" {
                        store.delete(mailbox, id, unix_ms()).unwrap();
                    }
                    keypad(&mut host, &caller, &mut now, digits);
                    expected.retain(|item| item.id != id);
                }
                assert!(matches!(
                    host.voice.sessions[&session].stage,
                    Stage::Waiting(..)
                ));

                let notice = || Box::new(Clip(vec![0.25; 240].into_iter()));
                for _ in 0..16 {
                    if host
                        .phone_calls
                        .queue_reply(&caller, &target, notice())
                        .is_err()
                    {
                        break;
                    }
                }
                assert!(matches!(
                    host.phone_calls.queue_reply(&caller, &target, notice()),
                    Err(crate::Error::Allocation)
                ));
                until(&mut host, &mut now, |h| {
                    !h.voice.sessions.contains_key(&session)
                });
                assert!(target.phone_authenticated() && !target.ended());
                assert!(!target.phone_media_allowed());
                assert_eq!(store.list(mailbox, unix_ms()).unwrap(), expected);
                assert!(egress.pop().is_some());
                while egress.pop().is_some() {}
            }
            host.voice_mode(LOCAL, Some(&target), false, now.now_ms)
                .unwrap();
            assert!(matches!(host.voice.sessions[&session].stage, Stage::Menu));
            assert!(host.retire_phone(&caller));

            // The port can be removed while its RF operator is listening to mail.
            let seeded = store
                .deposit(mailbox, mailbox, 8_000, &[0.25; 960], unix_ms())
                .unwrap();
            let before = store.list(mailbox, unix_ms()).unwrap();
            host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
            radio_keypad(&mut host, &mut now, "100#1234#1#1#");
            until(&mut host, &mut now, |host| {
                matches!(host.voice.sessions[&rf].stage, Stage::Inbox)
            });
            let index = host.voice.sessions[&rf]
                .inbox
                .iter()
                .position(|item| item.id == seeded.id)
                .unwrap();
            for _ in 0..index {
                radio_keypad(&mut host, &mut now, "2#");
            }
            radio_keypad(&mut host, &mut now, "1#");
            until(&mut host, &mut now, |host| {
                host.voice.sessions[&rf]
                    .playing
                    .as_ref()
                    .is_some_and(|(id, _)| *id == seeded.id)
            });
            host.fixture_reload(station::prepare(&[], &[]), now)
                .unwrap();
            assert!(host.runtime.node(LOCAL).is_none());
            let late_digit = DigitEvent::Digit {
                digit: '2',
                now_ms: now.now_ms,
            };
            assert!(host.private_voice_rf_digit(LOCAL, late_digit, now));
            assert!(!host.voice.sessions.contains_key(&rf));
            assert!(!host.private_voice_rf_digit(
                LOCAL,
                DigitEvent::Unkey { now_ms: now.now_ms },
                now
            ));
            assert_eq!(store.list(mailbox, unix_ms()).unwrap(), before);
        }
        assert!(host.fixture_stop(now.now_ms));
    });
    drop(store);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn rf_mailbox_login_refused_by_full_telemetry_leaves_keypad_free_for_retry() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let directory = std::env::temp_dir().join(format!(
        "rpt-rf-voice-busy-{}",
        rptadv_peer_support::working_files::transaction::new_identity().unwrap()
    ));
    let store = VoiceStore::open(directory.clone(), voice_storage::Limits::default()).unwrap();
    let config = station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (
                LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                LOCAL,
                ResourceKind::Command,
                "",
                json!({"mappings":{"exit_voice_menu":{"command":"B"}}}),
            ),
            (
                LOCAL,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            ),
        ],
    );
    let mut now = clock();
    let mut host = Host::fixture_start(
        config,
        preparer(Arc::<SpeechFixture>::default()),
        services(),
        Instant::now(),
        now,
    )
    .unwrap();
    host.install_voice_services(Arc::new(store), None);
    let lease = Arc::clone(&host.leases[0].1);
    until(&mut host, &mut now, |_| lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();

    for _ in 0..4 {
        host.runtime
            .queue_rf_voice(
                LOCAL,
                Box::new(Clip(vec![0.25; 240].into_iter())),
                Some("Earlier notice"),
            )
            .unwrap();
    }
    let rf = Source::Rf(LOCAL.into());
    assert_eq!(
        host.voice_mode(LOCAL, None, false, now.now_ms),
        Err(RuntimeError::Busy)
    );
    assert!(!host.voice.sessions.contains_key(&rf));
    assert!(!host.private_voice_rf_digit(
        LOCAL,
        DigitEvent::Digit {
            digit: '1',
            now_ms: now.now_ms
        },
        now
    ));

    for _ in 0..4 {
        owners
            .1
            .acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut [0.0; 12_480]);
    }
    let (events, lost, _) = host
        .runtime
        .node(LOCAL)
        .unwrap()
        .drain_telemetry_observations();
    assert!(!lost);
    assert_eq!(
        events
            .iter()
            .filter(
                |event| event.phase == rpt_advanced_core::controller::TelemetryPhase::Started
                    && event.display_text() == Some("Earlier notice")
            )
            .count(),
        4
    );
    host.voice_mode(LOCAL, None, false, now.now_ms).unwrap();
    let login = &host.voice.sessions[&rf];
    assert!(matches!(login.stage, Stage::Login));
    assert!(login.mailbox.is_none());
    assert!(login.prompt.as_ref().unwrap().pending());
    let pending_prompt = login.prompt.as_ref().unwrap().clone();
    let scope = ResourceScope::Port(login.port);
    let digit_timeout = host.runtime.modular_configuration().unwrap().scopes[&scope]
        .commands
        .language
        .inactivity_timeout_ms;

    // Keep the receiver keyed. Its decoded exit command completes at the digit deadline.
    crate::host::tests::receive_rf_digits(&mut owners, "B", now.now_ms);
    host.pump(now).unwrap();
    assert_eq!(host.voice.sessions[&rf].digits.symbols(), "B");
    now.now_ms += digit_timeout - 1;
    host.pump(now).unwrap();
    assert!(host.voice.sessions.contains_key(&rf));
    now.now_ms += 1;
    host.pump(now).unwrap();
    assert!(!host.voice.sessions.contains_key(&rf));
    assert!(!pending_prompt.pending());
    assert!(!pending_prompt.played());
    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(now.now_ms));
    drop(host);
    std::fs::remove_dir_all(directory).unwrap();
}
