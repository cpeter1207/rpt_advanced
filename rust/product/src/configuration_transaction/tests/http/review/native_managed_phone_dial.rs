//! One complete registered command through the actual standalone SIP provider.
use super::{
    managed_asl,
    phone_caller::Caller,
    private_phone::{register, registrar},
    *,
};
use std::{
    io::ErrorKind,
    net::{SocketAddr, UdpSocket},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
};

#[path = "native_phone_pending.rs"]
mod attempts;
#[path = "native_phone_hangup.rs"]
mod hangup;
#[path = "native_phone_progress.rs"]
mod progress;

pub(super) use progress::terminal::publication_retry;

const MAPPING: &str = "fixture-dial";
const CONTROL_CODE: &str = "*508";
const DIAL_CODE: &str = "*509";
const NUMBER: &str = "01852";

struct Invite {
    source: SocketAddr,
    target: String,
    call_id: String,
    sequence: String,
    answer: String,
    from: String,
    to: String,
    media: SocketAddr,
}

fn await_invite(
    socket: &UdpSocket,
    media: &UdpSocket,
    invite: &mut Option<Invite>,
    answer_now: bool,
) {
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut wire = [0; 8192];
    let (request, source) = match registrar::receive_register(socket, &mut wire) {
        Ok(received) => received,
        Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => return,
        Err(error) => panic!("SIP fixture receive failed: {error}"),
    };
    assert!(request.starts_with("INVITE "));
    let authority = socket.local_addr().unwrap();
    let media_port = media.local_addr().unwrap().port();
    let description = format!(
        "v=0\r\no=test 1 1 IN IP4 127.0.0.1\r\ns=private\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {media_port} RTP/AVP 0 101\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-15\r\na=ptime:20\r\na=sendrecv\r\n"
    );
    let answer = registrar::response(&request, 200, false).replace("Content-Length: 0\r\n\r\n",
        &format!("Contact: <sip:recipient@{authority}>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{description}", description.len()));
    let address = request
        .lines()
        .find_map(|line| line.strip_prefix("c=IN IP4 "))
        .unwrap()
        .parse::<std::net::Ipv4Addr>()
        .unwrap();
    let port = request
        .lines()
        .find_map(|line| line.strip_prefix("m=audio "))
        .unwrap()
        .split_ascii_whitespace()
        .next()
        .unwrap()
        .parse::<u16>()
        .unwrap();
    assert!(address.is_loopback());
    *invite = Some(Invite {
        source,
        target: request.split_ascii_whitespace().nth(1).unwrap().to_owned(),
        call_id: registrar::header(&request, "Call-ID").to_owned(),
        sequence: registrar::header(&request, "CSeq")
            .split_ascii_whitespace()
            .next()
            .unwrap()
            .to_owned(),
        from: registrar::header(&request, "From").to_owned(),
        to: registrar::header(&answer, "To").to_owned(),
        answer,
        media: (address, port).into(),
    });
    if answer_now {
        socket
            .send_to(invite.as_ref().unwrap().answer.as_bytes(), source)
            .unwrap();
    }
}

