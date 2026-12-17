//! Product and native SIP interop with only the physical RF edge under fixture control.
use super::*;
use super::{
    phone_caller::Caller,
    phone_owner::Owners,
    private_phone::{register, registrar},
};
use rpt_advanced_core::link::PhoneCallId;
use std::net::{SocketAddr, UdpSocket};

const ACCOUNT_SOCKET: &str = "acct.sock";

fn check_phone_account_rollback(
    owners: &Owners,
    table: &crate::abi::rptadv_host_services_v11,
    publish_first: bool,
) {
    use crate::fixture::station;
    use crate::phone::accounts::{MailboxChanges, Participant};
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use std::num::NonZeroU64;

    let registrar = UdpSocket::bind("127.0.0.1:0").unwrap();
    registrar.set_nonblocking(true).unwrap();
    let candidate = station::prepare(
        &[(station::LOCAL, "1000", json!({}))],
        &[
            (
                station::LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                station::LOCAL,
                ResourceKind::PhonePatch,
                "",
                json!({"provider":{
                    "protocol":"sip", "server":"127.0.0.1", "port":registrar.local_addr().unwrap().port(),
                    "username":"desk"
                }}),
            ),
        ],
    );
    // SAFETY: Running retains the complete provider table and owner throughout this transaction.
    let services = unsafe { crate::services::HostServices::open(table) }.unwrap();
    let mut accounts = Participant::default();
    let attempt = NonZeroU64::MIN;
    accounts
        .stage(
            attempt,
            services,
            &candidate.runtime().protocols,
            |_| Some(b"fixture"),
            |_| false,
            MailboxChanges::default(),
        )
        .unwrap();
    // An outstanding native reservation prevents shutdown until finish releases it.
    assert!(!owners.joined());
    assert_eq!(accounts.restore(attempt), Ok(true));
    assert_eq!(accounts.restore(attempt), Ok(true));
    assert_eq!(accounts.apply(attempt), Err(crate::Error::Admission));
    assert!(!owners.joined());
    accounts.finish(attempt).unwrap();
    assert_eq!(accounts.observations().count(), 0);
    assert!(accounts.dial_selection(services, station::LOCAL).is_none());
    let mut packet = [0; 1];
    assert_eq!(
        registrar.recv_from(&mut packet).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // Keep the actual registration response under fixture control.
    registrar.set_nonblocking(false).unwrap();
    registrar
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    let applying = NonZeroU64::new(2).unwrap();
    accounts
        .stage(
            applying,
            services,
            &candidate.runtime().protocols,
            |_| Some(b"fixture-only"),
            |_| false,
            MailboxChanges::default(),
        )
        .unwrap();
    assert_eq!(accounts.apply(applying), Ok(false));
    let (registration, remote) = register(&registrar);
    if !publish_first {
        // The registrar still owns the final response. Reversal must wait for the forward operation.
        assert_eq!(accounts.abandon(applying), Ok(false));
        assert_eq!(accounts.stop(services), Ok(false));
        assert_eq!(
            accounts.ready_to_finish(applying),
            Err(crate::Error::Reservation)
        );
        assert!(!owners.joined());
        assert_eq!(accounts.observations().count(), 0);
    }
    registrar
        .send_to(
            registrar::response(&registration, 200, false).as_bytes(),
            remote,
        )
        .unwrap();
    if publish_first {
        wait_until(|| accounts.apply(applying).unwrap());
        accounts.finish(applying).unwrap();
        let active = accounts.dial_selection(services, station::LOCAL).unwrap();
        let expected = (active.port, active.binding, active.generation);
        assert_eq!(accounts.observations().collect::<Vec<_>>(), [expected]);
        assert!(
            accounts
                .dial_selection(services, station::SECOND_LOCAL)
                .is_none()
        );

        // A different participant may abandon the aggregate after this unchanged
        // registration has applied. Its published owner must survive reversal.
        let retained = NonZeroU64::new(3).unwrap();
        accounts
            .stage(
                retained,
                services,
                &candidate.runtime().protocols,
                |_| Some(b"fixture-only"),
                |_| true,
                MailboxChanges::default(),
            )
            .unwrap();
        wait_until(|| accounts.apply(retained).unwrap());
        assert_eq!(accounts.observations().count(), 0);
        wait_until(|| accounts.abandon(retained).unwrap());
        let restored = accounts.dial_selection(services, station::LOCAL).unwrap();
        assert_eq!(restored.identity, active.identity);
        assert_eq!(
            (restored.port, restored.binding, restored.generation),
            expected
        );
        assert_eq!(accounts.observations().collect::<Vec<_>>(), [expected]);
    }
    thread::scope(|scope| {
        let withdrawal = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(12);
            loop {
                registrar
                    .set_read_timeout(Some(
                        deadline
                            .checked_duration_since(Instant::now())
                            .expect("account withdrawal deadline"),
                    ))
                    .unwrap();
                let (request, source) =
                    registrar::receive_register(&registrar, &mut [0; 8192]).unwrap();
                assert_eq!(source, remote);
                assert!(request.starts_with("REGISTER "));
                let withdrawing = registrar::header(&request, "Expires") == "0";
                if !withdrawing {
                    assert_eq!(
                        registrar::header(&request, "CSeq"),
                        registrar::header(&registration, "CSeq")
                    );
                    assert_eq!(
                        registrar::header(&request, "Call-ID"),
                        registrar::header(&registration, "Call-ID")
                    );
                }
                registrar
                    .send_to(registrar::response(&request, 200, false).as_bytes(), source)
                    .unwrap();
                if withdrawing {
                    break;
                }
            }
        });
        wait_until(|| accounts.stop(services).unwrap());
        withdrawal.join().unwrap();
    });
    assert_eq!(accounts.stop(services), Ok(true));
    assert_eq!(accounts.finish(applying), Err(crate::Error::Admission));
    assert_eq!(accounts.observations().count(), 0);
    assert!(accounts.dial_selection(services, station::LOCAL).is_none());
}

struct Running {
    owners: Option<Box<Owners>>,
    table: Option<Box<crate::abi::rptadv_host_services_v11>>,
    binding: Option<Box<crate::abi::rptadv_station_binding_v1>>,
    active: bool,
}
impl Running {
    fn start(document: &[u8]) -> Self {
        let mut owners = Owners::new();
        let binding = Box::new(ops());
        let table = Box::new(owners.table(&binding));
        if std::env::var(CASE).as_deref() == Ok("native-private-authorized") {
            for publish_first in [false, true] {
                check_phone_account_rollback(&owners, &table, publish_first);
            }
        }
        let manage =
            unsafe { &*crate::lifecycle::bootstrap::rptadv_product_management_descriptor_v1() };
        let mut running = Self {
            owners: Some(owners),
            binding: Some(binding),
            table: Some(table),
            active: false,
        };
        let status = unsafe {
            (manage.start.unwrap())(
                running.table.as_deref().unwrap(),
                fixture::control_descriptor().cast(),
                rptadv_file_adapter::rptadv_file_adapter_descriptor().cast(),
                rptadv_speech_adapter::rptadv_speech_adapter_descriptor().cast(),
                document.as_ptr().cast(),
                document.len(),
            )
        };
        running.active = matches!(status, 0 | -2);
        assert_eq!(status, 0);
        running
    }
    fn stop(&mut self) -> bool {
        let product = unsafe { &*crate::lifecycle::rptadv_product_descriptor_v1() };
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            if self.active {
                self.active = unsafe { product.stop.unwrap()() } != 0;
            }
            if !self.active && self.owners.as_ref().unwrap().joined() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        if !self.stop() {
            // This opt-in fixture runs in its own child. An uncertain native owner
            // retains the borrowed descriptors even during assertion unwinding.
            let _ = self.owners.take().map(Box::leak);
            let _ = self.table.take().map(Box::leak);
            let _ = self.binding.take().map(Box::leak);
        }
    }
}

