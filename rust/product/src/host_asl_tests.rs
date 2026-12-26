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

// The stage waits once on Apply and must drain the denied peer before Finish.
struct WithdrawalFixture {
    defer_apply: std::sync::atomic::AtomicBool,
    denied_peer: Arc<std::sync::Mutex<State>>,
}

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
    use std::sync::atomic::Ordering;

    // SAFETY: the staged transaction borrows the fixture through release.
    let trace = unsafe { &*token.cast::<WithdrawalFixture>() };
    match phase {
        1 => i32::from(trace.defer_apply.swap(false, Ordering::AcqRel)),
        2 => 0,
        4 => {
            let peer = trace.denied_peer.lock().unwrap();
            i32::from(peer.async_stops != 0 && peer.drops == 0)
        }
        _ => -1,
    }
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    unsafe extern "C" fn wake(context: *mut c_void, _: *mut c_void) {
        // SAFETY: the peer registration retains this fixture counter until quiescence.
        unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
    }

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
        peer_radio_ingress: None,
    };
    // The independently bound frontend and product both use the same checked C header.
    let mut table = unsafe {
        ptr::from_ref(native.descriptor())
            .cast::<abi::rptadv_host_services_v11>()
            .read()
    };
    table.asl_provider = &provider;
    // The wake and transaction contexts outlive Host shutdown.
    let trace;
    let wakes: [AtomicUsize; 3] = std::array::from_fn(|_| AtomicUsize::new(0));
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
    let other: ResourceId = "03030303-0303-4303-8303-030303030303".parse().unwrap();
    let peers = [(station, allowed), (station, denied), (other, "716797")];
    for ((local, remote), wakes) in peers.into_iter().zip(&wakes) {
        let (io, state) = peer_with_async(8000, true);
        state.lock().unwrap().no_async_thread = true;
        let (_, ring) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
        let (session, control) =
            PeerSession::prepare(io, ring, &local.to_string(), remote, true).unwrap();
        assert!(host.peer_io.attach(session).is_ok());
        // SAFETY: these mock registrations have no native wake. The counter
        // stays live until the registration has been stopped and detached.
        unsafe {
            control.wake().attach(
                wake,
                ptr::from_ref(wakes).cast_mut().cast(),
                ptr::null_mut(),
            );
        }
        host.peers.push(PeerOwner {
            superseded: false,
            local: local.to_string(),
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
    let other_account: ResourceId = "04040404-0404-4404-8404-040404040404".parse().unwrap();
    let other_wire = NonZeroU64::new(716702).unwrap();
    let unaffected = Account {
        station: other,
        account: other_account,
        wire: other_wire,
        settings: AllStarLinkProfileSettings {
            node_number: Some(other_wire),
            ..old.settings.clone()
        },
        directory: Arc::new(ManagedDirectory {
            station: *other.uuid().as_bytes(),
            account: *other_account.uuid().as_bytes(),
            ..(*old.directory).clone()
        }),
        ..old.clone()
    };
    let unaffected_identity = unaffected.identity();
    host.asl.active.insert(station, old);
    host.asl.active.insert(other, unaffected.clone());
    trace = WithdrawalFixture {
        defer_apply: AtomicBool::new(true),
        denied_peer: Arc::clone(&peer_states[1]),
    };
    host.asl.staged = Some(Stage {
        attempt,
        next: Selection::from([(station, next), (other, unaffected)]),
        affected: BTreeSet::from([station]),
        token: Some(NonNull::from(&trace).cast()),
        started: false,
        applied: false,
        published: false,
        reversed: false,
        irreversible: false,
        finished: false,
    });
    assert_eq!(host.step_asl(attempt, 1), Ok(false));
    assert_eq!(
        wakes.each_ref().map(|count| count.load(Ordering::Relaxed)),
        [1, 1, 0]
    );
    assert_eq!(host.step_asl(attempt, 1), Ok(true));
    assert_eq!(host.step_asl(attempt, 2), Ok(true));
    host.begin_account_release(attempt).unwrap();
    let ready = host.step_asl(attempt, 4).unwrap();
    if !ready {
        // Ordinary product pump performs this same off-callback reap between visits.
        host.peer_io.reap();
        assert!(host.step_asl(attempt, 4).unwrap());
    }
    host.asl.release(attempt).unwrap();
    assert!(
        host.asl_account(other)
            .unwrap()
            .matches(&unaffected_identity)
    );
    assert!(!host.peers[2].control.ended());
    assert_eq!(wakes[2].load(Ordering::Relaxed), 0);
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
        [(0, 0, 0), (1, 1, 1), (0, 0, 0)],
        "FINISH acknowledged before selective detach and destruction"
    );
}

#[test]
fn prepared_asl_codec_policies_publish_default_and_authored_peer_order() {
    use crate::fixture::station::{self, LOCAL, SITE};
    use rpt_advanced_core::config::resources::candidate::ResourceKind as Kind;
    use serde_json::json;
    use std::sync::Mutex;

    type Policies = Mutex<Vec<(u64, Vec<u8>, Vec<u8>)>>;
    unsafe extern "C" fn prepare_with_codecs(
        context: *mut c_void,
        basis: u64,
        attempt: u64,
        accounts: *const abi::rptadv_asl_account_v2,
        count: usize,
        admission: *const abi::rptadv_asl_admission_v1,
        policies: *const abi::rptadv_asl_codec_policy_v1,
        policy_count: usize,
        token: *mut *mut c_void,
    ) -> i32 {
        // SAFETY: prepare borrows Product's complete policy slice and spans for this call.
        let policies = unsafe { std::slice::from_raw_parts(policies, policy_count) };
        let copy = |bytes: abi::rptadv_peer_bytes_v1| {
            unsafe { std::slice::from_raw_parts(bytes.data, bytes.length) }.to_vec()
        };
        // SAFETY: the typed recording context remains live throughout the test.
        let trace = unsafe { &*context.cast::<Policies>() };
        trace
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .extend(
                policies
                    .iter()
                    .map(|row| (row.local_node, copy(row.remote), copy(row.codecs))),
            );
        // SAFETY: forward the original owned transaction output and borrowed account inputs.
        unsafe {
            crate::fixture::asl::PROVIDER.prepare.unwrap()(
                context, basis, attempt, accounts, count, admission, token,
            )
        }
    }

    let trace = Policies::default();
    let provider = abi::rptadv_asl_provider_v2 {
        prepare_with_codecs: Some(prepare_with_codecs),
        ..crate::fixture::asl::PROVIDER
    };
    let mut table = crate::link::session::tests::peer_table(true, true, true);
    table.context = ptr::from_ref(&trace).cast_mut().cast();
    table.asl_provider = &provider;
    // SAFETY: the table, provider and trace outlive every participant call.
    let services = unsafe { HostServices::open(&table) }.unwrap();
    let candidate = station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (
                LOCAL,
                Kind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                SITE,
                Kind::Allstarlink,
                "",
                json!({"iax":{"codecs":["ulaw","alaw"]}}),
            ),
            (
                LOCAL,
                Kind::Allstarlink,
                "",
                json!({
                    "enabled":true,"node_number":1000,"lookup_method":"file",
                    "static_nodes":{
                        "2000":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1","codecs":["alaw","ulaw"]},
                        "2001":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1"}
                    }
                }),
            ),
        ],
    );

    let mut participant = Participant::default();
    let attempt = NonZeroU64::MIN;
    participant
        .prepare(
            services,
            attempt,
            candidate.runtime(),
            &AccountCredentials::default(),
        )
        .unwrap();
    assert!(participant.dormant(attempt));
    assert!(participant.observations().next().is_none());
    for phase in [Phase::Apply, Phase::Publish, Phase::Finish] {
        assert_eq!(participant.step(services, attempt, phase), Ok(true));
    }
    participant.release(attempt).unwrap();
    let selected = participant.observations().next().unwrap();
    let inherited = selected.directory.resolve(services, "2001", None).unwrap();
    assert_eq!(
        inherited.destination(&selected.directory, "2001", None),
        Some("radio@127.0.0.1:4569/2001")
    );
    assert!(!participant.stop(services).unwrap());
    assert!(participant.stop(services).unwrap());

    assert_eq!(
        *trace.lock().unwrap(),
        [
            (1000, Vec::new(), b"ulaw,alaw".to_vec()),
            (1000, b"2000".to_vec(), b"alaw,ulaw".to_vec()),
        ]
    );
}