enum DialogMedia<'a> {
    Programme(&'a str),
    IdleRtp,
    Handover(&'a Path),
}

fn exercise_dialog(
    socket: &UdpSocket,
    media: UdpSocket,
    invite: &Invite,
    witness: &Path,
    check: DialogMedia<'_>,
    request_hangup: impl FnOnce() -> Option<bool>,
) -> [bool; 5] {
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut wire = [0; 8192];
    let ack = registrar::receive_register(socket, &mut wire).is_ok_and(|(packet, source)| {
        packet.starts_with("ACK ")
            && source == invite.source
            && registrar::header(&packet, "Call-ID") == invite.call_id
            && registrar::header(&packet, "CSeq")
                .split_ascii_whitespace()
                .next()
                == Some(invite.sequence.as_str())
    });
    if !ack {
        return [false; 5];
    }
    let mut caller = Caller::answered(socket, invite.source, media, invite.media, Some(101));
    let station_pcm = match check {
        DialogMedia::Programme(_) => caller.station_audio(),
        DialogMedia::IdleRtp => caller.idle_rtp(),
        DialogMedia::Handover(carrier) => caller.rtp_handover(carrier),
    };
    // Observe station output before injecting the independent return waveform.
    assert_ne!(fs::read_to_string(witness).as_deref().ok(), Some("500Hz\n"));
    caller.audio(65, false);
    let phone_pcm = fs::read_to_string(witness).as_deref().ok() == Some("500Hz\n");
    if let Some(local_bye) = request_hangup() {
        if local_bye {
            return [ack, station_pcm, phone_pcm, false, caller.media_quiet()];
        }
        // Baseline cleanup uses the existing remote BYE only after the local observation closed.
    } else if let DialogMedia::Programme(forbidden) = check {
        caller.digits(forbidden);
    }
    send_remote_bye(socket, invite);
    let contact = invite.source;
    let mut media_retired = false;
    let mut command_isolated = true;
    let deadline = Instant::now() + Duration::from_secs(4);
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if remaining.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(remaining)).unwrap();
        let Ok((packet, source)) = registrar::receive_register(socket, &mut wire) else {
            break;
        };
        assert_eq!(source, contact);
        let same = registrar::header(&packet, "Call-ID") == invite.call_id;
        if same
            && packet.starts_with("SIP/2.0 200 ")
            && registrar::header(&packet, "CSeq") == "1 BYE"
        {
            media_retired = caller.media_quiet();
            break;
        }
        if packet.starts_with("BYE ") {
            socket
                .send_to(registrar::response(&packet, 200, false).as_bytes(), source)
                .unwrap();
        } else if packet.starts_with("INVITE ") && !same {
            command_isolated = false;
            socket
                .send_to(registrar::response(&packet, 486, false).as_bytes(), source)
                .unwrap();
        }
    }
    [ack, station_pcm, phone_pcm, command_isolated, media_retired]
}

fn send_remote_bye(socket: &UdpSocket, invite: &Invite) {
    let contact = invite.source;
    let authority = socket.local_addr().unwrap();
    let bye = format!(
        "BYE sip:desk@{contact} SIP/2.0\r\nVia: SIP/2.0/UDP {authority};branch=z9hG4bK-a5-end;rport\r\nMax-Forwards: 70\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: 1 BYE\r\nContent-Length: 0\r\n\r\n",
        invite.to, invite.from, invite.call_id
    );
    socket.send_to(bye.as_bytes(), contact).unwrap();
}

fn withdraw(
    socket: &UdpSocket,
    contact: SocketAddr,
    invite: Option<&Invite>,
    pending: Option<&attempts::Observation>,
) {
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut wire = [0; 8192];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("SIP account did not withdraw");
        socket.set_read_timeout(Some(remaining)).unwrap();
        let (request, source) = registrar::receive_register(socket, &mut wire).unwrap();
        assert_eq!(source, contact, "SIP account changed its signaling socket");
        if request.starts_with("REGISTER ") {
            assert_eq!(registrar::header(&request, "Expires"), "0");
            socket
                .send_to(registrar::response(&request, 200, false).as_bytes(), source)
                .unwrap();
            return;
        }
        if pending.is_some_and(|attempts| attempts.service_late_packet(socket, source, &request)) {
            continue;
        }
        let same_transaction =
            invite.is_some_and(|i| registrar::header(&request, "Call-ID") == i.call_id);
        assert!(
            same_transaction,
            "SIP fixture observed a second transaction"
        );
        if request.starts_with("INVITE ") {
            socket
                .send_to(invite.unwrap().answer.as_bytes(), source)
                .unwrap();
        } else if request.starts_with("BYE ") {
            socket
                .send_to(registrar::response(&request, 200, false).as_bytes(), source)
                .unwrap();
        } else {
            assert!(request.starts_with("ACK ") || request.starts_with("SIP/2.0 "));
        }
    }
}