/// The next received digit expires an unfinished login before a later attempt can complete it.
fn expired_mailbox_and_buffered_retries(socket: &UdpSocket, contact: SocketAddr) {
    use std::sync::mpsc;

    let mut caller = Caller::connect(socket, contact, 4, true);
    assert!(caller.receive_private_audio() > 0);
    let (engine, _call) = crate::lifecycle::selected().unwrap();
    let (held, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let received = || fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire);
    let before = received();
    let rejected = fixture::PHONE_MAILBOX_REJECTED.load(Ordering::Acquire);
    thread::scope(|scope| {
        let turn = scope.spawn(move || {
            engine.run(move |_| {
                held.send(())
                    .map_err(|_| rpt_advanced_core::runtime::RuntimeError::Unavailable)?;
                resume
                    .recv_timeout(Duration::from_secs(12))
                    .map_err(|_| rpt_advanced_core::runtime::RuntimeError::Unavailable)?;
                Ok(())
            })
        });
        ready.recv_timeout(Duration::from_secs(4)).unwrap();
        let mailbox = "0741";
        caller.digits(mailbox);
        caller.during(true, || wait_until(|| received() == before + mailbox.len()));
        // This port uses the standard 3000 ms field timeout. Continue sending PCMU.
        caller.audio(160, true);
        let suffix = "#1234#*#*#*#7";
        caller.digits(suffix);
        caller.during(true, || {
            wait_until(|| received() == before + mailbox.len() + suffix.len())
        });
        release.send(()).unwrap();
        turn.join().unwrap().unwrap();
    });
    caller.expect_revocation();
    assert_eq!(
        fixture::PHONE_MAILBOX_REJECTED.load(Ordering::Acquire),
        rejected + 3
    );
}

enum BlockedPrompt {
    FieldRetry,
    SubmittedRetry,
    VerifiedMenu,
}

/// Keep one real PCM producer pending while the same private transport fills its reply slots.
fn blocked_private_prompt(
    client: &Client<'_>,
    port: &str,
    socket: &UdpSocket,
    contact: SocketAddr,
    prompt: BlockedPrompt,
) {
    use rpt_advanced_core::{
        audio::{PcmRead, PcmStreamReader},
        runtime::RuntimeError,
    };
    use std::sync::mpsc;

    struct Pending(Option<mpsc::SyncSender<()>>);
    impl PcmStreamReader for Pending {
        fn render(&mut self, _: &mut [f32]) -> PcmRead {
            if let Some(started) = self.0.take() {
                let _ = started.try_send(());
            }
            PcmRead::Pending
        }
    }

    let verified = fixture::PHONE_MAILBOX_VERIFIED.load(Ordering::Acquire);
    let rejected = fixture::PHONE_MAILBOX_REJECTED.load(Ordering::Acquire);
    let routes = fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire);
    let (dialog, prefix) = match prompt {
        BlockedPrompt::FieldRetry => (5, "7"),
        BlockedPrompt::SubmittedRetry => (7, "7"),
        // Begin PIN entry so the password prompt is interrupted before the queue is filled.
        BlockedPrompt::VerifiedMenu => (6, "741#1"),
    };
    let mut caller = Caller::connect(socket, contact, dialog, true);
    assert!(caller.receive_private_audio() > 0);
    let calls = status_calls(port);
    assert!(live_status::wait_for(client, &calls, |doc| {
        call(doc)["phase"] == "private"
    }));
    let identity = call(&client.get(&calls).body)["call_id"].clone();
    let call_id = identity.as_str().unwrap().parse().unwrap();
    let (engine, _call) = crate::lifecycle::selected().unwrap();
    let owner = Arc::clone(&engine);
    let received = fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire);
    caller.digits(prefix);
    let reply = caller.during(true, || {
        wait_until(|| {
            fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire) == received + prefix.len()
        });
        let (reply, full_and_live) = engine
            .run(move |host| {
                host.pump(owner.clock())?;
                let source = host
                    .phone_source(call_id)
                    .ok_or(RuntimeError::Rejected)?
                    .clone();
                let reply = host.phone_reply(&source).ok_or(RuntimeError::Rejected)?;
                let (started, playing) = mpsc::sync_channel(1);
                host.queue_phone_reply(&source, &reply, Box::new(Pending(Some(started))))?;
                playing
                    .recv_timeout(Duration::from_secs(4))
                    .map_err(|_| RuntimeError::Unavailable)?;
                for _ in 0..16 {
                    host.queue_phone_reply(&source, &reply, Box::new(Pending(None)))?;
                }
                let full = host
                    .queue_phone_reply(&source, &reply, Box::new(Pending(None)))
                    .is_err();
                let private_and_live = !reply.ended() && !reply.phone_authenticated();
                Ok((reply, full && private_and_live))
            })
            .unwrap();
        assert!(
            full_and_live,
            "backpressure alone must keep the private call alive"
        );
        reply
    });
    match prompt {
        BlockedPrompt::FieldRetry => {}
        // Finish a mistaken mailbox entry. The caller needs a retry prompt immediately.
        BlockedPrompt::SubmittedRetry => caller.digits("*#"),
        // The normal fixture login's welcome menu and fallback prompt share this call's full queue.
        BlockedPrompt::VerifiedMenu => caller.digits("234#"),
    }
    caller.during(true, || wait_until(|| reply.ended()));
    caller.expect_revocation();
    assert_eq!(
        fixture::PHONE_MAILBOX_VERIFIED.load(Ordering::Acquire),
        verified + usize::from(matches!(prompt, BlockedPrompt::VerifiedMenu))
    );
    if matches!(prompt, BlockedPrompt::SubmittedRetry) {
        assert_eq!(
            fixture::PHONE_MAILBOX_REJECTED.load(Ordering::Acquire),
            rejected + 1
        );
    }
    assert_eq!(
        fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire),
        routes
    );
    assert!(live_status::wait_for(client, &calls, |doc| {
        doc["_embedded"]["item"]
            .as_array()
            .is_some_and(Vec::is_empty)
    }));
}

fn mailbox_access(
    client: &Client<'_>,
    port: &str,
    account: &str,
    socket: &UdpSocket,
    contact: SocketAddr,
    output: &fixture::ReviewOutput,
    owners: &Owners,
) -> (bool, bool, bool, bool) {
    let count = |value: &std::sync::atomic::AtomicUsize| value.load(Ordering::Acquire);
    let station = || {
        [
            count(&fixture::PHONE_ROUTE_INSTALLS),
            count(&output.keyed),
            count(&output.audible),
        ]
    };
    let quiet = station();
    let verified = count(&fixture::PHONE_MAILBOX_VERIFIED);
    expired_mailbox_and_buffered_retries(socket, contact);
    assert_eq!(count(&fixture::PHONE_MAILBOX_VERIFIED), verified);
    assert_eq!(
        station(),
        quiet,
        "the expired private login must leave RF silent"
    );

    let mut blocked = [false; 2];
    for (index, number) in ["741", "7410"].into_iter().enumerate() {
        let snapshot = station();
        let verified = count(&fixture::PHONE_MAILBOX_VERIFIED);
        let rejected = count(&fixture::PHONE_MAILBOX_REJECTED);
        let mut caller = Caller::connect(socket, contact, index as u32 + 1, true);
        caller.audible_greeting();
        caller.digits(&format!("{number}#1234#"));
        caller.digits("*3#");
        caller.audio(25, false);
        blocked[index] = count(&fixture::PHONE_MAILBOX_VERIFIED) == verified
            && count(&fixture::PHONE_MAILBOX_REJECTED) > rejected
            && station() == snapshot;
        caller.hangup();
        wait_until(|| count(&output.value) == 0);
    }

    let before = station();
    let verified = count(&fixture::PHONE_MAILBOX_VERIFIED);
    let mut permitted = Caller::connect(socket, contact, 3, true);
    permitted.audible_greeting();
    permitted.digits("0741#1234#");
    permitted.digits("*3#");
    permitted.digits("*99#");
    permitted.audio(25, false);
    let admitted = count(&fixture::PHONE_MAILBOX_VERIFIED) == verified + 1
        && station()
            .iter()
            .zip(before)
            .all(|(&after, old)| after > old);
    let calls = format!(
        "{}calls/?limit=10",
        port.replacen("/configuration/", "/status/", 1)
    );
    let mut waiting = Caller::connect(socket, contact, 8, true);
    waiting.finish_private_prompt();
    let rows = client.get(&calls).body;
    let waiting_call = rows["_embedded"]["item"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["phase"] == "private")
        .expect("the second caller is still unauthenticated")
        .clone();
    let health = "/api/v1/health/";
    let active = client.get(health).body["status"]["active_revision"].clone();
    let registration = account.replacen("/configuration/", "/status/", 1);
    let observed = client.get(&registration).body["status"]["registration"].clone();
    assert_eq!(observed["state"], "registered");
    assert!(!observed["generation"].is_null());
    let verified = count(&fixture::PHONE_MAILBOX_VERIFIED);
    let rejected = count(&fixture::PHONE_MAILBOX_REJECTED);
    let timeout = socket.read_timeout().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    let revoked = thread::scope(|scope| {
        let receive = scope.spawn(|| permitted.read_revocation());
        // No mailbox, credential or provider binding changes in this edit.
        owners.with_phone_apply_paused(|pending| {
            let change = client.edit(
                "PATCH",
                account,
                Some(&json!([
                    {"op":"add","path":"/configuration/deny_mailboxes","value":["741","0741"]}
                ])),
            );
            assert_eq!(change.code, 202, "{}", change.body);
            assert_ne!(change.body["desired_revision"], active);
            wait_until(|| pending.load(Ordering::Acquire));
            assert_eq!(client.get(health).body["status"]["active_revision"], active);

            waiting.digits("0741#");
            waiting.finish_private_prompt();
            waiting.digits("1234#");
            assert!(waiting.during(true, || {
                live_status::wait_for(client, &calls, |doc| {
                    doc["_embedded"]["item"].as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["call_id"] == waiting_call["call_id"]
                                && row["account"] == waiting_call["account"]
                                && row["generation"] == waiting_call["generation"]
                                && row["phase"] == "private"
                        })
                    }) && count(&fixture::PHONE_MAILBOX_REJECTED) == rejected + 1
                })
            }));
            assert_eq!(count(&fixture::PHONE_MAILBOX_VERIFIED), verified);
            waiting.audible_greeting();
            assert_eq!(client.get(health).body["status"]["active_revision"], active);
        });
        client.ready();
        receive.join().unwrap()
    });
    socket.set_read_timeout(timeout).unwrap();
    let revoked = match revoked {
        Ok(()) => true,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            // The baseline keeps the call alive. Close it normally before reporting the verdict.
            permitted.hangup();
            false
        }
        Err(error) => panic!("reading the exact phone revocation: {error}"),
    };
    waiting.hangup();
    wait_until(|| count(&output.value) == 0);
    (blocked[0], blocked[1], admitted, revoked)
}

