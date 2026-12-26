use super::*;
use rpt_advanced_core::{command_language::MacroOutcome, config::resources::candidate::ResourceId};
use serde_json::{Value, json};

pub(crate) fn command_host(settings: Value) -> Host {
    Host::fixture_start(
        configuration("usb", &[(Kind::Command, "", settings)]),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap()
}

pub(crate) fn at(ms: u64) -> RuntimeClock {
    RuntimeClock {
        now_ms: ms,
        ..clock()
    }
}

#[cfg(target_os = "linux")]
#[test]
fn disconnect_all_reports_every_removed_link_and_bounds_only_the_list_of_nodes() {
    use rpt_advanced_core::{
        config::resources::candidate::ResourceScope, management::routes::Target,
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    let port: ResourceId = LOCAL.parse().unwrap();
    let owners = std::collections::BTreeMap::from([(port, host.handoff_owner(LOCAL).unwrap())]);
    let remotes: Vec<_> = (4000..4017).map(|node| node.to_string()).collect();
    for remote in &remotes {
        attach(&mut host, remote, LinkAction::Transceive, Mode::TRANSCEIVE);
    }
    assert_eq!(host.peers.len(), remotes.len());
    // A wire/local display node name is not the UUID of this selected port.
    host.immediate("1000", LinkEffect::Detach(remotes.clone()), clock())
        .unwrap();
    assert_eq!(host.peers.len(), remotes.len());
    assert!(
        host.live_domain(&owners, clock()).unwrap().ports[&port]
            .last_disconnect
            .is_none()
    );
    for count in [remotes.len(), 0] {
        let effect = host
            .runtime
            .command(
                LOCAL,
                operation(LinkAction::DisconnectAll, ""),
                clock(),
                false,
            )
            .unwrap();
        host.immediate(LOCAL, effect, clock()).unwrap();
        assert!(host.peers.is_empty());
        let fields = host
            .live_domain(&owners, clock())
            .unwrap()
            .fixture_status_fields(ResourceScope::Port(port), None, Target::Metadata);
        let receipt = &fields["last_disconnect"];
        assert_eq!(receipt["selected_count"], json!(count));
        assert_eq!(receipt["removed_count"], json!(count));
        let nodes = receipt["peer_nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), count.min(16));
        let unique: std::collections::BTreeSet<_> =
            nodes.iter().map(|node| node.as_str().unwrap()).collect();
        assert_eq!(unique.len(), nodes.len());
        assert!(
            unique
                .into_iter()
                .all(|node| remotes.iter().any(|remote| remote == node))
        );
    }
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn disconnecting_a_recovering_link_does_not_report_a_transport_removal() {
    use rpt_advanced_core::{
        config::resources::candidate::ResourceScope, management::routes::Target,
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let port: ResourceId = LOCAL.parse().unwrap();
    let owners = std::collections::BTreeMap::from([(port, host.handoff_owner(LOCAL).unwrap())]);
    let provider = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| host.peers[0].control.status_connected);

    let LinkEffect::Connect(attempt) = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::PermanentTransceive, "4000"),
            clock(),
            false,
        )
        .unwrap()
    else {
        panic!("expected permanent dial");
    };
    assert!(
        !host
            .runtime
            .finish_connect(LOCAL, attempt, false, clock())
            .unwrap()
    );

    let status = |host: &mut Host| host.live_domain(&owners, clock()).unwrap();
    let before = status(&mut host);
    let station = &before.ports[&port];
    assert_eq!(station.peers.len(), 1);
    assert_eq!(station.peers[0].node.as_deref(), Some("2000"));
    assert_eq!(station.link_retries.len(), 1);
    assert_eq!(station.link_retries[0].node.as_deref(), Some("4000"));

    for (action, remote, removed, node) in [
        (LinkAction::DisconnectPermanent, "4000", 0, "4000"),
        (LinkAction::DisconnectAll, "", 1, "2000"),
    ] {
        let effect = host
            .runtime
            .command(LOCAL, operation(action, remote), clock(), false)
            .unwrap();
        assert!(
            matches!(&effect, LinkEffect::Detach(nodes) if nodes.len() == 1 && nodes[0] == node)
        );
        host.immediate(LOCAL, effect, clock()).unwrap();

        let domain = status(&mut host);
        let station = &domain.ports[&port];
        assert_eq!(station.peers.len(), 1 - removed);
        assert!(
            station
                .link_retries
                .iter()
                .all(|retry| retry.node.as_deref() != Some("4000"))
        );
        let hal = domain.fixture_status_fields(ResourceScope::Port(port), None, Target::Metadata);
        assert_eq!(
            hal["last_disconnect"],
            json!({"selected_count":1,"removed_count":removed,"peer_nodes":[node]})
        );
    }
    assert!(host.fixture_stop(20));
    assert_eq!(provider.lock().unwrap().drops, 1);
}

#[test]
fn registered_startup_connect_survives_answer_and_local_partial_command() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let config = configuration(
        "usb",
        &[
            (
                Kind::Command,
                "",
                json!({"mappings":{"mute":{"command":"AB","protected":false,"action":"rx_mute_toggle","target":"port"}}}),
            ),
            (
                Kind::Macro,
                "boot",
                json!({"actions":[{"action":"connect","parameter":"2000"},{"action":"pause","timing":{"duration_ms":15}},{"action":"message","message":"Ready","destination":"local"}]}),
            ),
            (
                Kind::Event,
                "start",
                json!({"start":{"at":"controller_start","macro":"boot"}}),
            ),
        ],
    );
    let mut host =
        Host::fixture_start(config, media(), services(), Instant::now(), clock()).unwrap();
    let Some((LinkEffect::Connect(dial), dial_receipt)) =
        host.runtime.advance_commands(LOCAL, at(10)).unwrap()
    else {
        panic!("startup dial")
    };
    assert!(
        host.runtime
            .digit(
                LOCAL,
                DigitEvent::Digit {
                    digit: 'A',
                    now_ms: 10
                }
            )
            .is_none()
    );
    assert!(
        host.runtime
            .finish_connect(LOCAL, dial, true, at(11))
            .unwrap()
    );
    let (io, _) = peer(48000);
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, at(11))
        .unwrap();
    assert!(
        host.runtime
            .advance_commands(LOCAL, at(11))
            .unwrap()
            .is_none()
    );
    assert!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .take_command_completion()
            .is_none()
    );
    dial_receipt.settle(true);
    assert!(
        host.runtime
            .advance_commands(LOCAL, at(12))
            .unwrap()
            .is_none()
    );
    assert!(
        host.runtime
            .digit(
                LOCAL,
                DigitEvent::Digit {
                    digit: 'B',
                    now_ms: 12
                }
            )
            .is_none()
    );
    let Some(DigitOutcome::Mapped(input)) = host.runtime.digit(
        LOCAL,
        DigitEvent::Digit {
            digit: '#',
            now_ms: 12,
        },
    ) else {
        panic!("partial RF command survived link attachment")
    };
    host.runtime.dispatch_mapping(LOCAL, input, at(12)).unwrap();
    assert!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    );
    assert!(
        host.runtime
            .advance_commands(LOCAL, at(26))
            .unwrap()
            .is_none()
    );
    let Some((LinkEffect::None, message)) = host.runtime.advance_commands(LOCAL, at(27)).unwrap()
    else {
        panic!("message after pause")
    };
    assert!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .take_command_completion()
            .is_none()
    );
    message.settle(true);
    assert!(
        host.runtime
            .advance_commands(LOCAL, at(28))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .take_command_completion()
            .unwrap()
            .outcome,
        MacroOutcome::Completed
    );
    assert!(host.fixture_stop(32));
}

