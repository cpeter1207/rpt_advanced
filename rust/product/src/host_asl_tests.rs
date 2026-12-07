use super::*;
use crate::{
    host::PeerOwner,
    link::session::{
        PeerSession,
        tests::{State, peer_with_async},
    },
};
use rpt_advanced_core::{audio::LinkAudioQueue, config::LinkLookupMethod, link::Mode};

#[test]
fn managed_asl_callbacks_require_the_exact_published_account_identity() {
    use abi::rptadv_asl_identity_v1 as Identity;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = crate::host::tests::host();
    let account = host.asl.observations().next().unwrap();
    let identity = account.identity();
    let station = account.station;
    let mut other_station = identity.station_uuid;
    other_station[0] ^= 1;
    let mut other_account = identity.account_uuid;
    other_account[0] ^= 1;
    for (field, other) in [
        (
            "station",
            Identity {
                station_uuid: other_station,
                ..identity
            },
        ),
        (
            "account",
            Identity {
                account_uuid: other_account,
                ..identity
            },
        ),
        (
            "generation",
            Identity {
                generation: identity.generation + 1,
                ..identity
            },
        ),
        (
            "wire number",
            Identity {
                wire: identity.wire + 1,
                ..identity
            },
        ),
        (
            "port",
            Identity {
                udp_port: identity.udp_port + 1,
                ..identity
            },
        ),
        (
            "reserved bits",
            Identity {
                reserved: 1,
                ..identity
            },
        ),
    ] {
        assert!(
            matches!(host.asl_identity(&other), Err(RuntimeError::Rejected)),
            "mismatched {field} must not select the account"
        );
    }
    assert_eq!(host.asl_identity(&identity).unwrap().station, station);
    assert!(host.fixture_stop(20));
}

// Model the checked native FINISH rule for a retained authority. It can see
// retirement only once the exact real media registration receives stop.
unsafe extern "C" fn prepare(
    _: *mut c_void,
    _: u64,
    _: u64,
    _: *const abi::rptadv_asl_account_v2,
    _: usize,
    _: *const abi::rptadv_asl_admission_v1,
    _: *mut *mut c_void,
) -> i32 {
    -1
}
unsafe extern "C" fn step(_: *mut c_void, token: *mut c_void, phase: u32) -> i32 {
    if phase != 4 {
        return -1;
    }
    let peer = unsafe { &*token.cast::<std::sync::Mutex<State>>() }
        .lock()
        .unwrap();
    i32::from(peer.async_stops != 0 && peer.drops == 0)
}
unsafe extern "C" fn observe(
    _: *mut c_void,
    _: *const abi::rptadv_asl_identity_v1,
    _: *mut u32,
) -> i32 {
    -1
}
unsafe extern "C" fn originate(
    _: *mut c_void,
    _: *const abi::rptadv_asl_identity_v1,
    _: abi::rptadv_peer_bytes_v1,
    _: abi::rptadv_peer_bytes_v1,
    _: usize,
    _: abi::rptadv_current_v1,
    _: *mut c_void,
    _: *mut *mut c_void,
) -> i32 {
    -1
}