struct ExplicitAttachment {
    private: bool,
    authenticated: bool,
    attached: bool,
    starts_muted: bool,
    muted_quiet: bool,
    caller_unmuted: bool,
    fresh_pcm_and_keying: bool,
    caller_remuted: bool,
}

fn call(document: &serde_json::Value) -> &serde_json::Value {
    &document["_embedded"]["item"][0]
}

fn status_calls(port: &str) -> String {
    format!(
        "{}calls/?limit=1",
        port.replacen("/configuration/", "/status/", 1)
    )
}

/// Buffer real transport digits across one delayed control turn on an already authorized call.
fn buffered_phone_command(
    caller: &mut Caller<'_>,
    port: &str,
    identity: &Value,
    command: &str,
    following: &str,
) -> rpt_advanced_core::link::PeerReply {
    use rpt_advanced_core::config::resources::candidate::ResourceScope;
    use std::sync::mpsc;

    let port_id = port
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let call_id = identity.as_str().unwrap().parse().unwrap();
    let (engine, _call) = crate::lifecycle::selected().unwrap();
    let owner = Arc::clone(&engine);
    let (held, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let received = || fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire);
    let initial = received();
    thread::scope(|scope| {
        let turn = scope.spawn(move || {
            engine.run(move |host| {
                let settings = host.runtime.modular_configuration().unwrap();
                let timeout = settings.scopes[&ResourceScope::Port(port_id)]
                    .commands
                    .language
                    .inactivity_timeout_ms;
                if held.send(timeout).is_err()
                    || resume.recv_timeout(Duration::from_secs(10)).is_err()
                {
                    return Ok(None);
                }
                host.pump(owner.clock())?;
                Ok(host
                    .phone_source(call_id)
                    .and_then(|source| host.phone_reply(source)))
            })
        });
        let timeout = ready.recv_timeout(Duration::from_secs(4)).unwrap();
        assert_eq!(timeout, 3000, "fixture uses the standard command timeout");
        caller.digits(command);
        caller.during(true, || {
            wait_until(|| received() == initial + command.len())
        });
        // Continue the caller's RTP clock past the last digit's observed receipt.
        caller.audio(usize::try_from(timeout.div_ceil(20)).unwrap() + 2, true);
        caller.digits(following);
        caller.during(true, || {
            wait_until(|| received() == initial + command.len() + following.len())
        });
        release.send(()).unwrap();
        caller.during(true, || turn.join().unwrap().unwrap().unwrap())
    })
}

fn buffered_reverse_patch_menu_choice(caller: &mut Caller<'_>, port: &str, identity: &Value) {
    let reply = buffered_phone_command(caller, port, identity, "*0", "3");
    assert!(
        reply.phone_authenticated() && !reply.ended() && !reply.phone_media_allowed(),
        "the expired exit must return the same authenticated caller to its private menu"
    );
    // Finish the menu choice without re-sending 3. Losing that digit leaves the caller private.
    caller.digits("#");
    caller.during(true, || wait_until(|| reply.phone_media_allowed()));
}

/// Drive an ordinary keypad digit while the registered generation retries.
fn private_command_during_registration_retry(
    caller: &mut Caller<'_>,
    call_id: PhoneCallId,
    retire_on_retry: bool,
) {
    use rpt_advanced_core::runtime::RuntimeError;
    use std::sync::mpsc;

    let (engine, _call) = crate::lifecycle::selected().unwrap();
    let owner = Arc::clone(&engine);
    let (held, ready) = mpsc::channel();
    let (release, received) = mpsc::channel();
    let digits = || fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire);
    let before = digits();
    thread::scope(|scope| {
        let turn = scope.spawn(move || {
            engine.run(move |host| {
                let source = host.phone_source(call_id).unwrap().clone();
                let reply = host.phone_reply(&source).unwrap();
                assert!(reply.phone_authenticated());
                assert_eq!(reply.phone_media_allowed(), retire_on_retry);
                held.send(()).map_err(|_| RuntimeError::Unavailable)?;
                received
                    .recv_timeout(Duration::from_secs(4))
                    .map_err(|_| RuntimeError::Unavailable)?;

                let retry_reads = if retire_on_retry { 2 } else { 1 };
                Owners::during_registration_retry(retry_reads, || host.pump(owner.clock()))?;
                if retire_on_retry {
                    assert!(host.phone_source(call_id).is_none());
                    assert!(reply.ended() && !reply.phone_media_allowed());
                } else {
                    assert_eq!(host.phone_source(call_id), Some(&source));
                    assert!(reply.phone_authenticated() && !reply.phone_media_allowed());
                }
                Ok(())
            })
        });
        ready.recv_timeout(Duration::from_secs(4)).unwrap();
        caller.digits("7");
        caller.during(true, || wait_until(|| digits() == before + 1));
        release.send(()).unwrap();
        turn.join().unwrap().unwrap();
    });
}