// Step the actual provider session at a deterministic receipt time. The host owns its normal
// control endpoint and drains the unchanged bounded handoff on its next pump.
fn attached_session(
    host: &mut Host,
) -> (PeerSession, Arc<Mutex<crate::link::session::tests::State>>) {
    use rpt_advanced_core::link::PeerIdentity;
    let (io, state) = peer(48_000);
    let (_, out) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
    let (session, control) = PeerSession::prepare(io, out, "1000", "2000", false).unwrap();
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .attach_ingress(
            PeerIdentity::from_operator("2000").unwrap(),
            control.reply_target(),
        )
        .unwrap();
    host.peers.push(PeerOwner {
        local: LOCAL.into(),
        remote: "2000".into(),
        mode: Mode::TRANSCEIVE,
        group: None,
        announced: true,
        superseded: false,
        control,
    });
    (session, state)
}

#[test]
fn registered_same_batch_unlock_protected_and_select_forward_use_own_ingress() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = Host::fixture_start(
        configuration(
            "usb",
            &[
                (
                    Kind::Allstarlink,
                    "",
                    json!({
                        "node_number":1000, "iax":{"registration_url":""},
                        "static_nodes":{
                            "2000":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1"},
                            "4000":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1"}
                        }
                    }),
                ),
                (
                    Kind::Command,
                    "",
                    json!({"mappings":{
                        "mute":{"command":"B","action":"rx_mute_toggle","target":"port","protected":true},
                        "choose":{"command":"C","protected":false,"action":"select_command_target"}
                    }}),
                ),
            ],
        ),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let hash =
        "$argon2id$v=19$m=1024,t=2,p=1$Zml4dHVyZTE$B1VnpG+RsPUNLprBqRc964o5W2vBdnP8VyhbqpcwHyE";
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .configure_admin(hash, hash, 60000);
    let (mut session, state) = attached_session(&mut host);
    for digit in b"B#D#*8001234#B#C4000#5" {
        state.lock().unwrap().input.push_back(Input::Digit(*digit));
        session.step(10).unwrap();
    }
    host.pump(at(11)).unwrap();
    assert!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    );
    let reply = host.peers[0].control.reply_target();
    let ops = host.take_operations();
    assert!(
        matches!(ops.as_slice(),[(_,DigitOutcome::Operation(op))] if op.command.node=="4000" && op.digit==Some('5') && op.reply.as_ref()==Some(&reply)),
        "{ops:?}"
    );
    session.stop();
    assert!(host.fixture_stop(20));
}

