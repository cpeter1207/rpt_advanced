//! Terminal signaling, exact failure speech and retirement of pending calls.
use super::*;

pub(in super::super) struct Observation {
    busy_ack: bool,
    busy_text: bool,
    audible: bool,
    cancel: bool,
    final_ack: bool,
    cancel_quiet: bool,
    early_pcm: bool,
    receive_only: bool,
    answered: bool,
    fresh_pcm: bool,
    uplink: bool,
    retired: bool,
}

impl Observation {
    pub(in super::super) fn verify(self) {
        eprintln!(
            "PHONE_TERMINAL_CLOSED busy_ack={} busy_text={} local_busy_pcm={} cancel={} final_ack={} cancel_quiet={} withdrew=true joined=true writer=true",
            self.busy_ack,
            self.busy_text,
            self.audible,
            self.cancel,
            self.final_ack,
            self.cancel_quiet
        );
        eprintln!(
            "PHONE_PROGRESS_ANSWER_CLOSED early_pcm={} receive_only={} answered={} fresh_pcm={} uplink={} retired={}",
            self.early_pcm,
            self.receive_only,
            self.answered,
            self.fresh_pcm,
            self.uplink,
            self.retired
        );
        assert!(
            self.early_pcm
                && self.receive_only
                && self.answered
                && self.fresh_pcm
                && self.uplink
                && self.retired,
            "the same provisional dialog must transfer to fresh established bidirectional media"
        );
        assert!(
            self.busy_ack && self.busy_text && self.audible,
            "486 must speak the Fluent busy text on the originating DAC"
        );
        assert!(
            self.cancel && self.final_ack && self.cancel_quiet,
            "intentional hangup must cancel the exact pending call quietly"
        );
    }
}

pub(in super::super) fn voice(root: &Path) -> PathBuf {
    let voice = root.join("progress-80.onnx");
    fs::write(&voice, b"synthetic voice\n").unwrap();
    fs::write(
        root.join("progress-80.onnx.json"),
        br#"{"audio":{"sample_rate":8000}}"#,
    )
    .unwrap();
    fs::write(voice.with_extension("requests"), b"").unwrap();
    voice
}

fn response(socket: &UdpSocket, call: &Invite, status: u16) {
    let (head, _) = call
        .answer
        .split_once("Content-Type: application/sdp")
        .unwrap();
    let head = head.replacen("SIP/2.0 200 ", &format!("SIP/2.0 {status} "), 1);
    socket
        .send_to(
            format!("{head}Content-Length: 0\r\n\r\n").as_bytes(),
            call.source,
        )
        .unwrap();
}

fn wire(socket: &UdpSocket, call: &Invite, method: &str) -> Option<String> {
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut bytes = [0; 8192];
    let (msg, from) = registrar::receive_with_keepalives(socket, &mut bytes, |_, from| {
        assert_eq!(from, call.source)
    })
    .ok()?;
    (from == call.source && matches_dialog(&msg, call, method)).then_some(msg)
}

fn matches_dialog(request: &str, call: &Invite, method: &str) -> bool {
    let expected_to = match method {
        "CANCEL" | "INVITE" => call.to.split(";tag=").next().unwrap(),
        _ => call.to.as_str(),
    };
    request.starts_with(&format!("{method} "))
        && registrar::header(request, "Call-ID") == call.call_id
        && registrar::header(request, "From") == call.from
        && registrar::header(request, "To") == expected_to
        && registrar::header(request, "CSeq") == format!("{} {method}", call.sequence)
}