pub(in super::super) fn run(scenario: &PairedScenario<'_>, case: &str) {
    let test_hangup = case == "standalone-managed-phone-hangup";
    let test_progress = case == "standalone-managed-phone-progress";
    let terminal = case == "standalone-managed-phone-progress-terminal";
    let handover = case == "standalone-managed-phone-rtp-handover";
    let idle_rtp = handover || case == "standalone-managed-phone-idle-rtp";
    let carrier = handover.then(|| {
        std::path::PathBuf::from(
            std::env::var_os("RPTADV_TEST_SIP_CARRIER_EDGE")
                .expect("isolated carrier edge fixture"),
        )
    });
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let authority = socket.local_addr().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    let (provision, address) = provisioning(scenario);
    let document = scenario.client.pki.join("managed-phone-dial.json");
    fs::write(&document, serde_json::to_vec(&provision).unwrap()).unwrap();
    fs::set_permissions(&document, fs::Permissions::from_mode(0o600)).unwrap();
    let client = Client {
        pki: scenario.client.pki,
        port: address.port(),
        proxy: None,
    };
    let witness = std::path::PathBuf::from(
        std::env::var_os("RPTADV_TEST_PHONE_AUDIO").expect("isolated station programme witness"),
    );
    let provisional_witness = matches!(
        case,
        "standalone-managed-phone-progress" | "standalone-managed-phone-progress-terminal"
    )
    .then_some(("RPTADV_TEST_PHONE_PROGRESS_WITNESS", "1"));
    let mut process = managed_asl::start_with(&document, provisional_witness);
    managed_asl::wait_service(&client, address, &mut process);
    let port = port(&client);
    let station = port.trim_end_matches('/').rsplit('/').next().unwrap();
    put(
        &client,
        &format!("{port}interface/"),
        json!({"audio":{"device_identifier":"3-1"}}),
    );
    put(
        &client,
        &format!("{port}radio/"),
        json!({"duplex_mode":"full"}),
    );
    put(
        &client,
        &format!("{port}tx/signaling/"),
        json!({"ptt":{"source":"radio_interface_gpio"}}),
    );
    if test_progress {
        // Measure SIP progress without the independent command activity cue.
        put(
            &client,
            &format!("{port}telemetry/settings/"),
            json!({"activity_indicator":{"mode":"disabled"}}),
        );
    }
    let voice = terminal.then(|| progress::terminal::voice(&scenario.fixture.0));
    if let Some(model) = &voice {
        put(
            &client,
            &format!("{port}telemetry/settings/"),
            json!({
                "speech":{"voice":model,"level_db":-6},
                "activity_indicator":{"mode":"disabled"}
            }),
        );
    }
    if idle_rtp || test_progress || terminal {
        // The opted-in GPIO fixture holds the dedicated carrier input inactive.
        put(
            &client,
            &format!("{port}rx/signaling/"),
            json!({"squelch":{"source":"radio_interface_gpio","enabled":true}}),
        );
    }
    let account = edit(
        &client,
        "POST",
        &format!("{port}protocols/phone-patch/"),
        json!({"configuration":{
            "provider":{"protocol":"sip","server":"127.0.0.1","port":authority.port(),"username":"desk"},
            "credentials":{"password":"fixture-only"},"vad":{"enabled":false}
        }}),
    )
    .headers["location"]
        .clone();

    let (enabled, contact) = thread::scope(|scope| {
        let registrar = scope.spawn(|| {
            let (request, contact) = register(&socket);
            socket
                .send_to(
                    registrar::response(&request, 200, false).as_bytes(),
                    contact,
                )
                .unwrap();
            contact
        });
        let result = client.edit(
            "PUT",
            &port,
            Some(&json!({"configuration":{
                "name":"Radio","inherit_from":"site","enabled":true
            }})),
        );
        let contact = registrar.join().unwrap_or_else(|failure| {
            let health = client.get("/api/v1/health/");
            let state = &health.body["status"];
            let wanted = result.body["desired_revision"].as_str();
            let edit_error = match result.body["error"].as_str() {
                Some("invalid_resource") => "invalid_resource",
                Some("conflict") => "conflict",
                Some("precondition_failed") => "precondition_failed",
                Some("unavailable") => "unavailable",
                Some("storage_fault") => "storage_fault",
                Some(_) => "other",
                None => "none",
            };
            eprintln!(
                "SIP fixture activation enable_http={} enable_error={edit_error} health_http={} desired_selected={} active_selected={} activation_failed={} station_owned={}",
                result.code,
                health.code,
                wanted.is_some() && state["desired_revision"].as_str() == wanted,
                wanted.is_some() && state["active_revision"].as_str() == wanted,
                state["historical_activation"] == "failed",
                state["owners"][station].as_u64().is_some_and(|generation| generation != 0),
            );
            resume_unwind(failure)
        });
        (result, contact)
    });

    let mut invite = None;
    let mut pending_result = None;
    let mut progress_result = None;
    let mut terminal_result = None;
    let mut phone_withdrawn = false;
    let mut hangup_result = hangup::Observation::default();
    let checked = catch_unwind(AssertUnwindSafe(|| {
        assert_eq!(enabled.code, 202, "SIP radio activation");
        managed_asl::confirmed(
            &client,
            enabled.body["desired_revision"].as_str().unwrap(),
            station,
        );
        let settings = format!("{port}command/settings/");
        let effective_path = effective(&settings);
        let prior = client.get(&effective_path);
        assert_eq!(prior.code, 200);
        let before = &prior.body["effective"];
        for mapping in before["mappings"].as_object().unwrap().values() {
            let existing = mapping["command"].as_str().unwrap();
            if (test_hangup || terminal) && !existing.is_empty() {
                assert!(!hangup::CODE.starts_with(existing) && !existing.starts_with(hangup::CODE));
            }
            assert!(
                existing.is_empty()
                    || [CONTROL_CODE, DIAL_CODE]
                        .iter()
                        .all(|code| !code.starts_with(existing) && !existing.starts_with(*code))
            );
        }
        let terminator = before["terminator"].as_str().unwrap();
        assert_eq!(terminator.len(), 1);
        assert!(!DIAL_CODE.contains(terminator) && !NUMBER.contains(terminator));
        let authored = |action, code| {
            json!({"configuration":{"mappings":{
                (MAPPING):{"action":action,"command":code,"protected":false}
            }}})
        };
        edit(
            &client,
            "PUT",
            &settings,
            authored("link_status", CONTROL_CODE),
        );
        let control = client.get(&effective_path);
        assert_eq!(control.code, 200);
        assert_eq!(
            control.body["effective"]["mappings"][MAPPING]["action"],
            "link_status"
        );
        assert_eq!(
            control.body["effective"]["mappings"][MAPPING]["command"],
            CONTROL_CODE
        );

        let mapped = client.edit("PUT", &settings, Some(&authored("phone_dial", DIAL_CODE)));
        let health = "/api/v1/health/";
        let mut active = client.get(health).body["status"]["active_revision"].clone();
        let mut selected = false;
        if let Some(wanted) = mapped.body["desired_revision"]
            .as_str()
            .filter(|_| mapped.code == 202)
        {
            let until = Instant::now() + Duration::from_secs(10);
            loop {
                let status = client.get(health).body["status"].clone();
                active = status["active_revision"].clone();
                selected = active == wanted
                    && status["desired_revision"] == wanted
                    && status["historical_activation"] == "confirmed";
                if selected
                    || status["historical_activation"] == "failed"
                    || Instant::now() >= until
                {
                    break;
                }
                process.running(until);
            }
        }

        let view = client.get(&effective_path);
        let mapping = &view.body["effective"]["mappings"][MAPPING];
        let effective = view.code == 200
            && mapping["action"] == "phone_dial"
            && mapping["command"] == DIAL_CODE;
        if test_hangup || terminal {
            // Keep the independently confirmed dial mapping when this second edit is refused.
            let mut candidate = authored("phone_dial", DIAL_CODE);
            candidate["configuration"]["mappings"]["fixture-hangup"] =
                json!({"action":"phone_hangup","command":hangup::CODE,"protected":false});
            let reply = client.edit("PUT", &settings, Some(&candidate));
            hangup_result.mapping_http = reply.code;
            if reply.code == 202 {
                managed_asl::confirmed(
                    &client,
                    reply.body["desired_revision"].as_str().unwrap(),
                    station,
                );
            }
            let view = client.get(&effective_path);
            let entry = &view.body["effective"]["mappings"]["fixture-hangup"];
            hangup_result.effective = view.code == 200
                && entry["action"] == "phone_hangup"
                && entry["command"] == hangup::CODE;
            active = client.get(health).body["status"]["active_revision"].clone();
        }
        if case == "standalone-managed-phone-pending" {
            assert!(
                mapped.code == 202 && selected && effective,
                "confirmed phone_dial mapping"
            );
            pending_result = Some(attempts::exercise(
                &client,
                station,
                &active,
                terminator,
                &socket,
                contact,
                process.0.id(),
            ));
            return None;
        }
        let probes = (test_progress || terminal).then(progress::Probes::ready);
        let submit_digits = |digits: String| {
            operation(
                &client,
                json!({"submitted":true,"targets":[station],
                "expected_active_revision":active,
                "action":{"action":"execute_dtmf","digits":digits}}),
            )
        };
        let dial = format!("{DIAL_CODE}{NUMBER}{terminator}");
        let submitted = submit_digits(dial.clone());
        let receipt = &submitted.body["receipt"]["outcomes"][0];
        let admitted = receipt["target"] == station && receipt["outcome"] == "admitted";
        let media = UdpSocket::bind("127.0.0.1:0").unwrap();
        await_invite(&socket, &media, &mut invite, !test_progress && !terminal);
        if let Some(probes) = probes {
            let call = invite.as_ref().expect("selected outgoing INVITE");
            assert!(selected && effective && admitted && submitted.code == 200);
            assert_eq!(call.source, contact);
            assert_eq!(call.target, format!("sip:{NUMBER}@{authority}"));
            if let Some(model) = &voice {
                assert!(hangup_result.mapping_http == 202 && hangup_result.effective);
                terminal_result = Some(progress::terminal::exercise(
                    (&client, station, &active),
                    terminator,
                    &socket,
                    &mut invite,
                    model,
                    probes,
                    (&account, &mut phone_withdrawn),
                ));
            } else {
                progress_result = Some(probes.exercise(&socket, media, call));
            }
            return None;
        }
        let check = match carrier.as_deref() {
            Some(carrier) => DialogMedia::Handover(carrier),
            None if idle_rtp => DialogMedia::IdleRtp,
            None => DialogMedia::Programme(&dial),
        };
        let media = invite.as_ref().map_or([false; 5], |call| {
            exercise_dialog(&socket, media, call, &witness, check, || {
                if case == "standalone-managed-phone-dial" {
                    let status = port.replacen("/configuration/", "/status/", 1);
                    let calls = client.get(&format!("{status}calls/?limit=1"));
                    assert_eq!(calls.code, 200);
                    let active_call = &calls.body["_embedded"]["item"][0];
                    assert_eq!(active_call["direction"], "outgoing");
                    assert_eq!(active_call["attached"], true);
                    let call_id = active_call["call_id"].as_str().unwrap();
                    assert!(
                        live_status::wait_for(&client, &format!("{status}peers/?limit=1"), |body| {
                            let peer = &body["_embedded"]["item"][0];
                            peer["call_id"] == call_id
                                && peer["type"] == "phone"
                                && peer["state"] == "connected"
                                && peer.get("connection_generation").is_none()
                                && peer.get("media").is_none()
                        }),
                        "attached SIP peer must be identified by its public call rather than a numeric link owner"
                    );
                }
                test_hangup.then(|| {
                    hangup_result.request(&client, station, &active, terminator, &socket, call)
                })
            })
        });
        Some((
            mapped.code,
            selected,
            view.code,
            effective,
            submitted.code,
            admitted,
            media,
        ))
    }));

    process.signal("-TERM");
    if !phone_withdrawn {
        withdraw(&socket, contact, invite.as_ref(), pending_result.as_ref());
    }
    wait_stopped(&mut process);
    assert!(
        WorkingFiles::open(&scenario.fixture.0)
            .unwrap()
            .try_writer_lease()
            .is_ok()
    );
    let checked = checked.unwrap_or_else(|failure| resume_unwind(failure));
    if let Some(result) = terminal_result {
        result.verify();
        return;
    }
    if let Some(result) = progress_result {
        result.verify();
        return;
    }
    if let Some(result) = pending_result {
        result.verify();
        return;
    }
    let (
        mapping_http,
        selected,
        effective_http,
        effective,
        work_http,
        admitted,
        [ack, station_pcm, phone_pcm, command_isolated, media_retired],
    ) = checked.expect("single-dialog case");
    let reached_recipient = invite.as_ref().is_some_and(|call| {
        call.source == contact && call.target == format!("sip:{NUMBER}@{authority}")
    });
    if handover {
        eprintln!(
            "RTP_HANDOVER_CLOSED invite_matches={reached_recipient} ack={ack} handover={station_pcm} phone_pcm={phone_pcm} media_retired={media_retired} withdrawal_200=true foreground_joined=true writer_released=true"
        );
        assert!(mapping_http == 202 && selected && effective && admitted && reached_recipient);
        assert!(
            ack && phone_pcm && media_retired,
            "the handover call must establish, exchange caller PCM and retire"
        );
        assert!(
            station_pcm,
            "private SIP RTP must move from silence through station programme and back without rewinding"
        );
        return;
    }
    if idle_rtp {
        eprintln!(
            "IDLE_SIP_CLOSED invite_matches={reached_recipient} ack={ack} idle_rtp={station_pcm} phone_pcm={phone_pcm} media_retired={media_retired} withdrawal_200=true foreground_joined=true writer_released=true"
        );
        assert!(mapping_http == 202 && selected && effective && admitted && reached_recipient);
        assert!(
            ack && media_retired,
            "the idle call must establish and retire"
        );
        assert!(
            station_pcm,
            "answered outgoing SIP must start silent RTP before caller audio or local carrier"
        );
        assert!(
            phone_pcm,
            "the idle call must play caller audio with local carrier held inactive"
        );
        return;
    }
    if test_hangup {
        assert!(
            mapping_http == 202 && selected && effective && admitted && reached_recipient,
            "independent original dial mapping must establish the selected recipient"
        );
        assert!(
            ack && station_pcm && phone_pcm,
            "established call must carry both PCM directions before hangup"
        );
        assert!(
            media_retired,
            "exact dialog must close and media retire before releasing the foreground"
        );
        hangup_result.verify();
        return;
    }
    eprintln!(
        "A5_SIP_CLOSED digest_registered=true withdrawal_200=true foreground_joined=true writer_released=true mapping_http={mapping_http} selected={selected} effective_http={effective_http} effective={effective} operation_http={work_http} admitted={admitted} invite={} invite_matches={reached_recipient}",
        invite.is_some()
    );
    eprintln!(
        "A5_SIP_MEDIA ack={ack} station_to_phone={station_pcm} phone_to_station={phone_pcm} command_isolated={command_isolated} media_retired={media_retired}"
    );
    assert!(
        mapping_http == 202 && selected && effective && admitted && reached_recipient,
        "A5 completed phone_dial mapping must originate exactly one INVITE for the complete number on the selected SIP account"
    );
    assert!(
        ack && station_pcm && phone_pcm && command_isolated && media_retired,
        "A5 answered SIP must exchange both PCM directions, deny called-party commands and retire media on BYE"
    );
}