#[test]
fn protected_rf_service_actions_require_a_live_permit_and_hand_off_once() {
    use crate::service_request::rptadv_product_take_service_request_v1 as take;

    const CASE: &str = "RPTADV_TEST_RF_SERVICE_HANDOFF";
    const TEST: &str = "host::tests::commands::protected_rf_service_actions_require_a_live_permit_and_hand_off_once";
    let mode = match std::env::var(CASE).ok().as_deref() {
        Some("restart") => ("*802#", 1),
        Some("reboot") => ("*803#", 2),
        _ => {
            // The supervisor mailbox is process-wide. Each fixture consumes only its own request.
            for action in ["restart", "reboot"] {
                assert!(
                    std::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", TEST, "--nocapture"])
                        .env(CASE, action)
                        .status()
                        .unwrap()
                        .success()
                );
            }
            return;
        }
    };
    let (digits, expected) = mode;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = command_host(json!({}));
    let hash =
        "$argon2id$v=19$m=1024,t=2,p=1$Zml4dHVyZTE$B1VnpG+RsPUNLprBqRc964o5W2vBdnP8VyhbqpcwHyE";
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .configure_admin(hash, hash, 100);
    let enter = |host: &mut Host, text: &str, now_ms| {
        let mut outcome = None;
        for digit in text.chars() {
            outcome = host
                .runtime
                .digit(LOCAL, DigitEvent::Digit { digit, now_ms });
        }
        let Some(DigitOutcome::Mapped(input)) = outcome else {
            panic!("fixture expected a mapped DTMF command");
        };
        host.runtime
            .dispatch_mapping(LOCAL, input, at(now_ms))
            .unwrap()
    };
    enter(&mut host, "*8001234#", 10);
    let unavailable = enter(&mut host, digits, 11);
    assert!(matches!(unavailable, LinkEffect::Service(..)));
    assert!(matches!(
        host.immediate(LOCAL, unavailable, at(11)),
        Err(RuntimeError::Unavailable)
    ));

    assert_eq!(take(), 0);
    let expired = enter(&mut host, digits, 12);
    assert!(matches!(
        host.immediate(LOCAL, expired, at(111)),
        Err(RuntimeError::Rejected)
    ));
    assert_eq!(take(), 0);

    enter(&mut host, "*8001234#", 112);
    let valid = enter(&mut host, digits, 113);
    host.immediate(LOCAL, valid, at(113)).unwrap();
    assert_eq!(take(), expected);
    let duplicate = enter(&mut host, digits, 114);
    assert!(matches!(
        host.immediate(LOCAL, duplicate, at(114)),
        Err(RuntimeError::Unavailable)
    ));
    assert_eq!(take(), 0);
    assert!(host.fixture_stop(115));
}

#[cfg(target_os = "linux")]
#[test]
fn account_withdrawal_discards_held_receiver_input_before_core_handoff() {
    check_receiver_input_after_account_change(false);
}

#[cfg(target_os = "linux")]
#[test]
fn completed_asl_policy_change_rejects_a_held_receiver_selection() {
    check_receiver_input_after_account_change(true);
}

#[cfg(target_os = "linux")]
fn check_receiver_input_after_account_change(deny_remote: bool) {
    use crate::management::native::AccountCredentials;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let directory = "[extnodes]\n4000 = radio@127.0.0.1:4572/4000,127.0.0.1\n";
    let initial = configuration(
        "usb",
        &[
            (
                Kind::Command,
                "",
                json!({"mappings":{"mute":{"command":"A","protected":false,"action":"rx_mute_toggle","target":"port"}}}),
            ),
            (
                Kind::Allstarlink,
                "",
                json!({"lookup_method":"file","directory_file_contents":directory}),
            ),
        ],
    );
    let mut host =
        Host::fixture_start(initial, media(), services(), Instant::now(), at(1)).unwrap();
    let id = LOCAL.parse().unwrap();
    let revision = host.runtime.revision();
    let generation = host.handoff_owner(LOCAL).unwrap();
    let press_mute = |host: &mut Host, time| {
        for (digit, now_ms) in [('A', time), ('#', time + 1)] {
            if let Some(outcome) = host
                .runtime
                .digit(LOCAL, DigitEvent::Digit { digit, now_ms })
            {
                host.immediate(LOCAL, LinkEffect::Digit(outcome), at(now_ms))
                    .unwrap();
            }
        }
    };
    let muted = |host: &mut Host| {
        host.runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    };
    for digit in "*44000".chars() {
        assert!(
            host.runtime
                .digit(LOCAL, DigitEvent::Digit { digit, now_ms: 9 })
                .is_none()
        );
    }
    let Some(outcome @ DigitOutcome::Mapped(_)) = host.runtime.digit(
        LOCAL,
        DigitEvent::Digit {
            digit: '#',
            now_ms: 9,
        },
    ) else {
        panic!("the completed remote command was not mapped");
    };
    host.immediate(LOCAL, LinkEffect::Digit(outcome), at(9))
        .unwrap();
    let [lookup]: [_; 1] = host.take_target_lookups().try_into().ok().unwrap();
    press_mute(&mut host, 10);
    assert!(!muted(&mut host));

    if deny_remote {
        let restricted = configuration(
            "usb",
            &[(
                Kind::Allstarlink,
                "",
                json!({
                    "lookup_method":"file", "directory_file_contents":directory, "deny_nodes":["4000"]
                }),
            )],
        );
        let ticket = host.stage_radio_plans(restricted.runtime()).unwrap();
        let attempt = ticket.attempt();
        host.asl
            .prepare(
                host.services,
                attempt,
                restricted.runtime(),
                &AccountCredentials::default(),
            )
            .unwrap();
        for phase in [asl::Phase::Apply, asl::Phase::Publish, asl::Phase::Finish] {
            assert_eq!(host.asl.step(host.services, attempt, phase), Ok(true));
        }
        host.asl.release(attempt).unwrap();
        assert_eq!(host.runtime.revision(), revision);
        assert_eq!(host.handoff_owner(LOCAL), Some(generation));
        assert!(!host.asl_account(id).unwrap().permits("4000"));

        lookup.resolve(host.services);
        host.poll_target_selections(at(13)).unwrap();
        assert!(!host.has_target_selections());
        assert!(!muted(&mut host));
        drop(ticket);
        assert!(host.fixture_stop(22));
        return;
    }

    let disabled = configuration("usb", &[(Kind::Allstarlink, "", json!({"enabled":false}))]);
    let domain = disabled.runtime();
    let ticket = host.stage_radio_plans(domain).unwrap();
    let attempt = ticket.attempt();
    host.prepare_core(&ticket, Arc::clone(domain), at(12))
        .unwrap();
    host.bind_core_credentials(&ticket, domain, AccountCredentials::default())
        .unwrap();
    host.verify_private_basis(&ticket).unwrap();
    assert_eq!(host.apply_private_accounts(attempt), Ok(true));
    assert_eq!(host.step_network_accounts(attempt, 1), Ok(true));
    assert_eq!(host.runtime.revision(), revision);
    assert_eq!(host.handoff_owner(LOCAL), Some(generation));
    assert!(host.asl_account(id).is_err());

    // The worker can finish its original file lookup while the physical station is unchanged.
    lookup.resolve(host.services);
    host.poll_target_selections(at(13)).unwrap();
    assert!(!host.has_target_selections());
    assert!(!muted(&mut host));
    assert!(matches!(
        host.command(LOCAL, operation(LinkAction::Command, "4000"), at(14)),
        Err(RuntimeError::Link(
            rpt_advanced_core::link::AdmissionError::Denied
        ))
    ));
    assert!(!host.has_target_selections());

    assert_eq!(host.step_network_accounts(attempt, 3), Ok(true));
    assert_eq!(host.restore_private_accounts(attempt), Ok(true));
    host.finish_private_accounts(attempt, None).unwrap();
    assert_eq!(host.step_network_accounts(attempt, 4), Ok(true));
    host.finish_asl_selection(attempt).unwrap();
    assert!(host.asl_account(id).is_ok());
    press_mute(&mut host, 20);
    assert!(muted(&mut host));
    assert!(host.fixture_stop(22));
}