pub(in super::super::super) fn publication_retry(
    client: &Client<'_>,
    station: &str,
    other: &str,
    socket: &UdpSocket,
    contact: SocketAddr,
    owner: &super::super::super::phone_owner::Owners,
    output: &fixture::ReviewOutput,
) {
    let revision = client.get("/api/v1/health/").body["status"]["active_revision"].clone();
    managed_asl::confirmed(client, revision.as_str().unwrap(), station);
    managed_asl::confirmed(client, revision.as_str().unwrap(), other);
    let snapshot = format!("/api/v1/status/snapshot/?port={station}&topics=phone_patch");
    let public_media_epoch = || {
        let (engine, _call) = crate::lifecycle::selected().unwrap();
        let local = station.to_owned();
        engine
            .run(move |host| host.fixture_public_media_epoch(&local))
            .unwrap()
    };
    let command_on = |target: &str, revision: &Value, action: Value, outcome: &str| {
        let result = operation(
            client,
            json!({"submitted":true,"targets":[target],"expected_active_revision":revision,"action":action}),
        );
        assert_eq!(result.code, 200, "{}", result.body);
        let receipt = &result.body["receipt"]["outcomes"][0];
        assert_eq!(receipt["target"], target);
        assert_eq!(receipt["outcome"], outcome);
    };
    let command = |revision: &Value, action: Value, outcome: &str| {
        command_on(station, revision, action, outcome);
    };
    let provisional = |revision: &Value, isolated: bool| {
        let media = UdpSocket::bind("127.0.0.1:0").unwrap();
        command(
            revision,
            json!({"action":"phone_dial","parameter":NUMBER}),
            "admitted",
        );
        let mut invite = None;
        await_invite(socket, &media, &mut invite, false);
        let invite = invite.expect("admitted outgoing dial must reach the registrar");
        assert_eq!(invite.source, contact);
        assert_eq!(
            invite.target,
            format!("sip:{NUMBER}@{}", socket.local_addr().unwrap())
        );
        response(socket, &invite, 100);
        assert!(live_status::wait_for(client, &snapshot, |body| {
            body["status"]["ports"][station]["phone_patch"]["progress"]
                .as_object()
                .is_some_and(|rows| {
                    rows.len() == 1 && rows.values().all(|r| r["phase"] == "dialing")
                })
        }));
        assert_eq!(
            public_media_epoch() & 1,
            u64::from(isolated),
            "provisional dial"
        );
        (invite, media)
    };
    let answered = |revision: &Value, isolated: bool| {
        let (invite, media) = provisional(revision, isolated);
        socket.send_to(invite.answer.as_bytes(), contact).unwrap();
        assert!(wire(socket, &invite, "ACK").is_some());
        (invite, media)
    };
    let quiet = || {
        live_status::wait_for(client, &snapshot, |body| {
            let port = &body["status"]["ports"][station];
            port["identity"]["state"] == "active"
                && ["calls", "progress"].iter().all(|key| {
                    port["phone_patch"][*key]
                        .as_object()
                        .is_none_or(|rows| rows.is_empty())
                })
        })
    };

    let (pending, _media) = provisional(&revision, true);
    command_on(
        other,
        &revision,
        json!({"action":"phone_hangup"}),
        "indeterminate",
    );
    assert!(live_status::wait_for(client, &snapshot, |body| {
        body["status"]["ports"][station]["phone_patch"]["progress"]
            .as_object()
            .is_some_and(|rows| {
                rows.len() == 1 && rows.values().all(|row| row["phase"] == "dialing")
            })
    }));
    assert_eq!(public_media_epoch() & 1, 1);
    command(&revision, json!({"action":"phone_hangup"}), "admitted");
    let cancelled = wire(socket, &pending, "CANCEL").expect("the pending outgoing dial cancels");
    socket
        .send_to(
            registrar::response(&cancelled, 200, false).as_bytes(),
            contact,
        )
        .unwrap();
    response(socket, &pending, 487);
    assert!(wire(socket, &pending, "ACK").is_some());
    assert!(
        quiet(),
        "the cancelled dial retained a call or progress row"
    );
    assert_eq!(public_media_epoch() & 1, 0);

    use crate::{host::Host, lifecycle::Engine};
    use rpt_advanced_core::{
        command_language::prepare_runtime_action,
        runtime::{RuntimeError, links::LinkEffect},
    };
    use std::sync::Arc;

    let port = station.parse().unwrap();
    let admit_dial = move |host: &mut Host, engine: &Arc<Engine>| {
        let revision = engine.fixture_revision();
        let clock = engine.clock();
        let action =
            prepare_runtime_action(&json!({"action":"phone_dial","parameter":NUMBER})).unwrap();
        let (local, LinkEffect::PhoneDial(number, permit)) = host
            .runtime
            .management_action(port, "operator", &action, clock)?
        else {
            panic!("expected an admitted outgoing dial");
        };
        Ok::<_, RuntimeError>((local, number, permit, revision))
    };
    let (trial, call) = crate::lifecycle::selected().unwrap();
    let engine = Arc::clone(&trial);
    trial
        .run(move |host| {
            let (local, number, permit, revision) = admit_dial(host, &engine)?;
            host.fixture_reject_unready_phone_dial(&local, &number, &engine, permit, revision)
        })
        .unwrap();
    drop((trial, call));
    assert!(quiet());

    let begin_dial = move |host: &mut Host, engine: &Arc<Engine>| {
        let (local, number, permit, revision) = admit_dial(host, engine)?;
        host.begin_phone_dial(
            local,
            &number,
            Arc::downgrade(engine),
            permit,
            revision,
            true,
        )?;
        host.fixture_check_unanswered_phone_dial(engine.clock());
        Ok(())
    };

    #[derive(Clone, Copy)]
    enum PublicationEnd {
        LocalHangup,
        RemoteHangup,
        ConcurrentHangup,
        Deadline,
    }

    for end in [
        PublicationEnd::LocalHangup,
        PublicationEnd::RemoteHangup,
        PublicationEnd::ConcurrentHangup,
        PublicationEnd::Deadline,
    ] {
        let concurrent = matches!(end, PublicationEnd::ConcurrentHangup);
        let remote = matches!(end, PublicationEnd::RemoteHangup) || concurrent;
        let ended = 1 + usize::from(concurrent);
        let (engine, _call) = crate::lifecycle::selected().unwrap();
        let engine_owner = Arc::clone(&engine);
        engine
            .run(move |host| begin_dial(host, &engine_owner))
            .unwrap();

        let media = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut invite = None;
        await_invite(socket, &media, &mut invite, false);
        let invite = invite.expect("admitted outgoing dial must reach the registrar");
        assert_eq!(invite.source, contact);
        response(socket, &invite, 100);
        let signal = socket.try_clone().unwrap();
        let local = station.to_owned();
        let clock_owner = Arc::clone(&engine);
        let routes = fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire);
        let keys = output.keyed.load(Ordering::Acquire);
        let retirement = owner.retirement();
        let invite = engine
            .run(move |host| {
                let generation = host
                    .handoff_owner(&local)
                    .ok_or(RuntimeError::MissingNode)?;
                let owners = [(port, generation)].into();
                // Only the dial owner runs in this control turn. The normal Host
                // pump cannot yet submit or acknowledge the pending radio route.
                signal.send_to(invite.answer.as_bytes(), contact).unwrap();
                wait_until(|| {
                    let clock = clock_owner.clock();
                    host.poll_phone_dials(clock);
                    let domain = host.live_domain(&owners, clock).unwrap();
                    let status = &domain.ports[&port];
                    status.calls.is_empty()
                        && status
                            .phone_progress
                            .values()
                            .any(|(_, row)| row["phase"] == "publishing")
                });
                let notices = fixture::NOTICE_COUNT.load(Ordering::Acquire);
                if remote {
                    let reply = host.fixture_unique_outgoing_phone_reply(&local).unwrap();
                    assert!(!reply.ended());
                    assert!(wire(&signal, &invite, "ACK").is_some());
                    let competing = if concurrent {
                        let incumbent = host.live_domain(&owners, clock_owner.clock())?;
                        let first = incumbent.ports[&port]
                            .phone_progress
                            .keys()
                            .next()
                            .unwrap()
                            .clone();
                        begin_dial(host, &clock_owner)?;
                        host.poll_phone_dials(clock_owner.clock());
                        let media = UdpSocket::bind("127.0.0.1:0").unwrap();
                        let mut next = None;
                        await_invite(&signal, &media, &mut next, false);
                        let next = next.expect("the second dial has its own dialog");
                        assert_ne!(next.call_id, invite.call_id);
                        assert_eq!(next.source, contact);
                        signal.send_to(next.answer.as_bytes(), contact).unwrap();
                        wait_until(|| {
                            let clock = clock_owner.clock();
                            host.poll_phone_dials(clock);
                            let domain = host.live_domain(&owners, clock).unwrap();
                            let status = &domain.ports[&port];
                            status.calls.is_empty()
                                && status.phone_progress.len() == 2
                                && status
                                    .phone_progress
                                    .values()
                                    .all(|(_, row)| row["phase"] == "publishing")
                        });
                        assert!(wire(&signal, &next, "ACK").is_some());
                        Some((next, media, first))
                    } else {
                        None
                    };
                    send_remote_bye(&signal, &invite);
                    let mut bytes = [0; 8192];
                    let (response, from) =
                        registrar::receive_with_keepalives(&signal, &mut bytes, |_, from| {
                            assert_eq!(from, contact);
                        })
                        .unwrap();
                    assert_eq!(from, contact);
                    assert!(response.starts_with("SIP/2.0 200 "));
                    assert_eq!(registrar::header(&response, "Call-ID"), invite.call_id);
                    assert_eq!(registrar::header(&response, "CSeq"), "1 BYE");

                    // The wire response alone does not prove the media owner
                    // observed the close. Wait for this exact reply to retire.
                    wait_until(|| reply.ended());
                    if let Some((next, _media, first)) = competing {
                        let selected = host.fixture_unique_outgoing_phone_reply(&local).unwrap();
                        assert_ne!(selected.phone_source(), reply.phone_source());
                        host.hangup_outgoing_phone(&local)?;
                        assert!(selected.ended());
                        let remaining = host.live_domain(&owners, clock_owner.clock())?;
                        assert_eq!(remaining.ports[&port].phone_progress.len(), 1);
                        assert!(remaining.ports[&port].phone_progress.contains_key(&first));
                        assert!(hangup::receive_bye(&signal, &next, Duration::from_secs(4)));
                    }
                    host.poll_phone_dials(clock_owner.clock());
                    let source = reply.phone_source().unwrap();
                    assert!(host.phone_source(source.call_id()).is_none());
                } else if matches!(end, PublicationEnd::LocalHangup) {
                    host.hangup_outgoing_phone(&local)?;
                } else {
                    let reply = host.fixture_unique_outgoing_phone_reply(&local).unwrap();
                    let source = reply.phone_source().unwrap();
                    // The first publishing turn consumed one of 100 polls.
                    for _ in 0..98 {
                        host.poll_phone_dials(clock_owner.clock());
                        assert!(!reply.ended());
                    }
                    host.poll_phone_dials(clock_owner.clock());
                    assert!(reply.ended());
                    assert!(host.phone_source(source.call_id()).is_none());
                }
                assert_eq!(
                    fixture::NOTICE_COUNT.load(Ordering::Acquire),
                    notices + ended
                );
                let domain = host.live_domain(&owners, clock_owner.clock())?;
                assert!(domain.ports[&port].calls.is_empty());
                assert!(domain.ports[&port].phone_progress.is_empty());
                Ok(invite)
            })
            .unwrap();
        if !remote {
            assert!(wire(socket, &invite, "ACK").is_some());
            assert!(hangup::receive_bye(socket, &invite, Duration::from_secs(4)));
        }
        assert!(quiet(), "hangup during publication retained the call");
        assert_eq!(public_media_epoch() & 1, 0);
        assert_eq!(
            fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire),
            routes
        );
        wait_until(|| owner.retirement() == retirement.map(|count| count + ended));
        // Intentional local hangup is silent. Remote failure can queue the
        // normal station notice after the held control turn releases.
        if matches!(end, PublicationEnd::LocalHangup) {
            assert_eq!(output.keyed.load(Ordering::Acquire), keys);
        }
    }

    let prior = owner.retirement();
    let routes = fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire);
    owner.refuse_next_dial.store(true, Ordering::Release);
    command(
        &revision,
        json!({"action":"phone_dial","parameter":NUMBER}),
        // The HAL has already admitted the command when the native owner refuses it.
        "indeterminate",
    );
    assert!(!owner.refuse_next_dial.load(Ordering::Acquire));
    assert!(
        quiet(),
        "a refused native dial published a call or progress row"
    );
    assert_eq!(public_media_epoch() & 1, 0);
    assert_eq!(owner.retirement(), prior);
    assert_eq!(
        fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire),
        routes
    );

    owner.refuse_next_attach.store(true, Ordering::Release);
    let (failed, _media) = answered(&revision, true);
    assert!(hangup::receive_bye(socket, &failed, Duration::from_secs(4)));
    assert!(!owner.refuse_next_attach.load(Ordering::Acquire));
    assert!(quiet(), "unpublished dial retained a call or progress row");
    assert_eq!(owner.retirement(), [prior[0], prior[1], prior[2] + 1]);
    assert_eq!(
        fixture::PHONE_ROUTE_INSTALLS.load(Ordering::Acquire),
        routes
    );

    assert_eq!(
        public_media_epoch() & 1,
        0,
        "failed publication must release its claim"
    );
    let successful_redial = |revision: &Value, isolated: bool| {
        let (next, media) = answered(revision, isolated);
        let mut caller = Caller::answered(socket, contact, media, next.media, Some(101));
        caller.during(true, || {
            assert!(live_status::wait_for(client, &snapshot, |body| {
                body["status"]["ports"][station]["phone_patch"]["calls"]
                    .as_object()
                    .is_some_and(|calls| {
                        calls.len() == 1
                            && calls
                                .values()
                                .all(|c| c["direction"] == "outgoing" && c["attached"] == true)
                    })
            }));
        });
        let credited = fixture::PHONE_ACCEPTED.load(Ordering::Acquire);
        let audible = output.audible.load(Ordering::Acquire);
        caller.audio(65, false);
        assert!(fixture::PHONE_ACCEPTED.load(Ordering::Acquire) > credited);
        assert!(output.audible.load(Ordering::Acquire) > audible);
        assert_eq!(
            public_media_epoch() & 1,
            u64::from(isolated),
            "established call"
        );
        command(revision, json!({"action":"phone_hangup"}), "admitted");
        assert!(hangup::receive_bye(socket, &next, Duration::from_secs(4)));
        assert!(quiet(), "the successful redial did not retire");
        assert_eq!(
            public_media_epoch() & 1,
            0,
            "hangup must release the station"
        );
        next.call_id
    };
    let previous = successful_redial(&revision, true);
    assert_ne!(previous, failed.call_id);

    let accounts = client.get(&format!(
        "/api/v1/configuration/ports/{station}/protocols/phone-patch/"
    ));
    assert_eq!(accounts.code, 200);
    let links = accounts.body["_links"]["item"].as_array().unwrap();
    assert_eq!(links.len(), 1);
    let saved = edit(
        client,
        "PATCH",
        links[0]["href"].as_str().unwrap(),
        json!([
            {"op":"add","path":"/configuration/isolate_peers","value":false}
        ]),
    );
    let revised = &saved.body["desired_revision"];
    managed_asl::confirmed(client, revised.as_str().unwrap(), station);
    let before = public_media_epoch();
    assert_eq!(before & 1, 0);
    assert_ne!(successful_redial(revised, false), previous);
    assert_eq!(
        public_media_epoch(),
        before,
        "opted-out call must leave queued public audio current"
    );
}