#[test]
fn stopping_an_unpublished_asl_profile_waits_for_native_reverse() {
    use crate::fixture::station::{self, LOCAL};
    use rpt_advanced_core::config::resources::candidate::ResourceKind as Kind;
    use serde_json::json;
    use std::{collections::VecDeque, sync::Mutex};

    #[derive(Default)]
    struct Trace {
        phases: Vec<u32>,
        prepares: Vec<(u64, u64, usize)>,
        decline_withdrawal: bool,
        decline_apply: bool,
        defer: VecDeque<u32>,
    }
    type Phases = Mutex<Trace>;
    unsafe extern "C" fn prepare_account_set(
        context: *mut c_void,
        basis: u64,
        attempt: u64,
        accounts: *const abi::rptadv_asl_account_v2,
        count: usize,
        admission: *const abi::rptadv_asl_admission_v1,
        token: *mut *mut c_void,
    ) -> i32 {
        // SAFETY: the fixture context lives through every reservation and step.
        let trace = unsafe { &*context.cast::<Phases>() };
        {
            let mut trace = trace.lock().unwrap_or_else(|error| error.into_inner());
            trace.prepares.push((basis, attempt, count));
            if count == 0 && std::mem::take(&mut trace.decline_withdrawal) {
                return -1;
            }
        }
        // SAFETY: forward the exact provider arguments to the ordinary reservation.
        unsafe {
            crate::fixture::asl::PROVIDER.prepare.unwrap()(
                context, basis, attempt, accounts, count, admission, token,
            )
        }
    }
    unsafe extern "C" fn step_with_pending_receipt(
        context: *mut c_void,
        token: *mut c_void,
        phase: u32,
    ) -> i32 {
        // SAFETY: the trace outlives all calls made through this test table.
        let phases = unsafe { &*context.cast::<Phases>() };
        let mut trace = phases.lock().unwrap_or_else(|error| error.into_inner());
        if phase == 1 && std::mem::take(&mut trace.decline_apply) {
            trace.phases.push(phase);
            return -1;
        }
        let scripted_defer = trace.defer.front() == Some(&phase);
        if scripted_defer {
            trace.defer.pop_front();
        }
        let defer = scripted_defer || (phase == 3 && !trace.phases.contains(&phase));
        trace.phases.push(phase);
        if defer {
            return 1;
        }
        // SAFETY: a pending step leaves the original fixture's token with Product.
        unsafe { crate::fixture::asl::PROVIDER.step.unwrap()(context, token, phase) }
    }

    let phases = Phases::default();
    let provider = abi::rptadv_asl_provider_v2 {
        prepare: Some(prepare_account_set),
        step: Some(step_with_pending_receipt),
        ..crate::fixture::asl::PROVIDER
    };
    let mut table = crate::link::session::tests::peer_table(true, true, true);
    table.context = ptr::from_ref(&phases).cast_mut().cast();
    table.asl_provider = &provider;
    // SAFETY: the provider and its context outlive the complete withdrawal.
    let services = unsafe { HostServices::open(&table) }.unwrap();
    let config = station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (
                LOCAL,
                Kind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                LOCAL,
                Kind::Allstarlink,
                "",
                json!({
                    "enabled":true,"node_number":1000,"lookup_method":"file",
                    "static_nodes":{"2000":{"host":"127.0.0.1","port":4571,"source":"127.0.0.1"}}
                }),
            ),
        ],
    );
    let credentials = AccountCredentials::default();
    let mut participant = Participant::default();
    let first = NonZeroU64::MIN;
    let successor = NonZeroU64::new(2).unwrap();
    participant
        .prepare(services, first, config.runtime(), &credentials)
        .unwrap();
    assert_eq!(participant.step(services, first, Phase::Apply), Ok(true));
    assert_eq!(participant.stop(services), Ok(false));
    assert!(participant.observations().next().is_none());
    assert_eq!(
        participant.prepare(services, successor, config.runtime(), &credentials),
        Err(RuntimeError::Busy)
    );
    assert_eq!(participant.stop(services), Ok(true));
    assert_eq!(phases.lock().unwrap().phases, [1, 3, 3, 4]);
    assert!(participant.observations().next().is_none());

    participant
        .prepare(services, successor, config.runtime(), &credentials)
        .unwrap();
    phases.lock().unwrap().decline_apply = true;
    assert_eq!(
        participant.step(services, successor, Phase::Apply),
        Err(RuntimeError::Device)
    );
    assert!(participant.observations().next().is_none());
    assert_eq!(participant.release(successor), Err(RuntimeError::Rejected));
    // The second Publish acknowledges the same reservation without another native call.
    for phase in [Phase::Apply, Phase::Publish, Phase::Publish, Phase::Finish] {
        assert_eq!(participant.step(services, successor, phase), Ok(true));
    }
    // Retrying the completion receipt is safe. Reversal still requires native ownership.
    assert_eq!(
        participant.step(services, successor, Phase::Finish),
        Ok(true)
    );
    assert_eq!(
        participant.step(services, successor, Phase::Reverse),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(phases.lock().unwrap().phases, [1, 3, 3, 4, 1, 1, 2, 4]);
    participant.release(successor).unwrap();
    let current = participant.observations().next().unwrap();
    assert_eq!(current.generation, successor);
    let route = current.directory.resolve(services, "2000", None).unwrap();
    assert_eq!(
        route.destination(&current.directory, "2000", None),
        Some("radio@127.0.0.1:4571/2000")
    );
    {
        let mut trace = phases.lock().unwrap();
        trace.phases.clear();
        trace.decline_withdrawal = true;
        trace.defer = [1, 2, 4].into();
    }
    assert_eq!(participant.stop(services), Err(RuntimeError::Device));
    let retained = participant.observations().next().unwrap();
    assert_eq!(retained.generation, successor);
    assert_eq!(
        retained
            .directory
            .resolve(services, "2000", None)
            .unwrap()
            .destination(&retained.directory, "2000", None),
        Some("radio@127.0.0.1:4571/2000")
    );
    assert!(phases.lock().unwrap().phases.is_empty());

    assert_eq!(participant.stop(services), Ok(false));
    assert!(phases.lock().unwrap().phases.is_empty());
    for expected in [&[1][..], &[1, 1, 2], &[1, 1, 2, 2, 4]] {
        assert_eq!(participant.stop(services), Ok(false));
        assert_eq!(phases.lock().unwrap().phases.as_slice(), expected);
        assert_eq!(
            participant.observations().next().unwrap().generation,
            successor
        );
    }
    assert_eq!(participant.stop(services), Ok(true));
    assert_eq!(phases.lock().unwrap().phases, [1, 1, 2, 2, 4, 4]);
    assert!(participant.observations().next().is_none());
    // A reversed reservation stays on its predecessor's basis. The next withdrawal
    // and its retry both reference the account configuration that finished publishing.
    assert_eq!(
        phases.lock().unwrap().prepares,
        [(0, 1, 1), (0, 2, 1), (2, 3, 0), (2, 3, 0)]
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
            "allow_nodes": [],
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
        ("/port/allow_nodes", json!(["2000", "2001", "3001"])),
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
    // Changing only playout timing replaces the media admission but retains the directory proof.
    let route = selected.directory.resolve(services, "2000", None).unwrap();
    settings["port"]["jitter"] = json!({
        "timing":{"minimum_ms":20,"initial_ms":70,"maximum_ms":200}
    });
    let (new_basis, retimed) = reload("jitter only", &settings);
    assert!(new_basis > previous_basis);
    assert!(retimed.jitter_authored);
    assert_eq!(retimed.jitter.initial_ms, 70);
    assert_ne!(retimed.jitter, selected.jitter);
    assert!(retimed.matches(&initial_identity));
    assert_eq!(
        route.destination(&retimed.directory, "2000", None),
        Some("radio@127.0.0.1:4571/2000")
    );
    assert!(host.fixture_stop(clock().now_ms));
}

#[test]
fn reversed_asl_selection_keeps_the_incumbent_route_until_a_successor_finishes() {
    use crate::fixture::station::{self, LOCAL};
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc::{Receiver, SyncSender, sync_channel},
        },
        time::Duration,
    };

    struct HeldWake {
        entered: SyncSender<()>,
        resume: Mutex<Receiver<()>>,
        held: AtomicBool,
    }
    unsafe extern "C" fn wake(context: *mut std::ffi::c_void, _: *mut std::ffi::c_void) {
        // SAFETY: the fixture retains this context until the registration detaches.
        let wake = unsafe { &*context.cast::<HeldWake>() };
        if !wake.held.swap(true, Ordering::AcqRel) {
            let _ = wake.entered.try_send(());
            let resume = wake.resume.lock().unwrap();
            let _ = resume.recv_timeout(Duration::from_secs(5));
        }
    }

    let (entered, wait_for_wake) = sync_channel(1);
    let (resume_wake, resume) = sync_channel(1);
    let held_wake = HeldWake {
        entered,
        resume: Mutex::new(resume),
        held: AtomicBool::new(false),
    };
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = crate::host::tests::host();
    let local = LOCAL.parse().unwrap();
    let incumbent = host.asl_account(local).unwrap();
    let identity = incumbent.identity();
    let route = incumbent
        .directory
        .resolve(host.services, "2000", None)
        .unwrap();
    let candidate = station::prepare(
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
                ResourceKind::Radio,
                "",
                json!({"duplex_mode":"full"}),
            ),
            (
                LOCAL,
                ResourceKind::Allstarlink,
                "",
                json!({
                    "enabled":true,"node_number":1001,"lookup_method":"file",
                    "static_nodes":{"2000":{"host":"127.0.0.1","port":4571,"source":"127.0.0.1"}}
                }),
            ),
        ],
    );
    let credentials = AccountCredentials::default();
    let (io, peer) = peer_with_async(8000, true);
    peer.lock().unwrap().no_async_thread = true;
    let (_, outgoing) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
    let (session, control) = PeerSession::prepare(io, outgoing, LOCAL, "2000", true).unwrap();
    let signal = control.wake();
    assert!(host.peer_io.attach(session).is_ok());
    host.peers.push(PeerOwner {
        superseded: false,
        local: LOCAL.into(),
        remote: "2000".into(),
        mode: Mode::TRANSCEIVE,
        group: None,
        announced: false,
        control,
    });

    for reverse in [true, false] {
        let attempt = NonZeroU64::new(host.asl.last + 1).unwrap();
        let competing = NonZeroU64::new(attempt.get() + 1).unwrap();
        host.asl
            .prepare(host.services, attempt, candidate.runtime(), &credentials)
            .unwrap();
        assert!(host.asl.dormant(attempt));
        assert!(!host.asl.dormant(competing));
        assert!(host.asl_identity(&identity).is_ok());
        assert_eq!(
            host.asl
                .prepare(host.services, competing, candidate.runtime(), &credentials),
            Err(RuntimeError::Busy)
        );
        assert_eq!(host.asl.release(attempt), Err(RuntimeError::Rejected));

        assert!(host.step_asl(attempt, 1).unwrap());
        assert!(!host.asl.dormant(attempt));
        assert!(matches!(
            host.asl_identity(&identity),
            Err(RuntimeError::Rejected)
        ));
        assert!(host.step_asl(attempt, 2).unwrap());
        if reverse {
            assert!(host.step_asl(attempt, 3).unwrap());
            assert!(host.step_asl(attempt, 3).unwrap());
        } else {
            assert_eq!(
                host.begin_account_release(competing),
                Err(RuntimeError::Rejected)
            );
            // SAFETY: the peer fixture has no native wake callback. This scoped wake
            // owns no foreign state, and its context outlives the peer registration.
            unsafe {
                signal.attach(
                    wake,
                    ptr::from_ref(&held_wake).cast_mut().cast(),
                    ptr::null_mut(),
                );
            }
            let notifier = signal.clone();
            std::thread::scope(|scope| {
                let notified = scope.spawn(move || notifier.notify());
                wait_for_wake.recv_timeout(Duration::from_secs(5)).unwrap();
                host.begin_account_release(attempt).unwrap();
                host.begin_account_release(attempt).unwrap();
                assert_eq!(host.step_asl(attempt, 3), Err(RuntimeError::Restore));
                assert_eq!(host.step_asl(attempt, 4), Ok(false));
                assert_eq!(peer.lock().unwrap().async_detaches, 0);
                assert!(host.asl.observations().next().unwrap().matches(&identity));
                resume_wake.send(()).unwrap();
                notified.join().unwrap();
            });
        }
        assert!(host.step_asl(attempt, 4).unwrap());
        assert!(host.step_asl(attempt, 4).unwrap());
        host.asl.release(attempt).unwrap();
        let selected = host.asl_account(local).unwrap();
        if reverse {
            assert_eq!(peer.lock().unwrap().drops, 0);
            assert!(selected.matches(&identity));
            assert_eq!(
                route.destination(&selected.directory, "2000", None),
                Some("radio@127.0.0.1:4569/2000")
            );
        } else {
            let peer = peer.lock().unwrap();
            assert_eq!(
                (peer.async_stops, peer.async_detaches, peer.drops),
                (1, 1, 1)
            );
            assert_eq!(selected.wire.get(), 1001);
            assert!(matches!(
                host.asl_identity(&identity),
                Err(RuntimeError::Rejected)
            ));
            assert!(
                route
                    .destination(&selected.directory, "2000", None)
                    .is_none()
            );
            let next = selected
                .directory
                .resolve(host.services, "2000", None)
                .unwrap();
            assert_eq!(
                next.destination(&selected.directory, "2000", None),
                Some("radio@127.0.0.1:4571/2000")
            );
        }
    }
    assert!(host.fixture_stop(20));
}

#[test]
fn stopping_finishes_an_irreversible_asl_account_withdrawal() {
    use crate::fixture::station::{self, LOCAL};
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = crate::host::tests::host();
    let identity = host.asl_account(LOCAL.parse().unwrap()).unwrap().identity();
    let disabled = station::prepare(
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
                ResourceKind::Allstarlink,
                "",
                json!({"enabled":false}),
            ),
        ],
    );
    let attempt = NonZeroU64::new(host.asl.last + 1).unwrap();
    host.asl
        .prepare(
            host.services,
            attempt,
            disabled.runtime(),
            &AccountCredentials::default(),
        )
        .unwrap();
    assert_eq!(host.step_asl(attempt, 1), Ok(true));
    assert_eq!(host.step_asl(attempt, 2), Ok(true));
    assert!(host.asl.observations().next().unwrap().matches(&identity));
    host.begin_account_release(attempt).unwrap();

    assert!(host.fixture_stop(20));
    assert!(host.asl.observations().next().is_none());
    assert!(host.asl.staged.is_none());
}