#[cfg(target_os = "linux")]
#[test]
fn dropped_directory_lookup_replays_receiver_commands_at_their_original_times() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = command_host(json!({"inactivity_timeout_ms":10,"mappings":{
        "mute_rf":{"command":"A","protected":false,"action":"rx_mute_toggle","target":"port"},
        "dial":{"command":"B","action":"connect","protected":false}
    }}));
    assert!(matches!(
        host.command(LOCAL, operation(LinkAction::Command, "4000"), at(9)),
        Ok(LinkEffect::None)
    ));
    let lookups = host.take_target_lookups();
    assert_eq!(lookups.len(), 1);
    for (digit, now_ms) in [('A', 10), ('B', 20), ('6', 21), ('#', 22)] {
        assert!(
            host.runtime
                .digit(LOCAL, DigitEvent::Digit { digit, now_ms })
                .is_none()
        );
    }
    assert!(
        !host
            .runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    );

    // A worker that cannot start drops the transferred lookup without sending a route.
    drop(lookups);
    host.poll_target_selections(at(30)).unwrap();
    assert!(!host.has_target_selections());
    assert!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    );
    let mut queued = host.take_site_links();
    assert_eq!(queued.len(), 1);
    let (local, LinkEffect::Connect(dial)) = queued.pop().unwrap() else {
        panic!("expected a dial from the replayed B6#")
    };
    assert_eq!(local, LOCAL);
    assert_eq!(dial.remote(), "6");
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .cancel_connect(dial);
    assert!(host.fixture_stop(50));
}

#[test]
fn registered_delayed_transport_batch_expires_at_exact_digit_and_addressed_envelope_time() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for envelopes in [false, true] {
        let mut host = command_host(json!({"inactivity_timeout_ms":10,"mappings":{
            "mute_rf":{"command":"A","protected":false,"action":"rx_mute_toggle","target":"port"},
            "dial":{"command":"B","action":"connect","protected":false}
        }}));
        let (mut session, state) = attached_session(&mut host);
        for (time, digit, text) in [
            (10, b'A', b"D 1000 2000 1 A".as_slice()),
            (20, b'B', b"D 1000 2000 2 B"),
            (21, b'6', b"D 1000 2000 3 6"),
            (22, b'#', b"D 1000 2000 4 #"),
        ] {
            state.lock().unwrap().input.push_back(if envelopes {
                Input::Text(text)
            } else {
                Input::Digit(digit)
            });
            session.step(time).unwrap();
        }
        host.pump(at(200)).unwrap();
        assert!(
            host.runtime
                .node(LOCAL)
                .unwrap()
                .radio_receive_status()
                .muted,
            "envelopes={envelopes}"
        );
        let queued = host.take_site_links();
        assert!(
            matches!(queued.as_slice(),[(_,LinkEffect::Connect(d))] if d.remote()=="6"),
            "envelopes={envelopes}"
        );
        for (_, link) in queued {
            if let LinkEffect::Connect(d) = link {
                host.runtime.node(LOCAL).unwrap().links().cancel_connect(d);
            }
        }
        session.stop();
        assert!(host.fixture_stop(220));
    }
}