fn withdraw_pending(socket: &UdpSocket, call: &Invite) {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut bytes = [0; 8192];
    let mut unregister: Option<String> = None;
    let mut cancelled = false;
    let mut acknowledged = false;
    loop {
        // Unregister and CANCEL may arrive in either order. Keep the registrar
        // transaction alive until Sofia has acknowledged the call's final 487.
        if acknowledged && let Some(request) = &unregister {
            socket.send_to(request.as_bytes(), call.source).unwrap();
            return;
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("pending dial and account did not withdraw");
        socket.set_read_timeout(Some(remaining)).unwrap();
        let (request, source) =
            registrar::receive_with_keepalives(socket, &mut bytes, |_, from| {
                assert_eq!(from, call.source);
            })
            .expect("pending dial and account withdrawal signaling");
        assert_eq!(source, call.source);
        if request.starts_with("REGISTER ") {
            assert_eq!(registrar::header(&request, "Expires"), "0");
            unregister = Some(registrar::response(&request, 200, false));
        } else if matches_dialog(&request, call, "CANCEL") {
            socket
                .send_to(registrar::response(&request, 200, false).as_bytes(), source)
                .unwrap();
            response(socket, call, 487);
            cancelled = true;
        } else if matches_dialog(&request, call, "ACK") {
            assert!(cancelled);
            acknowledged = true;
        } else {
            assert!(matches_dialog(&request, call, "INVITE"));
            response(socket, call, 100);
        }
    }
}

pub(super) fn marked(pcm: &[f32], hz: f64) -> bool {
    let mut count = 0;
    for block in pcm.chunks_exact(800) {
        let power: f64 = block.iter().map(|v| f64::from(*v).powi(2)).sum();
        let tone = power > 0.01
            && power_share(block, hz, power) > 0.72
            && power_share(block, 500.0, power) < 0.04;
        count = if tone { count + 1 } else { 0 };
        if count == 3 {
            return true;
        }
    }
    false
}

fn report_early_dac(pcm: &[f32], early_edges: Option<&[u8]>) {
    let mut longest = [0; 3];
    let mut active = [0; 3];
    let mut counts = [0; 3];
    let mut windows = 0;
    for block in pcm.chunks_exact(800) {
        let total: f64 = block.iter().map(|v| f64::from(*v).powi(2)).sum();
        let (original, ring) = if total.is_finite() && total > 0.0008 {
            let low = power_share(block, 440.0, total);
            let high = power_share(block, 480.0, total);
            let provider = power_share(block, 500.0, total);
            (
                provider > 0.65 && low + high < 0.03,
                low > 0.12 && high > 0.12 && low + high > 0.7 && provider < 0.03,
            )
        } else {
            (false, false)
        };
        let quiet = block.iter().all(|sample| sample.abs() < 0.001);
        for (index, matches) in [original, ring, quiet].into_iter().enumerate() {
            active[index] = if matches { active[index] + 1 } else { 0 };
            counts[index] += usize::from(matches);
            longest[index] = longest[index].max(active[index]);
        }
        windows += 1;
    }
    let ptt = early_edges.map(|edges| {
        (
            edges.iter().filter(|&&edge| edge == b'1').count(),
            edges.iter().filter(|&&edge| edge == b'0').count(),
        )
    });
    eprintln!(
        "PHONE_TERMINAL_EARLY_DAC frames={} windows={windows} counts_500_ring_quiet={counts:?} longest_500_ring_quiet={longest:?} early_ptt_assert_release={ptt:?}",
        pcm.len(),
    );
}

pub(in super::super) fn exercise(
    (client, station, active): (&Client<'_>, &str, &Value),
    terminator: &str,
    socket: &UdpSocket,
    invite: &mut Option<Invite>,
    voice: &Path,
    probes: Probes,
    (account, phone_withdrawn): (&str, &mut bool),
) -> Observation {
    let command = |digits: String| {
        let reply = operation(
            client,
            json!({"submitted":true,"targets":[station],
            "expected_active_revision":active,"action":{"action":"execute_dtmf","digits":digits}}),
        );
        let outcome = &reply.body["receipt"]["outcomes"][0];
        assert!(
            reply.code == 200 && outcome["outcome"] == "admitted" && outcome["target"] == station
        );
    };
    let dial = || command(format!("{DIAL_CODE}{NUMBER}{terminator}"));
    let first = invite.as_ref().unwrap();
    let old_id = first.call_id.clone();
    let position = || fs::metadata(&probes.dac).unwrap().len();
    let beginning = position();
    let requests = voice.with_extension("requests");
    let prior = fs::read(&requests).unwrap();
    response(socket, first, 486);
    let busy_ack = wire(socket, first, "ACK").is_some();
    let deadline = Instant::now() + Duration::from_secs(5);
    let audible = loop {
        if marked(&channel(&probes.dac, beginning, position()), 1_000.0) {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(100));
    };
    let spoken = fs::read(&requests).unwrap();
    let busy_text = spoken.strip_prefix(prior.as_slice()) == Some(b"busy\n".as_slice());

    let quiet = Probes::ready();
    let edges = fs::read(&quiet.ptt).unwrap();
    let start = position();
    dial();
    let media = UdpSocket::bind("127.0.0.1:0").unwrap();
    let source = first.source;
    *invite = None;
    await_invite(socket, &media, invite, false);
    let pending = invite.as_ref().unwrap();
    assert_eq!(pending.source, source);
    assert_ne!(pending.call_id, old_id);
    assert_eq!(
        pending.target,
        format!("sip:{NUMBER}@{}", socket.local_addr().unwrap())
    );
    response(socket, pending, 100);
    command(format!("{}{terminator}", hangup::CODE));
    let cancelled = wire(socket, pending, "CANCEL");
    if let Some(request) = &cancelled {
        socket
            .send_to(registrar::response(request, 200, false).as_bytes(), source)
            .unwrap();
    }
    response(socket, pending, 487);
    let final_ack = wire(socket, pending, "ACK").is_some();
    thread::sleep(Duration::from_secs(2));
    let end = position();
    let sampled = end >= start + 64_000;
    let speech_unchanged = fs::read(&requests).unwrap() == spoken;
    let ptt_unchanged = fs::read(&quiet.ptt).unwrap() == edges;
    let silent = channel(&probes.dac, start, end)
        .iter()
        .all(|v| v.abs() < 0.001);
    eprintln!(
        "PHONE_CANCEL sampled={sampled} speech_unchanged={speech_unchanged} ptt_unchanged={ptt_unchanged} silent={silent}"
    );
    let cancel_quiet = sampled && speech_unchanged && ptt_unchanged && silent;
    // A third dialog negotiates one source and keeps its original offered socket.
    // Only the final 200 unlocks uplink. Use different payloads on opposite sides
    // of the cut so a queued provisional suffix cannot satisfy the established oracle.
    let old_id = pending.call_id.clone();
    dial();
    let media = UdpSocket::bind("127.0.0.1:0").unwrap();
    *invite = None;
    await_invite(socket, &media, invite, false);
    let final_call = invite.as_ref().unwrap();
    assert_eq!(final_call.source, source);
    assert_ne!(final_call.call_id, old_id);
    assert_eq!(
        final_call.target,
        format!("sip:{NUMBER}@{}", socket.local_addr().unwrap())
    );
    let early_ptt_start = fs::metadata(&probes.ptt).ok();
    let early = final_call
        .answer
        .replacen("SIP/2.0 200 ", "SIP/2.0 183 ", 1);
    socket.send_to(early.as_bytes(), source).unwrap();
    let mut caller = Caller::answered(
        socket,
        source,
        media.try_clone().unwrap(),
        final_call.media,
        Some(101),
    );
    let start = position();
    let (send_span, max_late) = caller.provisional_train();
    let early_dac = channel(&probes.dac, start, position());
    let early_pcm = sustained(&early_dac, true);
    let early_ptt = (!early_pcm).then(|| fs::read(&probes.ptt).ok()).flatten();
    media
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let before_answer = media
        .recv_from(&mut [0u8; 2048])
        .is_err_and(|e| matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut));
    socket
        .send_to(final_call.answer.as_bytes(), source)
        .unwrap();
    let answered = wire(socket, final_call, "ACK").is_some();
    let uplink = caller.idle_rtp();
    caller.resume_audio_clock();
    let start = position();
    caller.audio_800hz(70);
    let fresh_pcm = marked(&channel(&probes.dac, start, position()), 800.0);
    let mut hangup = hangup::Observation::default();
    hangup.request(client, station, active, terminator, socket, final_call);
    let ended = hangup.command_ended_dialog();
    let retired = caller.media_quiet();

    let old_id = final_call.call_id.clone();
    dial();
    let media = UdpSocket::bind("127.0.0.1:0").unwrap();
    *invite = None;
    await_invite(socket, &media, invite, false);
    let pending = invite.as_ref().unwrap();
    assert_eq!(pending.source, source);
    assert_ne!(pending.call_id, old_id);
    assert_eq!(
        pending.target,
        format!("sip:{NUMBER}@{}", socket.local_addr().unwrap())
    );
    response(socket, pending, 100);
    let snapshot = format!("/api/v1/status/snapshot/?port={station}&topics=phone_patch");
    assert!(
        live_status::wait_for(client, &snapshot, |body| {
            body["status"]["ports"][station]["phone_patch"]["progress"]
                .as_object()
                .is_some_and(|attempts| {
                    attempts.len() == 1
                        && attempts
                            .values()
                            .any(|attempt| attempt["phase"] == "dialing")
                })
        }),
        "status did not publish the pending dial before the account edit"
    );

    let deleted = client.edit("DELETE", account, None);
    assert_eq!(deleted.code, 202, "{}", deleted.body);
    let revision = deleted.body["desired_revision"].as_str().unwrap();
    assert_ne!(active.as_str(), Some(revision));
    withdraw_pending(socket, pending);
    *phone_withdrawn = true;
    managed_asl::confirmed(client, revision, station);
    assert_eq!(client.get(account).code, 404);
    assert!(
        live_status::wait_for(client, &snapshot, |body| {
            let port = &body["status"]["ports"][station];
            port["identity"]["state"] == "active"
                && port["phone_patch"]["progress"]
                    .as_object()
                    .is_none_or(|attempts| attempts.is_empty())
        }),
        "the active station retained the retired dial"
    );
    eprintln!(
        "PHONE_PENDING_WITHDRAWN cancel=true final_ack=true unregistered=true active_station=true"
    );

    if !early_pcm {
        eprintln!(
            "PHONE_TERMINAL_EARLY_RTP packets=70 span_us={} max_late_us={}",
            send_span.as_micros(),
            max_late.as_micros()
        );
        let edges = early_ptt_start
            .and_then(|start| usize::try_from(start.len()).ok())
            .and_then(|start| early_ptt.as_deref()?.get(start..));
        report_early_dac(&early_dac, edges);
    }

    Observation {
        early_pcm,
        receive_only: before_answer,
        answered,
        fresh_pcm,
        uplink,
        retired: ended && retired,
        busy_ack,
        busy_text,
        audible,
        cancel: cancelled.is_some(),
        final_ack,
        cancel_quiet,
    }
}