/// Prove login, attachment and mute with real caller digits and the station's
/// carrier held false. Keep the missing-attachment baseline able to close.
fn explicit_attachment(
    client: &Client<'_>,
    port: &str,
    socket: &UdpSocket,
    contact: SocketAddr,
    output: &fixture::ReviewOutput,
) -> ExplicitAttachment {
    let calls = status_calls(port);
    let count = |counter: &std::sync::atomic::AtomicUsize| counter.load(Ordering::Acquire);
    let station = || (count(&output.keyed), count(&output.audible));
    let quiet = station();
    let installs = count(&fixture::PHONE_ROUTE_INSTALLS);
    let verified = count(&fixture::PHONE_MAILBOX_VERIFIED);
    let rejected = count(&fixture::PHONE_MAILBOX_REJECTED);

    let mut caller = Caller::connect(socket, contact, 1, true);
    let greeting = caller.receive_private_audio() > 0;
    let private_phase = live_status::wait_for(client, &calls, |document| {
        let call = call(document);
        call["direction"] == "incoming" && call["phase"] == "private" && call["attached"] == false
    });
    let identity = call(&client.get(&calls).body)["call_id"].clone();
    let current = |document: &serde_json::Value| {
        identity.is_string() && call(document)["call_id"] == identity
    };
    caller.digits("741#0000#");
    caller.audio(8, false);
    // Give the native digit and jitter owners time to report the exact attempt,
    // while the caller keeps its regular media clock and remains private.
    let rejection_observed = caller.during(true, || {
        live_status::wait_for(client, &calls, |document| {
            current(document)
                && call(document)["phase"] == "private"
                && call(document)["attached"] == false
                && count(&fixture::PHONE_MAILBOX_REJECTED) > rejected
        })
    });
    let quiet_output = station() == quiet;
    let no_route = count(&fixture::PHONE_ROUTE_INSTALLS) == installs;
    let no_grant = count(&fixture::PHONE_MAILBOX_VERIFIED) == verified;
    eprintln!(
        "PHONE_AUTO_ATTACH_PRIVACY greeting={greeting} private_phase={private_phase} rejection_observed={rejection_observed} quiet_output={quiet_output} no_route={no_route} no_grant={no_grant}"
    );
    let private =
        greeting && private_phase && rejection_observed && quiet_output && no_route && no_grant;

    caller.digits("741#1234#");
    let authenticated = caller.during(true, || {
        live_status::wait_for(client, &calls, |document| {
            current(document)
                && matches!(
                    call(document)["phase"].as_str(),
                    Some("authenticated" | "attached")
                )
                && count(&fixture::PHONE_MAILBOX_VERIFIED) == verified + 1
        })
    });
    // Give a mistaken automatic publication enough time to install its route.
    caller.audio(18, false);
    let document = client.get(&calls).body;
    assert!(
        authenticated
            && current(&document)
            && call(&document)["attached"] == false
            && count(&fixture::PHONE_ROUTE_INSTALLS) == installs
            && station() == quiet,
        "successful login must leave the caller private until reverse patch is selected"
    );
    let local = port
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    let call_id = identity.as_str().unwrap().parse().unwrap();
    let (engine, _call) = crate::lifecycle::selected().unwrap();
    caller.during(true, || {
        engine
            .run(move |host| {
                host.fixture_check_legacy_phone_controls(&local, call_id);
                Ok(())
            })
            .unwrap();
    });
    private_command_during_registration_retry(&mut caller, call_id, false);
    assert_eq!(count(&fixture::PHONE_ROUTE_INSTALLS), installs);
    caller.digits("*3#");
    let attached = caller.during(true, || {
        live_status::wait_for(client, &calls, |document| {
            current(document)
                && call(document)["phase"] == "attached"
                && call(document)["attached"] == true
                && count(&fixture::PHONE_ROUTE_INSTALLS) > installs
        })
    });
    let muted = |expected: bool| {
        live_status::wait_for(client, &calls, |document| {
            current(document)
                && call(document)["attached"] == true
                && call(document)["muted"] == expected
                && (!expected || call(document)["active"] == false)
        })
    };
    let mut result = ExplicitAttachment {
        private,
        authenticated,
        attached,
        starts_muted: false,
        muted_quiet: false,
        caller_unmuted: false,
        fresh_pcm_and_keying: false,
        caller_remuted: false,
    };
    if attached {
        // A status poll does not stop an active SIP sender's RTP clock.
        result.starts_muted = caller.during(true, || muted(true));
        buffered_reverse_patch_menu_choice(&mut caller, port, &identity);
        assert!(
            caller.during(true, || live_status::wait_for(client, &calls, |document| {
                current(document)
                    && call(document)["attached"] == true
                    && call(document)["muted"] == true
            })),
            "the buffered menu choice must reattach the same call muted"
        );
        assert_eq!(
            station(),
            quiet,
            "private menu navigation keyed the fixture station"
        );
        caller.audio(18, false);
        result.muted_quiet = station() == quiet;
        let media = || {
            [
                &fixture::PHONE_EVENT_DIGITS,
                &fixture::PHONE_COMMAND_DIGITS,
                &fixture::PHONE_ORIGINAL,
                &fixture::PHONE_FRESH,
                &fixture::PHONE_PERMITTED,
                &fixture::PHONE_ACCEPTED,
                &output.keyed,
                &output.audible,
            ]
            .map(count)
        };
        let before = media();
        caller.digits("*99#");
        result.caller_unmuted = caller.during(true, || muted(false));
        let unmuted = media();
        caller.audio(18, false);
        let programme = media();
        result.fresh_pcm_and_keying =
            programme[5] > before[5] && programme[6] > before[6] && programme[7] > before[7];
        caller.digits("*99#");
        result.caller_remuted = caller.during(true, || muted(true));
        let remuted = media();

        // Expiring a mute command leaves the caller attached. The next '*' starts a fresh command.
        let reply = buffered_phone_command(&mut caller, port, &identity, "*99", "*");
        assert!(reply.phone_media_allowed() && !reply.rx_muted());
        caller.digits("99#");
        caller.during(true, || wait_until(|| reply.rx_muted()));
        assert!(reply.phone_authenticated() && reply.phone_media_allowed());

        let station_before_dial = station();
        let local = port
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap()
            .to_owned();
        let (engine, _call) = crate::lifecycle::selected().unwrap();
        caller.during(true, || {
            crate::lifecycle::tests::check_private_node_dial(&engine, local, &reply)
        });
        assert!(reply.phone_authenticated() && reply.phone_media_allowed() && reply.rx_muted());
        assert_eq!(
            station(),
            station_before_dial,
            "private dial failure reached RF"
        );

        eprintln!(
            "PHONE_AUTO_ATTACH_MEDIA event/command/original/fresh/permitted/accepted/keyed/audible {before:?} -> {unmuted:?} -> {programme:?} -> {remuted:?}"
        );
        let route_installs = count(&fixture::PHONE_ROUTE_INSTALLS);
        private_command_during_registration_retry(&mut caller, call_id, true);
        caller.read_revocation().unwrap();
        assert_eq!(count(&fixture::PHONE_ROUTE_INSTALLS), route_installs);
        assert_eq!(station(), station_before_dial);
    } else {
        caller.hangup();
    }
    result
}

/// An established incoming dialog loses its private grant when the registrar
/// challenges the current account again, even though the port configuration stays active.
fn registration_retires_authenticated_caller(
    client: &Client<'_>,
    port: &str,
    account: &str,
    socket: &UdpSocket,
    contact: SocketAddr,
    registration_id: &str,
    output: &fixture::ReviewOutput,
) {
    let calls = status_calls(port);
    let status = account.replacen("/configuration/", "/status/", 1);
    let station = || {
        [
            output.keyed.load(Ordering::Acquire),
            output.audible.load(Ordering::Acquire),
        ]
    };
    let quiet = station();
    let mut caller = Caller::connect(socket, contact, 1, true);
    assert!(caller.receive_private_audio() > 0);
    caller.digits("741#1234#");
    assert!(
        caller.during(true, || live_status::wait_for(client, &calls, |doc| {
            call(doc)["phase"] == "authenticated" && call(doc)["attached"] == false
        }))
    );

    let original_timeout = socket.read_timeout().unwrap();
    let receive = |deadline: Instant| {
        socket
            .set_read_timeout(Some(
                deadline
                    .checked_duration_since(Instant::now())
                    .expect("SIP registrar or established dialog did not progress"),
            ))
            .unwrap();
        let (message, source) = registrar::receive_register(socket, &mut [0; 8192]).unwrap();
        assert_eq!(source, contact);
        message
    };
    let send = |message: String| socket.send_to(message.as_bytes(), contact).unwrap();
    let refresh = receive(Instant::now() + Duration::from_secs(20));
    assert!(refresh.starts_with("REGISTER "));
    assert_eq!(registrar::header(&refresh, "Call-ID"), registration_id);
    assert_ne!(registrar::header(&refresh, "Expires"), "0");
    let challenge = registrar::response(&refresh, 401, true)
        .replace("realm=\"fixture\"", "realm=\"fixture-refresh\"");
    send(challenge.clone());

    // The authenticated retry and the controller's BYE can arrive in either order.
    // Keep the account unresolved until the old dialog has actually been revoked.
    let mut retry = None;
    let mut revoked = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while retry.is_none() || !revoked {
        let message = receive(deadline);
        if message.starts_with("BYE ") {
            assert_eq!(
                registrar::header(&message, "Call-ID"),
                "grant1@fixture.invalid"
            );
            send(registrar::response(&message, 200, false));
            revoked = true;
        } else {
            assert!(message.starts_with("REGISTER "));
            assert_eq!(registrar::header(&message, "Call-ID"), registration_id);
            if registrar::header(&message, "CSeq") == registrar::header(&refresh, "CSeq") {
                send(challenge.clone());
            } else {
                // Sofia can retain the original realm's Authorization alongside
                // the new one. Only a valid response for this challenge counts.
                let credentials = message
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .filter(|(name, _)| name.eq_ignore_ascii_case("Authorization"))
                    .map(|(_, value)| value.trim())
                    .collect::<Vec<_>>()
                    .join("\n");
                super::private_phone::digest::check_realm(&credentials, "fixture-refresh");
                retry = Some(message);
            }
        }
    }
    assert!(live_status::wait_for(client, &calls, |doc| {
        doc["_embedded"]["item"]
            .as_array()
            .is_some_and(Vec::is_empty)
    }));
    send(registrar::response(&retry.unwrap(), 200, false));
    socket.set_read_timeout(original_timeout).unwrap();
    assert!(live_status::wait_for(client, &status, |doc| {
        doc["status"]["registration"]["state"] == "registered"
    }));
    let replacement = Caller::connect(socket, contact, 2, true);
    assert!(replacement.receive_private_audio() > 0);
    assert!(live_status::wait_for(client, &calls, |doc| {
        call(doc)["phase"] == "private" && call(doc)["attached"] == false
    }));
    replacement.hangup();
    assert_eq!(
        station(),
        quiet,
        "both private dialogs must leave RF silent"
    );
}