#[test]
fn registered_private_slot_binds_incoming_account_and_writes_only_it_in_asl_query() {
    const SLOT: &str = LOCAL;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = Host::fixture_start(
        stations(&[(SLOT, "1000", "usb", json!({"name":"North é"}))], &[]),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    assert_eq!(host.runtime.network_owner("0001000"), Some(SLOT));
    assert_eq!(host.runtime.network_owner(SLOT), None);
    assert_eq!(host.runtime.network_owner("North é"), None);
    let (unowned, _) = peer(48000);
    assert!(matches!(
        host.accept_verified_peer(SECOND_LOCAL, "2000", unowned, clock()),
        Err(RuntimeError::MissingNode)
    ));
    let (io, state) = peer(48000);
    // Source admission is covered by the registered ASL boundary fixture. This
    // unit control starts at its verified handoff and checks wire/slot separation.
    host.accept_verified_peer(SLOT, "2000", io, clock())
        .unwrap();
    state
        .lock()
        .unwrap()
        .input
        .extend([Input::Text(b"!NEWKEY!"), Input::RadioKey]);
    pump_until(&mut host, |_| {
        state
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text == b"K? * 1000 0 0")
    });
    assert!(host.peers.iter().all(|p| p.local == SLOT));
    assert!(
        state
            .lock()
            .unwrap()
            .texts
            .iter()
            .all(|t| !String::from_utf8_lossy(t).contains(SLOT))
    );
    host.detach(SLOT, "2000", 20);
    host.fixture_reload(
        station::prepare(
            &[(SLOT, "1000", json!({"name":"North é"}))],
            &[
                (
                    SLOT,
                    Kind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (SLOT, Kind::Radio, "", json!({"duplex_mode":"full"})),
            ],
        ),
        at(21),
    )
    .unwrap();
    assert_eq!(host.runtime.node_names(), [SLOT]);
    assert_eq!(host.runtime.network_owner("1000"), None);
    let (io, _) = peer(48000);
    assert!(matches!(
        host.incoming_peer(io, "127.0.0.1", at(21)),
        Err(RuntimeError::MissingNode)
    ));
    assert!(host.fixture_stop(30));
}

#[test]
fn registered_peer_hint_and_unkey_leave_nonradio_candidate_for_its_real_terminator_or_deadline() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = command_host(json!({"inactivity_timeout_ms":5000,"mappings":{
        "mute_rf":{"command":"A","protected":false,"action":"rx_mute_toggle","target":"port"}
    }}));
    let (mut session, state) = attached_session(&mut host);
    state.lock().unwrap().input.extend([
        Input::Text(b"!NEWKEY!"),
        Input::RadioKey,
        Input::Digit(b'A'),
    ]);
    for at in [8, 9, 10] {
        session.step(at).unwrap();
    }
    assert!(state.lock().unwrap().input.is_empty());
    host.pump(at(10)).unwrap();
    session.step(3010).unwrap();
    host.pump(at(3010)).unwrap();
    let muted = |host: &mut Host| {
        host.runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    };
    assert!(!muted(&mut host), "the session hint is advisory");
    state.lock().unwrap().input.push_back(Input::RadioUnkey);
    session.step(3011).unwrap();
    session.step(3011).unwrap(); // Flush the pending source unkey on the next I/O turn.
    host.pump(at(3011)).unwrap();
    assert!(
        !muted(&mut host),
        "peer unkey completes radio grammars only"
    );
    state.lock().unwrap().input.push_back(Input::Digit(b'#'));
    session.step(3012).unwrap();
    host.pump(at(3012)).unwrap();
    assert!(
        muted(&mut host),
        "the genuine terminator executes the candidate"
    );
    state.lock().unwrap().input.push_back(Input::Digit(b'A'));
    session.step(3020).unwrap();
    host.pump(at(8019)).unwrap();
    assert!(muted(&mut host));
    host.pump(at(8020)).unwrap();
    assert!(
        !muted(&mut host),
        "the configured inactivity deadline executes it"
    );
    session.stop();
    assert!(host.fixture_stop(8030));
}

#[test]
fn round2_retained_port_reload_preserves_start_and_recovery_but_revokes_command_work() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut defs = vec![
        (
            Kind::Macro,
            "boot",
            json!({"actions":[{"action":"connect","parameter":"2011"}]}),
        ),
        (
            Kind::Macro,
            "recover",
            json!({"actions":[{"action":"connect","parameter":"2012"}]}),
        ),
        (
            Kind::Macro,
            "end",
            json!({"actions":[{"action":"connect","parameter":"2013"}]}),
        ),
        (
            Kind::Macro,
            "wait",
            json!({"actions":[{"action":"pause","timing":{"duration_ms":300}},{"action":"connect","parameter":"2099"}]}),
        ),
        (
            Kind::Event,
            "start",
            json!({"start":{"at":"controller_start","macro":"boot"}}),
        ),
        (
            Kind::Event,
            "window",
            json!({"restart_recovery":true,"start":{"at":"every day at 23:55 in UTC","macro":"recover"},"end":{"at":"every day at 0:10 in UTC","macro":"end"}}),
        ),
    ];
    let mut host = Host::fixture_start(
        configuration("usb", &defs),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let port = LOCAL.parse::<ResourceId>().unwrap();
    let work = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
    let drain = |host: &mut Host, clock| {
        let mut dials = Vec::new();
        for _ in 0..8 {
            if let Some((LinkEffect::Connect(dial), receipt)) =
                host.runtime.advance_commands(LOCAL, clock).unwrap()
            {
                dials.push(dial.remote().to_owned());
                host.runtime
                    .node(LOCAL)
                    .unwrap()
                    .links()
                    .cancel_connect(dial);
                receipt.settle(true);
            }
        }
        dials
    };
    assert_eq!(drain(&mut host, clock()), ["2011", "2012"]);
    let call = rpt_advanced_core::command_language::prepare_runtime_action(
        &json!({"action":"call_macro","macro":"wait"}),
    )
    .unwrap();
    let (_, LinkEffect::CommandQueued(pending)) = host
        .runtime
        .management_action(port, "operator", &call, clock())
        .unwrap()
    else {
        panic!("waiting macro admission");
    };
    assert!(
        host.runtime
            .advance_commands(LOCAL, clock())
            .unwrap()
            .is_none()
    );
    assert_eq!(pending.outcome(), None);
    defs.push((
        Kind::TxSignaling,
        "",
        json!({"ptt":{"timing":{"hang_ms":12}}}),
    ));
    host.fixture_reload(configuration("usb", &defs), clock())
        .unwrap();
    assert!(!work.is_current());
    assert_eq!(pending.outcome(), Some(MacroOutcome::Cancelled));
    assert!(
        drain(&mut host, clock()).is_empty(),
        "no second startup or recovered window"
    );
    let end = RuntimeClock {
        now_ms: 600010,
        wall_seconds: 600,
        ..clock()
    };
    assert_eq!(drain(&mut host, end), ["2013"]);
    assert!(host.fixture_stop(601000));
}