#[test]
fn product_finishes_acl_withdrawal_after_the_rejected_peer_detaches() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let native = rpt_advanced_standalone::host_services::HostServicesOwner::new(None).unwrap();
    let provider = abi::rptadv_asl_provider_v2 {
        struct_size: size_of::<abi::rptadv_asl_provider_v2>() as u32,
        abi_version: 2,
        media_kind: 1,
        reserved: 0,
        prepare: Some(prepare),
        step: Some(step),
        observe: Some(observe),
        originate: Some(originate),
        prepare_with_codecs: None,
        peer_codec: None,
    };
    // The independently bound frontend and product both use the same checked C header.
    let mut table = unsafe {
        ptr::from_ref(native.descriptor())
            .cast::<abi::rptadv_host_services_v11>()
            .read()
    };
    table.asl_provider = &provider;
    // The staged token borrows a peer state, which must outlive Host shutdown.
    let mut peer_states = Vec::new();
    let mut host = crate::host::tests::host();
    let services = host.services;
    host.services = unsafe { HostServices::open(&table) }.unwrap();

    let station: ResourceId = "01010101-0101-4101-8101-010101010101".parse().unwrap();
    let account: ResourceId = "02020202-0202-4202-8202-020202020202".parse().unwrap();
    let attempt = NonZeroU64::new(2).unwrap();
    let wire = NonZeroU64::new(716701).unwrap();
    let allowed = "716798";
    let denied = "716799";
    for remote in [allowed, denied] {
        let (io, state) = peer_with_async(8000, true);
        state.lock().unwrap().no_async_thread = true;
        let (_, ring) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
        let (session, control) =
            PeerSession::prepare(io, ring, &station.to_string(), remote, true).unwrap();
        assert!(host.peer_io.attach(session).is_ok());
        host.peers.push(PeerOwner {
            superseded: false,
            local: station.to_string(),
            remote: remote.into(),
            mode: Mode::TRANSCEIVE,
            group: None,
            announced: false,
            control,
        });
        peer_states.push(state);
    }
    let old = Account {
        station,
        account,
        generation: NonZeroU64::MIN,
        wire,
        settings: AllStarLinkProfileSettings {
            node_number: Some(wire),
            callsign: String::new(),
            allow_nodes: vec![],
            deny_nodes: vec![],
            static_nodes: Default::default(),
            directory_file: String::new(),
            directory_file_contents: None,
            codecs: rpt_advanced_core::config::resources::profiles::DEFAULT_ALLSTARLINK_CODECS
                .into_iter()
                .map(str::to_owned)
                .collect(),
            lookup_method: LinkLookupMethod::File,
            registration_url: None,
            registration_interval_s: 60,
            local_port: 4569,
            status_post_url: None,
            status_post_interval_s: 60,
        },
        directory: Arc::new(ManagedDirectory {
            station: *station.uuid().as_bytes(),
            account: *account.uuid().as_bytes(),
            generation: NonZeroU64::MIN,
            method: 2,
            external: String::new(),
            external_contents: None,
            registered: Default::default(),
        }),
        jitter_authored: false,
        jitter: JitterTiming {
            minimum_ms: 20,
            initial_ms: 40,
            maximum_ms: 100,
        },
        version: None,
    };
    let mut next = old.clone();
    next.directory = Arc::new((*old.directory).clone());
    next.settings.deny_nodes.push(denied.into());
    host.asl.active.insert(station, old);
    host.asl.staged = Some(Stage {
        attempt,
        next: Selection::from([(station, next)]),
        affected: BTreeSet::from([station]),
        token: Some(NonNull::from(peer_states[1].as_ref()).cast()),
        started: true,
        applied: true,
        published: true,
        reversed: false,
        irreversible: false,
        finished: false,
    });
    host.begin_account_release(attempt).unwrap();
    let ready = host.step_asl(attempt, 4).unwrap();
    if !ready {
        // Ordinary product pump performs this same off-callback reap between visits.
        host.peer_io.reap();
        assert!(host.step_asl(attempt, 4).unwrap());
    }
    let counts = peer_states
        .iter()
        .map(|state| {
            let peer = state.lock().unwrap();
            (peer.async_stops, peer.async_detaches, peer.drops)
        })
        .collect::<Vec<_>>();
    host.services = services;
    host.asl = Participant::default();
    assert!(host.fixture_stop(20));
    assert_eq!(
        counts,
        [(0, 0, 0), (1, 1, 1)],
        "FINISH acknowledged before selective detach and destruction"
    );
}