pub(in super::super) fn positive_phone(scenario: &PairedScenario<'_>) {
    let case = std::env::var(CASE);
    if case.as_deref() != Ok("native-private-mailbox-suspended") {
        return exercise_positive_phone(scenario, None);
    }
    let listener =
        std::os::unix::net::UnixListener::bind(scenario.fixture.0.join(ACCOUNT_SOCKET)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = AtomicBool::new(false);
    let suspend = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            super::super::account_profile::broker_with_phone_suspension(listener, &stop, &suspend)
        });
        let _stop = Stop(&stop);
        exercise_positive_phone(scenario, Some(&suspend));
    });
}

fn create_owned_caller_mailbox(client: &Client<'_>) {
    let browser = format!("owner+{}", super::super::account_profile::OWNER);
    let request = |method, path, tag, body: &Value| {
        client.send_as_account(
            method,
            path,
            tag,
            Some(body),
            Some("console-owner"),
            Some(&browser),
        )
    };
    let user = request(
        "POST",
        "/api/v1/access/users/",
        None,
        &json!({"username":"phone-caller","first_name":"Test","password":"fixture-password"}),
    );
    assert_eq!(user.code, 201);
    let mailbox = request(
        "PUT",
        &user.headers["location"],
        Some(("If-Match", &user.headers["etag"])),
        &json!({"mailbox":{"number":"748","callsign":"N0TEST","pin":"1234"}}),
    );
    assert_eq!(mailbox.code, 200);
    assert_eq!(mailbox.body["mailbox"]["number"], "748");
    assert_eq!(mailbox.body["mailbox"]["pin_configured"], true);
}