#[test]
fn delayed_directory_selection_preserves_ingress_order_and_rejects_a_retired_connection() {
    assert_eq!(
        directory_selection_cases(&[DirectoryEnd::Complete, DirectoryEnd::ReplacePeer]),
        [true, true],
        "a blocked ASL command target must retain ordered symbols only for its current ingress"
    );
}

#[test]
fn stopping_during_command_target_lookup_cancels_selection_before_provider_retirement() {
    assert_eq!(directory_selection_cases(&[DirectoryEnd::Stop]), [true]);
}

#[test]
fn peer_macro_waits_for_directory_selection_and_replays_its_terminator() {
    assert_eq!(
        directory_selection_cases(&[DirectoryEnd::CompleteMacro]),
        [true]
    );
}

static END_AT_DIRECTORY_FINISH: Mutex<Option<rpt_advanced_core::link::PeerReply>> =
    Mutex::new(None);

pub(in crate::host) fn directory_finish_checkpoint(
    peers: &[PeerOwner],
    reply: Option<&rpt_advanced_core::link::PeerReply>,
) {
    let Some(reply) = reply else { return };
    if END_AT_DIRECTORY_FINISH
        .lock()
        .unwrap()
        .take_if(|wanted| wanted == reply)
        .is_some()
    {
        let peer = peers
            .iter()
            .find(|peer| peer.control.reply_target() == *reply)
            .expect("the selected caller still owns this connection");
        peer.control.stop();
    }
}

#[test]
fn peer_retirement_after_directory_proof_discards_buffered_digits() {
    assert_eq!(
        directory_selection_cases(&[DirectoryEnd::EndAtFinish]),
        [true]
    );
}

enum DirectoryEnd {
    EndAtFinish,
    Complete,
    CompleteMacro,
    ReplacePeer,
    Stop,
}