#[test]
fn configured_asl_reloads_distinguish_native_and_directory_changes() {
    use crate::fixture::station::{self, LOCAL, SITE};
    use rpt_advanced_core::config::resources::candidate::{ResourceKind as Kind, ResourceScope};
    use rpt_advanced_core::runtime::RuntimeClock;
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = crate::host::tests::host();
    let services = host.services;
    let local = LOCAL.parse().unwrap();
    let mut settings = json!({
        "credential_version": "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
        "site": {"iax":{"codecs":["ulaw","alaw"]}},
        "port": {
            "node_number": 1000,
            "lookup_method": "file",
            "status_post": {"url":""},
            "deny_nodes": [],
            "directory_file": "fixture-directory-a",
            "directory_file_contents": "[extnodes]\n2001 = radio@127.0.0.1:4572/2001,127.0.0.1\n",
            "iax": {
                "registration_url": "https://127.0.0.1/registrar-a",
                "timing": {"registration_interval_s":60}
            },
            "static_nodes": {
                "2000":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1","codecs":["ulaw"]}
            }
        }
    });
    let epoch = host.epoch;
    let clock = || RuntimeClock {
        now_ms: 10 + u64::try_from(epoch.elapsed().as_millis()).unwrap(),
        ..crate::host::tests::clock()
    };
    let mut reload = |label: &str, settings: &Value| {
        // A confirmed reload can still have a retiring media dispatcher.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let now = clock();
            host.pump(now).unwrap();
            let statuses = host.runtime.status(now.now_ms);
            if let [(_, status)] = statuses.as_slice()
                && status.active.is_some()
                && status.retiring.is_none()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{label}: previous station generation did not settle"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let configuration = station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[
                (
                    LOCAL,
                    Kind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (LOCAL, Kind::Radio, "", json!({"duplex_mode":"full"})),
                (LOCAL, Kind::Allstarlink, "", settings["port"].clone()),
                (SITE, Kind::Allstarlink, "", settings["site"].clone()),
            ],
        );
        let owner = configuration
            .runtime()
            .registry
            .binding(ResourceScope::Port(local), Kind::Allstarlink)
            .unwrap()
            .id;
        let credential = settings["credential_version"].as_str().unwrap();
        let version = credential.parse().unwrap();
        let credentials = AccountCredentials::fixture(&[(
            owner,
            CredentialSlot::AllStarLink,
            version,
            credential.as_bytes(),
        )]);
        host.fixture_reload_with_credentials(configuration, clock(), None, credentials)
            .unwrap_or_else(|error| panic!("{label}: ASL reload failed: {error:?}"));
        let selected = host.asl_account(local).unwrap();
        assert_eq!(selected.version, Some(version));
        (host.asl.basis, selected)
    };

    let (basis, initial) = reload("initial registrar", &settings);
    let initial_identity = initial.identity();
    let initial_route = initial.directory.resolve(services, "2000", None).unwrap();
    let (mut previous_basis, mut selected) = reload("unchanged registrar", &settings);
    assert_eq!(
        previous_basis, basis,
        "unchanged registration retains its receipt"
    );
    assert!(Arc::ptr_eq(&initial.directory, &selected.directory));

    let mut edit = |field: &str, value, directory_replaced| {
        *settings.pointer_mut(field).unwrap() = value;
        let (basis, next) = reload(field, &settings);
        assert!(
            basis > previous_basis,
            "{field} must publish a new native receipt"
        );
        assert_eq!(
            !Arc::ptr_eq(&next.directory, &selected.directory),
            directory_replaced,
            "{field} directory replacement",
        );
        assert!(
            next.matches(&initial_identity),
            "{field} must retain the account owner"
        );
        (previous_basis, selected) = (basis, next);
    };
    for (field, value) in [
        ("/port/iax/timing/registration_interval_s", json!(90)),
        (
            "/port/iax/registration_url",
            json!("https://127.0.0.1/registrar-b"),
        ),
        (
            "/credential_version",
            json!("eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee"),
        ),
        ("/site/iax/codecs", json!(["alaw", "ulaw"])),
        ("/port/static_nodes/2000/codecs", json!(["alaw"])),
    ] {
        edit(field, value, false);
    }
    for (field, value) in [
        ("/port/directory_file", json!("fixture-directory-b")),
        (
            "/port/directory_file_contents",
            json!("[extnodes]\n2001 = radio@127.0.0.1:4573/2001,127.0.0.1\n"),
        ),
        ("/port/deny_nodes", json!(["3000"])),
        ("/port/static_nodes/2000/port", json!(4571)),
        (
            "/port/static_nodes",
            json!({
                "2000":{"host":"127.0.0.1","port":4571,"source":"127.0.0.1","codecs":["alaw"]},
                "3001":{"host":"127.0.0.1","port":4574,"source":"127.0.0.1"}
            }),
        ),
    ] {
        edit(field, value, true);
    }

    assert!(
        initial_route
            .destination(&selected.directory, "2000", None)
            .is_none()
    );
    for (remote, destination) in [
        ("2000", "radio@127.0.0.1:4571/2000"),
        ("2001", "radio@127.0.0.1:4573/2001"),
    ] {
        let route = selected.directory.resolve(services, remote, None).unwrap();
        assert_eq!(
            route.destination(&selected.directory, remote, None),
            Some(destination)
        );
    }
    assert!(host.fixture_stop(clock().now_ms));
}