fn exercise_positive_phone(scenario: &PairedScenario<'_>, suspend: Option<&AtomicBool>) {
    const REMOVAL_DIALOG: u32 = 11;

    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    fixture::REVIEW_CARRIER.store(false, Ordering::Release);
    let case = std::env::var(CASE);
    let unowned_mailbox = case.as_deref() == Ok("native-private-unowned-mailbox");
    let (mut document, address) = provisioning_with_browser(scenario, suspend.is_some());
    if unowned_mailbox || suspend.is_some() {
        document["access"] = json!({
            "account_socket": scenario.fixture.0.join(ACCOUNT_SOCKET),
            "issuer": "https://fixture.local/realms/test"
        });
    }
    let mut managed = Running::start(&serde_json::to_vec(&document).unwrap());
    let client = Client {
        pki: scenario.client.pki,
        port: address.port(),
        proxy: None,
    };
    client.ready();
    let request =
        json!({"key":"call","configuration":{"name":"Call","inherit_from":"site","enabled":false}});
    let publication_retry = case.as_deref() == Ok("native-private-outgoing-publication-retry");
    let created = if publication_retry
        || matches!(
            case.as_deref(),
            Ok("native-private-authorized" | "native-private-retained-vad")
        ) {
        first_edit(
            &client,
            "PATCH",
            SITE_PATH,
            json!([{"op":"replace","path":"/configuration/multiport","value":true}]),
        );
        edit(&client, "POST", PORTS, request)
    } else {
        first_edit(&client, "POST", PORTS, request)
    };
    let path = created.headers["location"].clone();
    let port = path.trim_end_matches('/').rsplit('/').next().unwrap();
    let id = port.parse().unwrap();
    let station = &managed.owners.as_ref().unwrap().station;
    *station.port.lock().unwrap() = Some(id);
    station.allow_open.store(true, Ordering::Release);
    let other = publication_retry.then(|| {
        let other = edit(
            &client,
            "POST",
            PORTS,
            json!({"key":"other","configuration":{
                "name":"Other","inherit_from":"site","enabled":false
            }}),
        )
        .headers["location"]
            .clone();
        let id = other.trim_end_matches('/').rsplit('/').next().unwrap();
        *station.other.lock().unwrap() = Some(id.parse().unwrap());
        put(
            &client,
            &format!("{other}interface/"),
            json!({"audio":{"device_identifier":"hw:other"}}),
        );
        put(
            &client,
            &other,
            json!({"name":"Other","inherit_from":"site","enabled":true}),
        );
        id.to_owned()
    });
    let output = fixture::watch_output(port);
    output
        .measure_without_carrier
        .store(true, Ordering::Release);
    fixture::WATCH_PHONE_PCM.store(true, Ordering::Release);
    put(
        &client,
        &format!("{path}interface/"),
        json!({"audio":{"device_identifier":"hw:fixture"}}),
    );
    put(
        &client,
        &format!("{path}radio/"),
        json!({"duplex_mode":"full"}),
    );
    // The RF counters below measure caller audio and mute fencing.
    put(
        &client,
        &format!("{path}telemetry/settings/"),
        json!({"courtesy_tone":{"sequence":""}}),
    );
    let pin = "$argon2id$v=19$m=19456,t=2,p=1$c2l4dGVlbi1ieXRlLXNhbHQ$JJvcFomwgumB44bmQdOCEbN00saqrIis8c6S0WG6Kzw";
    let mailbox = edit(
        &client,
        "POST",
        &format!("{path}mailboxes/"),
        json!({"key":"741","configuration":{
        "first_name":"Test","callsign":"N0TEST","pin_hash":pin}}),
    )
    .headers["location"]
        .clone();
    assert!(!client.get(&mailbox).body.to_string().contains(pin));
    if suspend.is_some() {
        create_owned_caller_mailbox(&client);
    }
    let access = case.as_deref() == Ok("native-private-mailbox-access");
    let display_mailbox = access.then(|| {
        let create = |number: &str| {
            edit(
                &client,
                "POST",
                &format!("{path}mailboxes/"),
                json!({
                    "key": number,
                    "configuration": {"first_name":"Test","callsign":"N0TEST","pin_hash":pin}
                }),
            )
        };
        let selected = create("0741").headers["location"].clone();
        create("7410");
        selected
    });
    if case.as_deref() == Ok("native-private-managed-iax") {
        super::phone_iax::positive_iax(
            &client,
            &path,
            &mailbox,
            managed.owners.as_ref().unwrap(),
            &output,
        );
        assert!(managed.stop());
        return;
    }
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    let mut settings = json!({
        "provider":{"protocol":"sip","server":"127.0.0.1","port":socket.local_addr().unwrap().port(),"username":"desk"},
        "credentials":{"password":"fixture-only"},"vad":{"enabled":false}
    });
    if access {
        settings["allow_mailboxes"] = json!(["741", "0741"]);
        settings["deny_mailboxes"] = json!(["741"]);
    }
    let account = edit(
        &client,
        "POST",
        &format!("{path}protocols/phone-patch/"),
        json!({"configuration":settings}),
    )
    .headers["location"]
        .clone();
    let reauth = case.as_deref() == Ok("native-private-registration-retirement");
    let (contact, registration_id) = thread::scope(|scope| {
        let network = scope.spawn(|| {
            let (validated, remote) = register(&socket);
            socket
                .send_to(
                    registrar::response_with_expiry(&validated, 200, false, reauth.then_some(16))
                        .as_bytes(),
                    remote,
                )
                .unwrap();
            (remote, registrar::header(&validated, "Call-ID").to_owned())
        });
        put(
            &client,
            &path,
            json!({"name":"Call","inherit_from":"site","enabled":true}),
        );
        network.join().unwrap()
    });
    wait_until(|| output.value.load(Ordering::Acquire) == 0);
    let mut auto_attach = None;
    let mut removing_caller = None;
    let receipt = if publication_retry {
        super::managed_phone_dial::publication_retry(
            &client,
            port,
            other.as_deref().unwrap(),
            &socket,
            contact,
            managed.owners.as_ref().unwrap(),
            &output,
        );
        None
    } else if let Some(suspend) = suspend {
        let count = |counter: &std::sync::atomic::AtomicUsize| counter.load(Ordering::Acquire);
        let verified = count(&fixture::PHONE_MAILBOX_VERIFIED);
        let quiet = || {
            [
                count(&fixture::PHONE_ROUTE_INSTALLS),
                count(&output.keyed),
                count(&output.audible),
            ]
        };
        let before = quiet();
        let mut caller = Caller::connect(&socket, contact, 1, true);
        caller.audible_greeting();
        suspend.store(true, Ordering::Release);
        caller.digits("748#1234#");
        caller.expect_revocation();
        assert!(!suspend.load(Ordering::Acquire));
        assert_eq!(count(&fixture::PHONE_MAILBOX_VERIFIED), verified + 1);
        assert_eq!(quiet(), before);
        assert!(live_status::wait_for(
            &client,
            &status_calls(&path),
            |doc| {
                doc["_embedded"]["item"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
            }
        ));
        None
    } else if unowned_mailbox {
        let count = |counter: &std::sync::atomic::AtomicUsize| counter.load(Ordering::Acquire);
        let verified = count(&fixture::PHONE_MAILBOX_VERIFIED);
        let rejected = count(&fixture::PHONE_MAILBOX_REJECTED);
        let quiet = || {
            [
                count(&fixture::PHONE_ROUTE_INSTALLS),
                count(&output.keyed),
                count(&output.audible),
            ]
        };
        let before = quiet();
        let mut caller = Caller::connect(&socket, contact, 1, true);
        caller.audible_greeting();
        caller.digits("741#1234#");
        caller.during(true, || {
            wait_until(|| count(&fixture::PHONE_MAILBOX_REJECTED) > rejected);
            assert!(live_status::wait_for(
                &client,
                &status_calls(&path),
                |doc| { call(doc)["phase"] == "private" && call(doc)["attached"] == false }
            ));
        });
        assert_eq!(count(&fixture::PHONE_MAILBOX_REJECTED), rejected + 1);
        assert_eq!(count(&fixture::PHONE_MAILBOX_VERIFIED), verified);
        assert_eq!(quiet(), before);
        caller.hangup();
        None
    } else if case.as_deref() == Ok("native-private-wideband-l16") {
        let mut caller = Caller::connect_wideband(&socket, contact, 1);
        let wire = fixture::PHONE_WIRE_ORIGINAL.load(Ordering::Acquire);
        let digits = fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire);
        let events = fixture::PHONE_EVENT_DIGITS.load(Ordering::Acquire);
        caller.wideband_tone();
        wait_until(|| fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire) > digits);
        assert_eq!(
            fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire),
            digits + 1
        );
        assert_eq!(fixture::PHONE_EVENT_DIGITS.load(Ordering::Acquire), events);
        assert!(fixture::PHONE_WIRE_ORIGINAL.load(Ordering::Acquire) >= wire + 320);
        caller.hangup();
        None
    } else if case.as_deref() == Ok("native-private-auto-attach") {
        let owner = managed.owners.as_ref().unwrap();
        let routes = fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire);
        let keyed = output.keyed.load(Ordering::Acquire);
        // A registered call can close before the incoming login prompt is queued.
        // It must release the registration as well as the unpublished peer.
        for (fault, dialog, registrations) in [
            (&owner.refuse_next_attach, 9, 0),
            (&owner.close_next_attach, 10, 1),
        ] {
            let [stops, detaches, destroyed] = owner.retirement();
            fault.store(true, Ordering::Release);
            Caller::expect_invite_refused(&socket, contact, dialog);
            assert!(!fault.load(Ordering::Acquire));
            let retired = [
                stops + registrations,
                detaches + registrations,
                destroyed + 1,
            ];
            wait_until(|| owner.retirement() == retired);
            assert!(live_status::wait_for(
                &client,
                &status_calls(&path),
                |doc| {
                    doc["_embedded"]["item"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
                }
            ));
            assert_eq!(
                fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire),
                routes
            );
            assert_eq!(output.keyed.load(Ordering::Acquire), keyed);
        }

        auto_attach = Some(explicit_attachment(
            &client, &path, &socket, contact, &output,
        ));
        blocked_private_prompt(
            &client,
            &path,
            &socket,
            contact,
            BlockedPrompt::VerifiedMenu,
        );
        let mut caller = Caller::connect(&socket, contact, REMOVAL_DIALOG, true);
        assert!(caller.receive_private_audio() > 0);
        let calls = status_calls(&path);
        let identity = call(&client.get(&calls).body)["call_id"].clone();
        assert!(identity.is_string());
        let (engine, _call) = crate::lifecycle::selected().unwrap();
        let voice_store = engine
            .run(|host| Ok(host.fixture_exchange_voice_store(None)))
            .unwrap()
            .expect("the native controller installed a voice store");
        let verified = fixture::PHONE_MAILBOX_VERIFIED.load(Ordering::Acquire);
        caller.digits("741#1234#");
        let authenticated = caller.during(true, || {
            live_status::wait_for(&client, &calls, |doc| {
                call(doc)["call_id"] == identity
                    && call(doc)["phase"] == "authenticated"
                    && call(doc)["attached"] == false
                    && fixture::PHONE_MAILBOX_VERIFIED.load(Ordering::Acquire) == verified + 1
            })
        });
        engine
            .run(move |host| {
                assert!(
                    host.fixture_exchange_voice_store(Some(voice_store))
                        .is_none()
                );
                Ok(())
            })
            .unwrap();
        assert!(
            authenticated,
            "the same caller must authenticate privately when voice storage is unavailable"
        );

        use crate::link::ring::tests::REFUSE_PHONE_REDIRECT;
        use rpt_advanced_core::runtime::RuntimeError;
        let id: PhoneCallId = identity.as_str().unwrap().parse().unwrap();
        let reply = engine
            .run(move |host| {
                let source = host
                    .phone_source(id)
                    .cloned()
                    .ok_or(RuntimeError::Rejected)?;
                host.phone_reply(&source).ok_or(RuntimeError::Rejected)
            })
            .unwrap();
        let installed = fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire);
        assert_eq!(
            REFUSE_PHONE_REDIRECT.swap(reply.identity(), Ordering::AcqRel),
            0
        );
        caller.digits("*3#");
        assert!(caller.during(true, || {
            wait_until(|| {
                REFUSE_PHONE_REDIRECT.load(Ordering::Acquire) == 0 && !reply.phone_media_allowed()
            });
            live_status::wait_for(&client, &calls, |doc| {
                call(doc)["call_id"] == identity
                    && call(doc)["phase"] == "authenticated"
                    && call(doc)["attached"] == false
            })
        }));
        assert!(reply.phone_authenticated() && !reply.ended() && !reply.phone_media_allowed());
        assert_eq!(
            fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire),
            installed
        );
        caller.digits("*3#");
        assert!(
            caller.during(true, || live_status::wait_for(&client, &calls, |doc| {
                call(doc)["phase"] == "attached" && call(doc)["attached"] == true
            }))
        );
        removing_caller = Some(caller);
        None
    } else if reauth {
        registration_retires_authenticated_caller(
            &client,
            &path,
            &account,
            &socket,
            contact,
            &registration_id,
            &output,
        );
        None
    } else if let Some(mailbox) = display_mailbox {
        let calls = status_calls(&path);
        let mut current = Caller::connect(&socket, contact, 40, true);
        current.audible_greeting();
        current.digits("0741#1234#");
        assert!(
            current.during(true, || live_status::wait_for(&client, &calls, |doc| {
                call(doc)["phase"] == "authenticated" && call(doc)["attached"] == false
            }))
        );
        thread::scope(|scope| {
            let closed = scope.spawn(move || current.expect_revocation());
            edit(
                &client,
                "PATCH",
                &mailbox,
                json!([{"op":"replace","path":"/configuration/first_name","value":"Updated"}]),
            );
            closed.join().unwrap();
        });
        assert_eq!(
            client.get(&mailbox).body["configuration"]["first_name"],
            "Updated"
        );
        assert!(live_status::wait_for(&client, &calls, |doc| {
            doc["_embedded"]["item"]
                .as_array()
                .is_some_and(Vec::is_empty)
        }));
        blocked_private_prompt(&client, &path, &socket, contact, BlockedPrompt::FieldRetry);
        blocked_private_prompt(
            &client,
            &path,
            &socket,
            contact,
            BlockedPrompt::SubmittedRetry,
        );
        Some(mailbox_access(
            &client,
            &path,
            &account,
            &socket,
            contact,
            &output,
            managed.owners.as_ref().unwrap(),
        ))
    } else {
        let keys = output.keyed.load(Ordering::Acquire);
        let audible = output.audible.load(Ordering::Acquire);
        let inband = case.as_deref() == Ok("native-private-inband");
        let mut caller = Caller::connect(&socket, contact, 1, !inband);
        assert!(caller.receive_private_audio() > 0);
        caller.digits("741#0000#");
        caller.audio(8, false);
        assert_eq!(
            output.keyed.load(Ordering::Acquire),
            keys,
            "caller keyed before mailbox login"
        );
        assert_eq!(
            output.audible.load(Ordering::Acquire),
            audible,
            "private prompt escaped to RF"
        );
        caller.digits("741#1234#");
        let calls = status_calls(&path);
        let identity = caller.during(true, || {
            assert!(live_status::wait_for(&client, &calls, |document| {
                call(document)["phase"] == "authenticated"
            }));
            call(&client.get(&calls).body)["call_id"].clone()
        });
        assert!(
            identity.is_string(),
            "the admitted caller needs an exact status identity"
        );
        let muted = |expected: bool| {
            live_status::wait_for(&client, &calls, |document| {
                let observed = call(document);
                observed["call_id"] == identity
                    && observed["attached"] == true
                    && observed["muted"] == expected
                    && (!expected || observed["active"] == false)
            })
        };
        caller.digits("*3#");
        assert!(
            caller.during(true, || muted(true)),
            "the admitted caller never attached muted"
        );
        caller.digits("*99#");
        assert!(
            caller.during(true, || muted(false)),
            "the admitted caller never unmuted"
        );
        caller.audio(18, false);
        assert!(
            output.keyed.load(Ordering::Acquire) > keys,
            "authorized attachment never keyed callback"
        );
        let counters = [
            &fixture::PHONE_ORIGINAL,
            &fixture::PHONE_FRESH,
            &fixture::PHONE_PERMITTED,
            &fixture::PHONE_ACCEPTED,
        ]
        .map(|count| count.load(Ordering::Acquire));
        eprintln!(
            "native PCMU nonzero samples original/fresh/permitted/accepted {counters:?}, callback keys {} audible {}",
            output.keyed.load(Ordering::Acquire),
            output.audible.load(Ordering::Acquire)
        );
        assert!(
            counters[3] > 0,
            "no authentic nonzero caller PCM was credited to the private RF route: {counters:?}"
        );
        assert!(
            output.audible.load(Ordering::Acquire) > audible,
            "actual PCMU never reached station callback"
        );
        caller.digits("*99#");
        caller.during(true, || {
            assert!(muted(true), "the admitted caller never muted again");
            wait_until(|| output.value.load(Ordering::Acquire) == 0);
        });
        let keyed_while_muted = output.keyed.load(Ordering::Acquire);
        let quiet = output.audible.load(Ordering::Acquire);
        // The old bare attach command is an idempotent same-port operation.
        let digits = fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire);
        caller.digits("*3#");
        caller.during(true, || {
            wait_until(|| fixture::PHONE_COMMAND_DIGITS.load(Ordering::Acquire) >= digits + 3);
            assert!(
                muted(true),
                "attaching the existing route changed its mute state"
            );
        });
        caller.audio(18, false);
        assert_eq!(output.keyed.load(Ordering::Acquire), keyed_while_muted);
        assert_eq!(output.audible.load(Ordering::Acquire), quiet);
        caller.digits("*99#");
        assert!(
            caller.during(true, || muted(false)),
            "the muted caller never reported itself unmuted"
        );
        caller.audio(18, false);
        assert!(
            output.keyed.load(Ordering::Acquire) > keyed_while_muted,
            "muted caller lost its digit path"
        );
        assert!(output.audible.load(Ordering::Acquire) > quiet);
        let revoked = if inband {
            eprintln!(
                "PCMU-only SIP: scoped mailbox login, attach, voice, mute and unmute reached the station callback"
            );
            caller
        } else {
            let owner = managed.owners.as_ref().unwrap();
            let identity = owner.read_identity();
            assert_eq!(identity.source, socket.local_addr().unwrap());
            assert_ne!(identity.clock_epoch, 0);
            let media = || {
                [
                    owner.read_count.load(Ordering::Acquire),
                    fixture::PHONE_ORIGINAL.load(Ordering::Acquire),
                    fixture::PHONE_FRESH.load(Ordering::Acquire),
                    fixture::PHONE_PERMITTED.load(Ordering::Acquire),
                    fixture::PHONE_ACCEPTED.load(Ordering::Acquire),
                    output.keyed.load(Ordering::Acquire),
                    output.dekeyed.load(Ordering::Acquire),
                    output.audible.load(Ordering::Acquire),
                    fixture::PHONE_LIVE_SAMPLES.load(Ordering::Acquire),
                    fixture::PHONE_GAP_CREDIT.load(Ordering::Acquire),
                    fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire),
                ]
            };
            if case.as_deref() == Ok("native-private-retained-vad") {
                caller.during(false, || {
                    edit(
                        &client,
                        "PATCH",
                        &account,
                        json!([{"op":"replace","path":"/configuration/vad/enabled","value":true}]),
                    )
                });
                assert_eq!(owner.read_identity(), identity);
                // Real packets from before the edit may still emerge. Drive genuine silent
                // RTP past the last nonzero sample and the documented 1000 ms speech hang,
                // 250 ms playout target and 500 ms maximum age of this profile.
                let mut last_nonzero = fixture::PHONE_ORIGINAL.load(Ordering::Acquire);
                let mut silent_packets = 0;
                let tail = (1000_usize + 250 + 500).div_ceil(20);
                for _ in 0..2 * tail {
                    caller.audio(1, true);
                    let current = fixture::PHONE_ORIGINAL.load(Ordering::Acquire);
                    if current == last_nonzero {
                        silent_packets += 1;
                    } else {
                        silent_packets = 0;
                        last_nonzero = current;
                    }
                    if silent_packets >= tail {
                        break;
                    }
                }
                assert_eq!(
                    silent_packets, tail,
                    "the observed SIP source never finished delivering its earlier real speech"
                );
                let quiet_keys = output.keyed.load(Ordering::Acquire);
                let prior = media();
                caller.audio(24, true);
                let after = media();
                eprintln!(
                    "retained silent RTP read/original/fresh/permitted/credited/key/dekey/audible/live/gap/route {prior:?} -> {after:?}"
                );
                assert!(
                    after[0] > prior[0] && after[8] > prior[8],
                    "fresh genuine silent RTP lost across policy edit"
                );
                assert_eq!(
                    after[1], prior[1],
                    "prior programme contaminated the silent observation"
                );
                assert_eq!(owner.read_identity(), identity);
                assert_eq!(
                    output.keyed.load(Ordering::Acquire),
                    quiet_keys,
                    "retained dialog must adopt newly enabled speech qualification"
                );
                assert_eq!(output.value.load(Ordering::Acquire), 0);
                caller.spoken_yes();
                caller.audio(12, true);
                assert!(
                    output.keyed.load(Ordering::Acquire) > quiet_keys,
                    "fresh spoken PCMU did not qualify the same VAD-enabled native call"
                );
                let voiced_keys = output.keyed.load(Ordering::Acquire);
                caller.audio(tail, true);
                assert_eq!(
                    output.value.load(Ordering::Acquire),
                    0,
                    "genuine speech hang must expire on continued silence"
                );
                let expired_voice = output.keyed.load(Ordering::Acquire);
                caller.audio(24, true);
                assert_eq!(
                    output.keyed.load(Ordering::Acquire),
                    expired_voice,
                    "an older positive classifier position renewed the expired voice hang"
                );
                eprintln!(
                    "retained VAD real speech keyed {voiced_keys}, expired on fresh silent RTP at {expired_voice}"
                );
                caller.during(true, || {
                    edit(
                        &client,
                        "PATCH",
                        &account,
                        json!([{"op":"replace","path":"/configuration/vad/enabled","value":false}]),
                    )
                });
                caller.audio(24, true);
                assert!(
                    output.keyed.load(Ordering::Acquire) > expired_voice,
                    "disabling speech qualification must restore live silent-speech admission on the same dialog"
                );
                assert_eq!(owner.read_identity(), identity);
                caller.during(false, || edit(&client,"PATCH",&account,json!([
            {"op":"add","path":"/configuration/timing","value":{"target_latency_ms":1,"maximum_latency_ms":1}},
            {"op":"add","path":"/configuration/isolate_peers","value":false}
        ])));
                wait_until(|| output.value.load(Ordering::Acquire) == 0);
                caller.resume_audio_clock();
                let expired = output.keyed.load(Ordering::Acquire);
                caller.audio(24, false);
                assert_eq!(
                    output.keyed.load(Ordering::Acquire),
                    expired,
                    "actual jitter-held RTP older than one millisecond must not open the retained route"
                );
                assert_eq!(owner.read_identity(), identity);
                caller.during(false, || edit(&client,"PATCH",&account,json!([
            {"op":"replace","path":"/configuration/timing","value":{"target_latency_ms":250,"maximum_latency_ms":500}},
            {"op":"replace","path":"/configuration/isolate_peers","value":true}
        ])));
                caller.audio(24, false);
                assert!(output.keyed.load(Ordering::Acquire) > expired);
                assert_eq!(owner.read_identity(), identity);
                eprintln!(
                    "retained native media owner {identity:?}, SIP contact {contact}, qualified VAD and 1/500ms cutoffs"
                );
            }
            let before_edit = media();
            caller.during(false, || {
                edit(
                    &client,
                    "POST",
                    PORTS,
                    json!({"key":"other","configuration":{
        "name":"Other","inherit_from":"site","enabled":false}}),
                )
            });
            let after_edit = media();
            caller.audio(18, false);
            let resumed = media();
            eprintln!(
                "station edit read/original/fresh/permitted/credited/key/dekey/audible/live/gap/route {before_edit:?} -> {after_edit:?} -> {resumed:?}; source {:?}",
                owner.read_identity()
            );
            assert!(
                resumed[0] > after_edit[0],
                "the established native owner stopped reading after unrelated adoption"
            );
            assert_eq!(owner.read_identity(), identity);
            assert!(
                resumed[7] > after_edit[7],
                "unrelated adoption lost the established call"
            );
            caller.hangup();
            wait_until(|| output.value.load(Ordering::Acquire) == 0);
            eprintln!("starting negotiated PCMU-only managed dialog");
            let mut second = Caller::connect(&socket, contact, 2, false);
            assert!(second.receive_private_audio() > 0);
            second.digits("741#1234#");
            second.digits("*3#");
            second.digits("*99#");
            let second_before = output.audible.load(Ordering::Acquire);
            second.audio(18, false);
            assert!(
                output.audible.load(Ordering::Acquire) > second_before,
                "the second authenticated in-band dialog never delivered audio to RF"
            );
            second
        };
        thread::scope(|scope| {
            let withdrawn_call = scope.spawn(move || revoked.expect_revocation());
            assert_eq!(client.edit("DELETE", &mailbox, None).code, 202);
            client.ready();
            withdrawn_call.join().unwrap();
        });
        None
    };
    wait_until(|| output.value.load(Ordering::Acquire) == 0);
    let remove_account = removing_caller.is_some();
    thread::scope(|scope| {
        let withdrawn = scope.spawn(|| {
            let mut bytes = [0; 8192];
            let mut registration_closed = false;
            let mut call_closed = !remove_account;
            while !registration_closed || !call_closed {
                let (message, remote) = registrar::receive_register(&socket, &mut bytes).unwrap();
                assert_eq!(remote, contact);
                if message.starts_with("REGISTER ") {
                    assert_eq!(registrar::header(&message, "Expires"), "0");
                    registration_closed = true;
                } else if remove_account && message.starts_with("BYE ") {
                    assert_eq!(
                        registrar::header(&message, "Call-ID"),
                        format!("grant{REMOVAL_DIALOG}@fixture.invalid")
                    );
                    call_closed = true;
                } else {
                    assert!(remove_account && message.starts_with("SIP/2.0 "));
                    continue;
                }
                socket
                    .send_to(registrar::response(&message, 200, false).as_bytes(), remote)
                    .unwrap();
            }
        });
        if remove_account {
            let removed = client.edit("DELETE", &account, None);
            assert_eq!(removed.code, 202, "{}", removed.body);
            let station = path.trim_end_matches('/').rsplit('/').next().unwrap();
            super::managed_asl::confirmed(
                &client,
                removed.body["desired_revision"].as_str().unwrap(),
                station,
            );
        } else {
            put(
                &client,
                &path,
                json!({"name":"Call","inherit_from":"site","enabled":false}),
            );
        }
        withdrawn.join().unwrap();
    });
    if remove_account {
        assert_eq!(client.get(&account).code, 404);
        assert!(live_status::wait_for(
            &client,
            &status_calls(&path),
            |doc| {
                doc["_embedded"]["item"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
            }
        ));
        eprintln!("PHONE_PATCH_REMOVED attached_call_closed=true radio_still_active=true");
    }
    drop(removing_caller);
    assert!(managed.stop());
    if publication_retry {
        assert!(
            WorkingFiles::open(&scenario.fixture.0)
                .unwrap()
                .try_writer_lease()
                .is_ok()
        );
        eprintln!(
            "PHONE_PUBLICATION_RETRY refused_once=true retired=true redial_attached=true pcm=true withdrawal=true joined=true"
        );
    } else if let Some(result) = auto_attach {
        assert!(
            WorkingFiles::open(&scenario.fixture.0)
                .unwrap()
                .try_writer_lease()
                .is_ok()
        );
        let ExplicitAttachment {
            private,
            authenticated,
            attached,
            starts_muted,
            muted_quiet,
            caller_unmuted,
            fresh_pcm_and_keying,
            caller_remuted,
        } = result;
        eprintln!(
            "PHONE_AUTO_ATTACH_CLOSED private={private} authenticated={authenticated} attached={attached} starts_muted={starts_muted} muted_quiet={muted_quiet} caller_unmuted={caller_unmuted} fresh_pcm_and_keying={fresh_pcm_and_keying} caller_remuted={caller_remuted} bye_200=true withdrawn=true joined=true writer_released=true"
        );
        assert!(
            private && authenticated,
            "reverse caller must authenticate privately"
        );
        assert!(
            attached,
            "an authenticated caller must be able to select reverse patch explicitly"
        );
        assert!(
            starts_muted && muted_quiet,
            "attached reverse caller must start inaudible and unkeyed"
        );
        assert!(
            caller_unmuted && fresh_pcm_and_keying && caller_remuted,
            "the exact caller must control its mute and pass fresh PCM and keying after unmute"
        );
    } else if let Some((denied, unlisted, exact_allowed, acl_only_bye)) = receipt {
        assert!(
            WorkingFiles::open(&scenario.fixture.0)
                .unwrap()
                .try_writer_lease()
                .is_ok()
        );
        eprintln!(
            "PHONE_MAILBOX_ACCESS_CLOSED denied={denied} unlisted={unlisted} exact_allowed={exact_allowed} acl_only_bye={acl_only_bye} byes_200=true withdrawn=true joined=true writer_released=true"
        );
        assert!(
            denied && unlisted && exact_allowed && acl_only_bye,
            "mailbox blocking must reject denied and unlisted IDs and revoke the newly denied live caller"
        );
    } else if suspend.is_some() {
        eprintln!(
            "A suspended mailbox owner lost the answered call before reverse patch admission"
        );
    } else if unowned_mailbox {
        eprintln!("Managed account mode rejected the legacy mailbox privately and left RF silent");
    } else if reauth {
        eprintln!(
            "AUTHENTICATED_CALL_REVOKED refresh_challenged=true bye_200=true fresh_login_required=true withdrawn=true joined=true"
        );
    } else if case.as_deref() == Ok("native-private-wideband-l16") {
        eprintln!("One L16 call at 16 kHz delivered an audible prompt and one in-band digit");
    } else {
        eprintln!(
            "two real dialogs on {contact}, private prompt delivered, station callback keys {} audible {}, grant revoked and native account withdrawn",
            output.keyed.load(Ordering::Acquire),
            output.audible.load(Ordering::Acquire)
        );
    }
}