fn directory_selection_cases(cases: &[DirectoryEnd]) -> Vec<bool> {
    use crate::link::session::tests::State;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    };

    // Only this synthetic file lookup can block. The bound also detects an implementation
    // that holds the control owner while waiting for the file.
    static LOOKUP: Mutex<Option<(SyncSender<()>, Receiver<()>)>> = Mutex::new(None);
    static ANSWERED: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn record(
        _: *mut c_void,
        _: *const std::ffi::c_char,
        _: usize,
        remote: *const std::ffi::c_char,
        length: usize,
        sink: abi::rptadv_text_sink_v1,
        context: *mut c_void,
    ) -> i32 {
        if unsafe { std::slice::from_raw_parts(remote.cast::<u8>(), length) } != b"4000" {
            return -1;
        }
        let gate = LOOKUP.lock().unwrap().take();
        let Some((entered, release)) = gate else {
            return -1;
        };
        if entered.send(()).is_err() || release.recv_timeout(Duration::from_secs(4)).is_err() {
            return -1;
        }
        let Some(sink) = sink else {
            return -1;
        };
        let route = b"radio@127.0.0.1:4569/4000,127.0.0.1";
        unsafe {
            sink(context, route.as_ptr().cast(), route.len());
        }
        ANSWERED.store(true, Ordering::Release);
        0
    }
    fn wait(mut ready: impl FnMut() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(1);
        while !ready() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }
    fn input(peer: &Mutex<State>, symbols: &[u8]) {
        peer.lock()
            .unwrap()
            .input
            .extend(symbols.iter().copied().map(Input::Digit));
    }
    fn digits(peer: &Mutex<State>, target: &str) -> Vec<u8> {
        let prefix = format!("D {target} 1000 ");
        peer.lock()
            .unwrap()
            .texts
            .iter()
            .filter_map(|line| {
                line.strip_prefix(prefix.as_bytes())
                    .and_then(|body| body.last().copied())
            })
            .collect()
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut passed = Vec::new();
    for case in cases {
        let macro_selection = matches!(case, DirectoryEnd::CompleteMacro);
        let retire = matches!(case, DirectoryEnd::ReplacePeer);
        ANSWERED.store(false, Ordering::Release);
        let (signal, entered) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        *LOOKUP.lock().unwrap() = Some((signal, gate));
        let mut table = service_table();
        table.directory_record = Some(record);
        let config = configuration(
            "usb",
            &[
                (
                    Kind::Allstarlink,
                    "",
                    json!({"lookup_method":"file","directory_file":"fixture",
                "iax":{"registration_url":""},
                "static_nodes":{"6000":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1"}}}),
                ),
                (
                    Kind::Command,
                    "",
                    json!({"mappings":{
                        "route":{"command":"A","protected":false,"action":"call_macro","macro":"route-digit"},
                        "choose":{"command":"C","protected":false,"action":"select_command_target"},
                        "mute":{"command":"B","protected":false,"action":"rx_mute_toggle","target":"port"}
                    }}),
                ),
                (
                    Kind::Macro,
                    "route-digit",
                    json!({"actions":[
                        {"action":"select_command_target","parameter":"6000"},
                        {"action":"send_command_digit","parameter":"6000","digit":"3"},
                        {"action":"exit_command_mode"},
                        {"action":"select_command_target","parameter":"4000"},
                        {"action":"send_command_digit","parameter":"4000","digit":"7"}
                    ]}),
                ),
            ],
        );
        let engine = unsafe {
            crate::lifecycle::tests::fixture_engine(
                config,
                &table,
                crate::fixture::control_descriptor(),
            )
        }
        .unwrap();
        let (origin, observer) = engine
            .run(|host| {
                Ok((
                    attach(host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE),
                    attach(host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE),
                ))
            })
            .unwrap();
        // Verify the relay and the same source's static operation before the gated selection.
        input(&origin, b"C6000#1#");
        let static_control = wait(|| digits(&observer, "6000") == b"1");
        input(&origin, if macro_selection { b"A#" } else { b"C4000#56" });
        let started = entered.recv_timeout(Duration::from_secs(1)).is_ok();
        if matches!(case, DirectoryEnd::Stop) {
            let before = engine.fixture_pending_target_selection();
            let first = crate::lifecycle::rptadv_product_stop();
            let after = engine.fixture_pending_target_selection();
            let admission_closed = engine.run(|_| Ok(())).is_err();
            let _ = release.send(());
            let resolved = wait(|| ANSWERED.load(Ordering::Acquire));
            let stopped = crate::lifecycle::tests::fixture_stop();
            LOOKUP.lock().unwrap().take();
            assert!(
                static_control && started && resolved,
                "lookup did not span stop"
            );
            assert_eq!(first, -1, "the provider callback still owns its directory");
            assert_eq!((before, after), (Some(true), Some(false)));
            assert!(admission_closed);
            assert_eq!(stopped, 0);
            passed.push(digits(&observer, "4000").is_empty());
            continue;
        }
        let end_at_finish = matches!(case, DirectoryEnd::EndAtFinish);
        let held = if macro_selection || end_at_finish {
            // This later message proves control received the digits before the directory completes.
            const MARKER: &[u8] = b"M 2000 0 checking directory";
            if macro_selection {
                input(&origin, b"56#");
            }
            origin.lock().unwrap().input.push_back(Input::Text(MARKER));
            wait(|| {
                observer
                    .lock()
                    .unwrap()
                    .texts
                    .iter()
                    .any(|text| text == MARKER)
            }) && digits(&observer, "4000").is_empty()
                && digits(&observer, "6000")
                    == if macro_selection {
                        b"13".as_slice()
                    } else {
                        b"1".as_slice()
                    }
        } else {
            true
        };
        input(&observer, b"B#");
        let independent = wait(|| {
            engine
                .run(|host| {
                    Ok(host
                        .runtime
                        .node(LOCAL)
                        .unwrap()
                        .radio_receive_status()
                        .muted)
                })
                .unwrap()
        });
        let mut replacement = None;
        if retire {
            let clock = engine.clock();
            replacement = Some(
                engine
                    .run(move |host| {
                        let previous = host
                            .peers
                            .iter()
                            .find(|peer| peer.remote == "2000")
                            .unwrap()
                            .control
                            .reply_target();
                        // Deliberately retire the old peer instead of scheduling
                        // automatic recovery as for an unplanned transport loss.
                        let effect = host.runtime.command(
                            LOCAL,
                            operation(LinkAction::Disconnect, "2000"),
                            clock,
                            false,
                        )?;
                        host.immediate(LOCAL, effect, clock)?;
                        let next = attach(host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
                        let current = host
                            .peers
                            .iter()
                            .find(|peer| peer.remote == "2000")
                            .unwrap()
                            .control
                            .reply_target();
                        assert!(previous.ended() && previous != current);
                        Ok(next)
                    })
                    .unwrap(),
            );
        }
        let ending = end_at_finish.then(|| {
            let reply = engine
                .run(|host| {
                    Ok(host
                        .peers
                        .iter()
                        .find(|peer| peer.remote == "2000")
                        .unwrap()
                        .control
                        .reply_target())
                })
                .unwrap();
            assert!(!reply.ended());
            assert!(
                END_AT_DIRECTORY_FINISH
                    .lock()
                    .unwrap()
                    .replace(reply.clone())
                    .is_none()
            );
            reply
        });
        // Establish the successor's own target while the old lookup is still blocked.
        let replacement_selected = replacement.as_ref().is_none_or(|peer| {
            input(peer, b"C6000#8");
            wait(|| digits(&observer, "6000") == b"18")
        });
        let _ = release.send(());
        let resolved = started && wait(|| ANSWERED.load(Ordering::Acquire));
        // The callback may return before the worker posts its result. Once every
        // registered lookup job has finished, let the real owner consume that result.
        let drained = wait(|| crate::lifecycle::tests::fixture_jobs_finished(&engine));
        let now = engine.clock();
        engine.run(move |host| host.pump(now)).unwrap();
        let forwarded = if let Some(ending) = ending {
            assert!(
                ending.ended(),
                "the accepted proof reached the hangup checkpoint"
            );
            assert!(END_AT_DIRECTORY_FINISH.lock().unwrap().is_none());
            held && engine.fixture_pending_target_selection() == Some(false)
                && digits(&observer, "4000").is_empty()
        } else if let Some(replacement) = replacement {
            input(&replacement, b"9");
            wait(|| digits(&observer, "6000") == b"189") && digits(&observer, "4000").is_empty()
        } else if macro_selection {
            let resumed = wait(|| digits(&observer, "4000") == b"567");
            // The retained # returns this origin to its local collector for a new selection.
            input(&origin, b"C6000#8");
            held && resumed
                && wait(|| digits(&observer, "6000") == b"138")
                && digits(&observer, "4000") == b"567"
        } else {
            wait(|| digits(&observer, "4000") == b"56")
        };
        let stopped = crate::lifecycle::tests::fixture_stop() == 0;
        LOOKUP.lock().unwrap().take();
        eprintln!(
            "ASL_DIRECTORY_SELECTION retire={retire} static={static_control} started={started} independent={independent} replacement_selected={replacement_selected} answered={resolved} drained={drained} forwarded={forwarded} stopped={stopped}"
        );
        assert!(
            static_control && independent && replacement_selected && drained && stopped,
            "static selection, independent ingress, worker drain and shutdown are prerequisites"
        );
        passed.push(started && resolved && forwarded);
    }
    passed
}

#[cfg(target_os = "linux")]
#[test]
fn refused_receiver_link_dial_plays_one_local_terminal_notice() {
    use crate::{
        fixture,
        lifecycle::{
            SKIP_TICKER_THREAD, rptadv_product_descriptor_v1,
            tests::{fixture_engine_with_media, fixture_stop},
        },
        management::status::edges::Payload,
        media::text::tests::{SpeechFixture, prompt_preparer},
    };
    use std::sync::atomic::Ordering;

    const UNAVAILABLE: &str = "Requested operation is unavailable";
    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(fixture_stop(), 0);
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            fixture::PEER_DIAL_RESULT.store(0, Ordering::Release);
            let result = fixture_stop();
            if !std::thread::panicking() {
                assert_eq!(result, 0);
            }
        }
    }
    let _stop = Stop;
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let settings = configuration(
        "usb",
        &[
            (
                Kind::Command,
                "",
                json!({"mappings":{"dial":{"command":"A","action":"connect","protected":false}}}),
            ),
            (
                Kind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            ),
        ],
    );
    let speech = Arc::new(SpeechFixture::with_fragment_samples(|text| {
        if text == UNAVAILABLE { 0.75 } else { 0.0 }
    }));
    // SAFETY: the fixture's control and host descriptors outlive the selected Product.
    let engine = unsafe {
        fixture_engine_with_media(
            settings,
            Box::leak(Box::new(service_table())),
            fixture::control_descriptor(),
            None,
            None,
            Some(prompt_preparer(Arc::clone(&speech))),
        )
    }
    .unwrap();
    engine
        .run(|host| {
            assert!(host.leases[0].1.lock().unwrap().quiesce());
            Ok(())
        })
        .unwrap();

    // The ordinary ASL static route for 2000 reaches the fixture provider, which refuses once.
    fixture::PEER_DIAL_RESULT.store(1, Ordering::Release);
    let digit = unsafe { &*rptadv_product_descriptor_v1() }.digit.unwrap();
    for &symbol in b"A2000#" {
        let mut completed = 0;
        let status = unsafe { digit(LOCAL.as_ptr().cast(), LOCAL.len(), symbol, &mut completed) };
        assert_eq!(status, if symbol == b'#' { -1 } else { 0 });
    }
    assert_eq!(fixture::PEER_DIAL_RESULT.load(Ordering::Acquire), 0);
    let (heard, starts) = engine
        .run(|host| {
            assert!(host.peers.is_empty() && host.pending_link_dials.is_empty());
            let lease = Arc::clone(&host.leases[0].1);
            let mut owners = lease.lock().unwrap().owners.take().unwrap();
            let heard = render_queued_telemetry(host, &mut owners);
            lease.lock().unwrap().owners = Some(owners);
            let (lost, edges) = host.status_edges.drain();
            assert!(!lost);
            let starts: Vec<_> = edges
                .into_iter()
                .filter_map(|edge| match edge.payload {
                    Payload::Telemetry {
                        kind: "telemetry.started",
                        value: Some(value),
                        ..
                    } if value["category"] == "message" => Some((edge.port, value)),
                    _ => None,
                })
                .collect();
            Ok((heard, starts))
        })
        .unwrap();
    assert!(heard);
    let [(port, notice)] = starts.as_slice() else {
        panic!("expected one RF dial response: {starts:?}");
    };
    assert_eq!(port.to_string(), LOCAL);
    assert_eq!(notice["audience"], "local");
    assert_eq!(notice["display_text"], UNAVAILABLE);
    assert!(
        speech
            .opened
            .lock()
            .unwrap()
            .iter()
            .any(|text| text == UNAVAILABLE)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn receiver_mapped_disconnect_retires_only_the_selected_local_fixture_link() {
    use rpt_advanced_core::{
        config::resources::candidate::ResourceScope, management::routes::Target,
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let port: ResourceId = LOCAL.parse().unwrap();
    let owners = std::collections::BTreeMap::from([(port, host.handoff_owner(LOCAL).unwrap())]);
    let removed = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let retained = attach(&mut host, "4000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let reply = |host: &Host, remote: &str| {
        host.peers
            .iter()
            .find(|peer| peer.remote == remote)
            .unwrap()
            .control
            .reply_target()
    };
    let removed_reply = reply(&host, "2000");
    let retained_reply = reply(&host, "4000");
    assert!(!removed_reply.ended() && !retained_reply.ended());

    // The default receiver mapping for a single ordinary link disconnect is
    // not a protected command. Use the actual collector and mapped host route.
    let mut outcome = None;
    for digit in "*12000#".chars() {
        outcome = host
            .runtime
            .digit(LOCAL, DigitEvent::Digit { digit, now_ms: 10 });
    }
    let Some(DigitOutcome::Mapped(input)) = outcome else {
        panic!("expected the receiver's mapped link disconnect");
    };
    assert!(matches!(
        host.mapped_effect(LOCAL, input, at(10)).unwrap(),
        LinkEffect::None
    ));
    assert_eq!(host.peers.len(), 1);
    assert_eq!(host.peers[0].remote, "4000");
    assert!(removed_reply.ended());
    assert!(!retained_reply.ended());
    let domain = host.live_domain(&owners, at(10)).unwrap();
    assert_eq!(domain.ports[&port].peers.len(), 1);
    let fields = domain.fixture_status_fields(ResourceScope::Port(port), None, Target::Metadata);
    assert_eq!(
        fields["last_disconnect"],
        json!({"selected_count":1,"removed_count":1,"peer_nodes":["2000"]})
    );
    assert!(host.fixture_stop(20));
    assert!(retained_reply.ended());
    assert_eq!(removed.lock().unwrap().drops, 1);
    assert_eq!(retained.lock().unwrap().drops, 1);
}
