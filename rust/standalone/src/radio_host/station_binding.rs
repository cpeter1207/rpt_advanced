//! Dormant typed station plans and serialized physical ownership.
use super::{MAXIMUM_RADIO_FRAMES, PortLease, RadioHandle, Selection, StationPlan};
use crate::{abi, host_services::StandaloneHostContext};
use std::{
    collections::HashSet,
    ffi::c_void,
    ptr,
    sync::{Arc, Mutex},
};

pub(crate) struct Operations(pub(crate) abi::rptadv_station_binding_v1);
// SAFETY: all entries and the capability string have static lifetime. Each
// callback uses the host context and the individually serialized handle passed to it.
unsafe impl Sync for Operations {}

pub(crate) static OPERATIONS: Operations = Operations(abi::rptadv_station_binding_v1 {
    struct_size: size_of::<abi::rptadv_station_binding_v1>() as u32,
    abi_version: 1,
    capability_name: c"rptadv.station-binding1".as_ptr(),
    prepare: Some(prepare),
    open_prepared: Some(open),
    stage_update: Some(stage),
    release_plan: Some(release),
});

struct Binding {
    ports: Arc<Mutex<HashSet<[u8; 16]>>>,
    plan: Arc<StationPlan>,
}

unsafe extern "C" fn prepare(
    context: *mut c_void,
    request: *const abi::rptadv_station_request_v1,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the ABI supplies a writable output and at least a size word in a non-null request.
    let Some(out) = (unsafe { out.as_mut() }) else {
        return -1;
    };
    *out = ptr::null_mut();
    // SAFETY: the host owns the context through completion of all product calls.
    let Some(host) = (unsafe { context.cast::<StandaloneHostContext>().as_ref() }) else {
        return -1;
    };
    // SAFETY: the caller lends a request with a readable size prefix through preparation.
    let Ok(request) = (unsafe { crate::station_plan::complete(request) }) else {
        return -1;
    };
    if request.abi_version != 1 {
        return -2;
    }
    if request.product.is_null() || request.prepared.is_null() || request.candidate_identity == 0 {
        return -1;
    }
    let Ok(providers) = host.radio.station_providers() else {
        return -2;
    };
    let plan = match StationPlan::prepare(providers, &request) {
        Ok(value) => value,
        Err(status) => return status,
    };
    *out = Box::into_raw(Box::new(Binding {
        ports: host.radio.typed_ports.clone(),
        plan: Arc::new(plan),
    }))
    .cast();
    0
}

unsafe extern "C" fn open(
    context: *mut c_void,
    plan: *const c_void,
    maximum: usize,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: a non-null output is uniquely writable during this call.
    let Some(out) = (unsafe { out.as_mut() }) else {
        return -1;
    };
    *out = ptr::null_mut();
    // SAFETY: the product borrows its retained context and dormant plan for this call.
    let (Some(host), Some(binding)) = (unsafe {
        (
            context.cast::<StandaloneHostContext>().as_ref(),
            plan.cast::<Binding>().as_ref(),
        )
    }) else {
        return -1;
    };
    if !Arc::ptr_eq(&host.radio.typed_ports, &binding.ports)
        || !(1..=MAXIMUM_RADIO_FRAMES).contains(&maximum)
    {
        return -1;
    }
    let port = binding.plan.port;
    if !binding
        .ports
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(port)
    {
        return -5;
    }
    let lease = Arc::new(PortLease {
        registry: binding.ports.clone(),
        port,
    });
    let reservation = Selection {
        plan: binding.plan.clone(),
        maximum_frames: maximum as u32,
        lease,
    };
    *out = Box::into_raw(Box::new(RadioHandle {
        reservation,
        active: None,
        pending: None,
        metadata: None,
        feedback: None,
    }))
    .cast();
    0
}

unsafe extern "C" fn stage(context: *mut c_void, radio: *mut c_void, plan: *const c_void) -> i32 {
    // SAFETY: the product serializes the unique radio, and retains the plan throughout the call.
    let (Some(host), Some(handle), Some(binding)) = (unsafe {
        (
            context.cast::<StandaloneHostContext>().as_ref(),
            radio.cast::<RadioHandle>().as_mut(),
            plan.cast::<Binding>().as_ref(),
        )
    }) else {
        return -1;
    };
    let Selection {
        plan: current,
        maximum_frames,
        lease,
    } = &handle.reservation;
    if !Arc::ptr_eq(&host.radio.typed_ports, &binding.ports)
        || !Arc::ptr_eq(&binding.ports, &lease.registry)
        || current.port != binding.plan.port
        || current.candidate == binding.plan.candidate
    {
        return -1;
    }
    let Some(active) = handle.active.as_mut() else {
        return -7;
    };
    if let Some(pending) = &handle.pending {
        return if Arc::ptr_eq(&pending.plan, &binding.plan) {
            active.poll_typed_stage()
        } else {
            -5
        };
    }
    let Some(generation) = host.radio.next_generation() else {
        return -1;
    };
    let status = active.stage_typed(&binding.plan, generation, *maximum_frames);
    if active.has_typed_update() {
        handle.pending = Some(Selection {
            plan: binding.plan.clone(),
            maximum_frames: *maximum_frames,
            lease: lease.clone(),
        });
    }
    status
}

unsafe extern "C" fn release(_context: *mut c_void, plan: *mut c_void) {
    if !plan.is_null() {
        // SAFETY: prepare transferred this unique wrapper; live radios have independent Arc owners.
        drop(unsafe { Box::from_raw(plan.cast::<Binding>()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_services::HostServicesOwner;
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Scenario {
        Dormant,
        ProviderRetry,
        SiteBridge,
        ControlLifecycle,
        Ticket,
        Pending,
        FailedPrepare,
        FailedBegin,
        RequiresHandoff,
        FailedActivation,
    }
    #[test]
    fn standalone_dormant_plans_survive_source_release_and_open_only_their_own_ports() {
        exercise(Scenario::Dormant);
    }
    const GPIO: &str = "librptadv_gpio_adapter.so.1";
    const IAX: &str = "librptadviax2.so.2";

    #[cfg(target_os = "linux")]
    #[test]
    fn standalone_retries_unavailable_network_and_physical_providers() {
        use std::{env, fs, os::unix::fs::symlink, path::Path, process::Command};
        const CHILD: &str = "RPTADV_TEST_STATION_PROVIDER_RETRY";
        if env::var_os(CHILD).is_some() {
            // Finish the physical retry before a selected network keeps the
            // resolver library loaded under any name registered with dlopen.
            exercise(Scenario::ProviderRetry);
            let host = HostServicesOwner::new(None).unwrap();
            assert!(matches!(
                host.managed_iax_client(),
                Err(crate::providers::ProviderError::MissingDescriptor(IAX))
            ));
            assert!(fs::symlink_metadata(IAX).unwrap().file_type().is_symlink());
            fs::remove_file(IAX).unwrap();
            assert!(host.managed_iax_client().is_ok());
            return;
        }

        // Broken provider registrations affect this child only.
        let directory =
            env::temp_dir().join(format!("rptadv-station-provider-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let resolver =
            Path::new(env!("RPT_ADVANCED_LIBDIR")).join("librptadv_resolver_adapter.so.1");
        for library in [GPIO, IAX] {
            symlink(&resolver, directory.join(library)).unwrap();
        }
        let search = env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
        let search = std::iter::once(directory.clone()).chain(env::split_paths(&search));
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "radio_host::station_binding::tests::standalone_retries_unavailable_network_and_physical_providers"])
            .env("LD_LIBRARY_PATH", env::join_paths(search).unwrap())
            .env(CHILD, "1")
            .current_dir(&directory)
            .output();
        fs::remove_dir_all(directory).unwrap();
        let output = output.unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn standalone_station_site_bank_updates_use_the_current_radio_owner() {
        exercise(Scenario::SiteBridge);
    }
    #[test]
    fn standalone_radio_controls_follow_admission_of_the_native_owner() {
        exercise(Scenario::ControlLifecycle);
    }
    #[test]
    fn standalone_station_ticket_retains_lazy_group_after_quiesced_radio_destroy() {
        exercise(Scenario::Ticket);
    }
    #[test]
    fn standalone_station_pending_stage_and_finish_yield_and_reuse_one_transaction() {
        exercise(Scenario::Pending);
    }
    #[test]
    fn standalone_station_failed_prepare_keeps_previous_policy_and_refuses_commit() {
        exercise(Scenario::FailedPrepare);
    }

    #[test]
    fn standalone_station_partial_begin_retains_recovery_without_exposing_candidate() {
        exercise(Scenario::FailedBegin);
    }

    #[test]
    fn standalone_station_incompatible_update_preserves_lease_until_handoff() {
        exercise(Scenario::RequiresHandoff);
    }

    #[test]
    fn standalone_station_failed_activation_only_retains_a_transferred_owner() {
        exercise(Scenario::FailedActivation);
    }

    use std::cell::Cell;
    thread_local! {
        static PREPARE_STATUS: Cell<i32> = const { Cell::new(0) };
        static PREPARE_TRANSFERS_TOKEN: Cell<bool> = const { Cell::new(true) };
        static ACCEPT_STATUS: Cell<i32> = const { Cell::new(0) };
        static FINISH_STATUS: Cell<i32> = const { Cell::new(0) };
        static BEGIN_STATUS: Cell<i32> = const { Cell::new(0) };
        static BEGINS: Cell<usize> = const { Cell::new(0) };
    }
    unsafe extern "C" fn physical_prepare(
        _: *mut c_void,
        _: *const c_void,
        _: *const abi::UrpNativeCreateArgs,
        out: *mut *mut c_void,
    ) -> i32 {
        if PREPARE_STATUS.get() == 0 && PREPARE_TRANSFERS_TOKEN.get() {
            // SAFETY: caller supplies unique writable storage. This test token has no backing state.
            unsafe { *out = ptr::dangling_mut::<u32>().cast() };
        }
        PREPARE_STATUS.get()
    }
    unsafe extern "C" fn begin(_: *mut c_void, _: *mut c_void) -> i32 {
        BEGINS.set(BEGINS.get() + 1);
        BEGIN_STATUS.get()
    }
    unsafe extern "C" fn accept(_: *mut c_void) -> i32 {
        ACCEPT_STATUS.get()
    }
    unsafe extern "C" fn finish(_: *mut c_void, _: u32) -> i32 {
        FINISH_STATUS.get()
    }
    unsafe extern "C" fn destroy_token(_: *mut c_void) {}

    fn exercise(scenario: Scenario) {
        // SAFETY: both versioned getters belong to this retained, matched product library.
        let producer = unsafe { libloading::Library::new("libusbradioplus_product.so.1") }.unwrap();
        let preloaded: Option<&'static crate::providers::ProviderSet> = (scenario
            == Scenario::ControlLifecycle)
            .then(|| &*Box::leak(Box::new(crate::providers::ProviderSet::load().unwrap())));
        let host = HostServicesOwner::new(preloaded).unwrap();
        let other = HostServicesOwner::new(None).unwrap();
        let table = host.descriptor();

        // SAFETY: the getters and public fixture structures are retained for all synchronous calls.
        unsafe {
            let product = &*producer
                .get::<unsafe extern "C" fn() -> *const abi::UrpAstDescriptor>(
                    b"usbradioplus_product_descriptor_v1\0",
                )
                .unwrap()();
            let physical = &*producer
                .get::<unsafe extern "C" fn() -> *const abi::UrpPreparationDescriptor>(
                    b"usbradioplus_physical_preparation_descriptor\0",
                )
                .unwrap()();
            let mut radio: abi::rptadv_radio_session_config = std::mem::zeroed();
            radio.struct_size = std::mem::size_of_val(&radio) as u32;
            radio.abi_version = 5;
            radio.generation_id = 1;
            radio.native_sample_rate_hz = 48_000;
            radio.interleaved_channels = 2;
            radio.maximum_receive_frame_count = 960;
            radio.maximum_transmit_frame_count = 960;
            radio.publication_interval_ms = 50;
            radio.receive_input_gain = 1.;
            radio.receive.ctcss_decoder_gain = 1.;
            radio.receive.vox_threshold = 1000;
            radio.receive.vox_hang_ms = 500;
            radio.receive.vad_external_delay = 1;
            radio.qualification.advanced_transport = 1;
            radio.qualification.radio_duplex = 1;
            radio.qualification.carrier_source = 4;
            radio.transmit.output_a_route = 1;
            radio.transmit.output_a_tone_gain = 1.;
            radio.transmit.output_b_tone_gain = 1.;
            let mut native: abi::UrpNativeStationConfig = std::mem::zeroed();
            native.struct_size = std::mem::size_of_val(&native) as u32;
            native.abi_version = 4;
            native.radio = ptr::from_ref(&radio).cast();
            native.device_selection = 1;
            native.input_device_channels = 2;
            native.output_device_channels = 2;
            native.receive_output_gain_db = -6;
            native.transmit_preemphasis_corner_hz = 300.;
            native.receive_deemphasis_corner_hz = 300.;
            let settings=br#"{"physical":{"ordinary":{"audio_source":"cm119","ptt_source":"usb"},"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false}}"#;
            let args = abi::UrpTypedPreparation {
                struct_size: size_of::<abi::UrpTypedPreparation>() as u32,
                abi_version: 1,
                station: &native,
                settings: settings.as_ptr(),
                settings_length: settings.len() as u32,
            };
            let mut prepared = ptr::null_mut();
            assert_eq!(
                physical.prepare.unwrap()(&args, None, ptr::null_mut(), &mut prepared),
                0
            );
            let mut request = abi::rptadv_station_request_v1 {
                struct_size: size_of::<abi::rptadv_station_request_v1>() as u32,
                abi_version: 1,
                port_uuid: [18; 16],
                candidate_identity: 41,
                product,
                prepared,
            };
            let ops = &*table.station_binding;
            let context = &*table.context.cast::<StandaloneHostContext>();
            let physical_refs = || context.radio.physical.lock().unwrap().strong_count();
            assert_eq!(physical_refs(), 0);
            let mut first = ptr::null_mut();
            if scenario == Scenario::ProviderRetry {
                let prepare = ops.prepare.unwrap();
                assert_eq!(prepare(table.context, &request, &mut first), -2);
                assert!(first.is_null());
                assert_eq!(physical_refs(), 0);

                // Retry the same still-owned native request after the provider link is repaired.
                let resolver = std::path::Path::new(env!("RPT_ADVANCED_LIBDIR"))
                    .join("librptadv_resolver_adapter.so.1");
                assert_eq!(std::fs::read_link(GPIO).unwrap(), resolver);
                std::fs::remove_file(GPIO).unwrap();
                assert_eq!(prepare(table.context, &request, &mut first), 0);
                assert!(!first.is_null());
                assert_eq!(physical_refs(), 1);
                ops.release_plan.unwrap()(table.context, first);
                product.native_configuration_destroy.unwrap()(prepared);
                assert_eq!(physical_refs(), 0);
                return;
            }
            let mut second = ptr::null_mut();
            request.product = ptr::null();
            assert_ne!(ops.prepare.unwrap()(table.context, &request, &mut first), 0);
            assert!(first.is_null());
            assert_eq!(physical_refs(), 0);
            request.product = product;
            if scenario == Scenario::Dormant {
                let prepare = ops.prepare.unwrap();
                assert_eq!(prepare(table.context, &request, ptr::null_mut()), -1);
                let mut rejected = ptr::dangling_mut();
                assert_eq!(prepare(ptr::null_mut(), &request, &mut rejected), -1);
                assert!(rejected.is_null());
                rejected = ptr::dangling_mut();
                assert_eq!(prepare(table.context, ptr::null(), &mut rejected), -1);
                assert!(rejected.is_null());
                assert_eq!(physical_refs(), 0);

                check_visit_refusal(&request);
                // The preparation remains owned by the application that supplied it.
                let foreign_descriptor = *product;
                for (rejected_request, status) in [
                    (
                        abi::rptadv_station_request_v1 {
                            struct_size: size_of::<u32>() as u32,
                            ..request
                        },
                        -1,
                    ),
                    (
                        abi::rptadv_station_request_v1 {
                            abi_version: 2,
                            ..request
                        },
                        -2,
                    ),
                    (
                        abi::rptadv_station_request_v1 {
                            prepared: ptr::null(),
                            ..request
                        },
                        -1,
                    ),
                    (
                        abi::rptadv_station_request_v1 {
                            candidate_identity: 0,
                            ..request
                        },
                        -1,
                    ),
                    (
                        abi::rptadv_station_request_v1 {
                            product: &foreign_descriptor,
                            ..request
                        },
                        -1,
                    ),
                ] {
                    let mut rejected = ptr::dangling_mut();
                    assert_eq!(
                        ops.prepare.unwrap()(table.context, &rejected_request, &mut rejected),
                        status
                    );
                    assert!(rejected.is_null());
                    ops.release_plan.unwrap()(table.context, rejected);
                    assert_eq!(physical_refs(), 0);
                }

                let ordinary = producer
                    .get::<unsafe extern "C" fn() -> *const abi::UrpPreparationDescriptor>(
                        b"usbradioplus_preparation_descriptor\0",
                    )
                    .unwrap()();
                let ordinary_settings = b"{}";
                let ordinary_args = abi::UrpTypedPreparation {
                    settings: ordinary_settings.as_ptr(),
                    settings_length: ordinary_settings.len() as u32,
                    ..args
                };
                let mut ordinary_prepared = ptr::null_mut();
                assert_eq!(
                    (*ordinary).prepare.unwrap()(
                        &ordinary_args,
                        None,
                        ptr::null_mut(),
                        &mut ordinary_prepared,
                    ),
                    0
                );
                assert!(!ordinary_prepared.is_null());
                // This is a valid same-provider preparation without explicit physical ownership.
                let ordinary_request = abi::rptadv_station_request_v1 {
                    prepared: ordinary_prepared,
                    ..request
                };
                let mut rejected = ptr::dangling_mut();
                let status = prepare(table.context, &ordinary_request, &mut rejected);
                product.native_configuration_destroy.unwrap()(ordinary_prepared);
                assert_eq!(status, abi::URP_AST_INVALID_ARGUMENT);
                assert!(rejected.is_null());
                assert_eq!(physical_refs(), 0);
            }
            assert_eq!(ops.prepare.unwrap()(table.context, &request, &mut first), 0);
            request.port_uuid = [39; 16];
            assert_eq!(
                ops.prepare.unwrap()(table.context, &request, &mut second),
                0
            );
            product.native_configuration_destroy.unwrap()(prepared);
            let mut next = ptr::null_mut();
            let mut competing = ptr::null_mut();
            let mut foreign = ptr::null_mut();
            if matches!(
                scenario,
                Scenario::Pending
                    | Scenario::FailedPrepare
                    | Scenario::FailedBegin
                    | Scenario::RequiresHandoff
            ) {
                radio.receive.vad_mode = 2;
                std::hint::black_box(&radio);
                assert_eq!(
                    physical.prepare.unwrap()(&args, None, ptr::null_mut(), &mut prepared),
                    0
                );
                request.port_uuid = [18; 16];
                request.candidate_identity = 42;
                request.prepared = prepared;
                assert_eq!(ops.prepare.unwrap()(table.context, &request, &mut next), 0);
                if scenario == Scenario::Pending {
                    request.candidate_identity = 43;
                    assert_eq!(
                        ops.prepare.unwrap()(table.context, &request, &mut competing),
                        0
                    );
                    assert_eq!(
                        ops.prepare.unwrap()(other.descriptor().context, &request, &mut foreign),
                        0
                    );
                    let competing_plan =
                        Arc::get_mut(&mut (*competing.cast::<Binding>()).plan).unwrap();
                    competing_plan.physical.prepare_update = Some(physical_prepare);
                }
                product.native_configuration_destroy.unwrap()(prepared);
                let next_plan = Arc::get_mut(&mut (*next.cast::<Binding>()).plan).unwrap();
                next_plan.physical.prepare_update = Some(physical_prepare);
            }
            let mut a = ptr::null_mut();
            let mut b = ptr::null_mut();
            let mut rejected = ptr::dangling_mut();
            if scenario == Scenario::Dormant {
                let open = ops.open_prepared.unwrap();
                assert_eq!(open(table.context, first, 960, ptr::null_mut()), -1);
                assert_eq!(open(table.context, ptr::null(), 960, &mut rejected), -1);
                assert!(rejected.is_null());
                rejected = ptr::dangling_mut();
            }
            assert_ne!(
                ops.open_prepared.unwrap()(other.descriptor().context, first, 960, &mut rejected),
                0
            );
            assert!(rejected.is_null());
            for maximum in [0, MAXIMUM_RADIO_FRAMES + 1] {
                assert_eq!(
                    ops.open_prepared.unwrap()(table.context, first, maximum, &mut rejected),
                    -1
                );
                assert!(rejected.is_null());
            }
            assert_eq!(
                ops.open_prepared.unwrap()(table.context, first, 960, &mut a),
                0
            );
            assert_ne!(
                ops.open_prepared.unwrap()(table.context, first, 960, &mut rejected),
                0
            );
            let stage = ops.stage_update.unwrap();
            if scenario == Scenario::Dormant {
                assert_eq!(stage(table.context, a, ptr::null()), -1);

                // The last generation can be reserved once. Missing audio callbacks
                // stop this attempt before the native provider opens any devices.
                context
                    .radio
                    .next_generation
                    .store(u64::MAX - 1, std::sync::atomic::Ordering::Relaxed);
                let activate = table.radio_activate.unwrap();
                let attempt = || {
                    activate(
                        table.context,
                        a,
                        None,
                        ptr::null_mut(),
                        None,
                        ptr::null_mut(),
                    )
                };
                assert_eq!(attempt(), -1);
                assert_eq!(
                    context
                        .radio
                        .next_generation
                        .load(std::sync::atomic::Ordering::Relaxed),
                    u64::MAX
                );
                assert_eq!(attempt(), -1);
                assert!((*a.cast::<RadioHandle>()).active.is_none());
            }
            assert_ne!(stage(table.context, a, second), 0);
            assert_eq!(
                stage(table.context, a, first),
                -1,
                "the current plan cannot stage itself"
            );
            if scenario == Scenario::Pending {
                assert_eq!(
                    stage(table.context, a, next),
                    -7,
                    "a dormant port cannot apply a plan"
                );
                assert_eq!(stage(other.descriptor().context, a, next), -1);
                assert_eq!(stage(other.descriptor().context, a, foreign), -1);
                ops.release_plan.unwrap()(other.descriptor().context, foreign);
            }
            assert_eq!(
                ops.open_prepared.unwrap()(table.context, second, 960, &mut b),
                0
            );
            let mut ticket: abi::rptadv_remote_ticket_v1 = std::mem::zeroed();
            if scenario == Scenario::SiteBridge {
                let (active, binding, request) =
                    crate::radio_activation::tests::fixture_site_bridge();
                let bind = table.radio_site_bind.unwrap();
                let publish = table.radio_site_publish.unwrap();
                let snapshot = table.radio_site_snapshot.unwrap();
                let context = table.context;
                let mut observed: abi::UrpAstSiteSnapshot = std::mem::zeroed();
                (*a.cast::<RadioHandle>()).active = Some(active);
                check_feedback(table, a, b);
                assert_eq!(bind(context, a, 1, ptr::null()), -1);
                assert_eq!(publish(context, a, 1, ptr::null()), -1);
                assert_eq!(snapshot(context, a, 1, ptr::null_mut()), -1);
                assert_eq!(bind(context, b, 1, &binding), -1);
                assert_eq!(publish(context, b, 1, &request), -1);
                assert_eq!(snapshot(context, b, 1, &mut observed), -1);
                assert_eq!(observed.generation, 0);
                assert_eq!(bind(context, a, 1, &binding), -3);
                assert_eq!(publish(context, a, 1, &request), -4);
                assert_eq!(snapshot(context, a, 1, &mut observed), 0);
                assert_eq!(observed.generation, request.generation);
            } else if scenario == Scenario::ControlLifecycle {
                let handle = &*a.cast::<RadioHandle>();
                let providers = handle.reservation.plan.providers.clone();
                assert!(ptr::eq(providers.as_ref(), preloaded.unwrap()));
                assert_eq!(physical_refs(), 0, "the existing catalog must be reused");
                crate::host_services::echo_tests::with_fixture_echo_peer(|peer| {
                    let bind = table.peer_bind_radio.unwrap();
                    assert_eq!(bind(table.context, peer, a), -1);
                    check_control_lifecycle(table, a, providers);
                    assert_eq!(bind(table.context, peer, a), 0);
                    assert_eq!(bind(table.context, peer, b), -1);
                });
            } else if scenario != Scenario::Dormant {
                let mut api = crate::radio_activation::tests::remote_fixture_api();
                api.native_begin_update = Some(begin);
                api.native_accept_update = Some(accept);
                api.native_finish_update = Some(finish);
                api.native_destroy_update = Some(destroy_token);
                let providers = first
                    .cast::<Binding>()
                    .as_ref()
                    .unwrap()
                    .plan
                    .providers
                    .clone();
                let active = crate::radio_activation::tests::fixture_station_radio(api, providers);
                let handle = &mut *a.cast::<RadioHandle>();
                if scenario == Scenario::FailedActivation {
                    use crate::radio_activation::RadioActivationError;
                    let finish_activation = super::super::finish_activation;
                    assert_eq!(
                        finish_activation(handle, Err(RadioActivationError::Product(-8))),
                        -1
                    );
                    assert!(handle.active.is_none());
                    assert_eq!(
                        finish_activation(
                            handle,
                            Err(RadioActivationError::Retained {
                                status: -8,
                                active: Box::new(active),
                            }),
                        ),
                        -1
                    );
                    assert_eq!(table.radio_ready.unwrap()(table.context, a), 1);
                    assert_eq!(table.radio_quiesce.unwrap()(table.context, a), 0);
                } else {
                    handle.active = Some(active);
                }
            }
            if scenario == Scenario::Ticket {
                let operation = crate::radio_activation::tests::remote_operation();
                assert_eq!(
                    table.radio_remote_submit.unwrap()(
                        table.context,
                        a,
                        &operation,
                        3,
                        &mut ticket
                    ),
                    0
                );
                assert_eq!(table.radio_quiesce.unwrap()(table.context, a), 0);
            }
            if !next.is_null() {
                check_update(scenario, table, a, next, competing);
                if scenario == Scenario::Pending {
                    ops.release_plan.unwrap()(table.context, competing);
                }
                if scenario == Scenario::RequiresHandoff {
                    assert_eq!(table.radio_quiesce.unwrap()(table.context, a), 0);
                    let open = ops.open_prepared.unwrap();
                    assert_eq!(open(table.context, next, 960, &mut rejected), -5);
                    assert!(rejected.is_null());
                    table.radio_destroy.unwrap()(table.context, a);
                    assert_eq!(open(table.context, next, 960, &mut a), 0);
                    assert_eq!(receive_policy(table, a), (2, 7_680));
                }
                ops.release_plan.unwrap()(table.context, next);
            }
            let release = ops.release_plan.unwrap();
            release(table.context, first);
            release(table.context, second);
            assert_eq!(physical_refs() > 0, preloaded.is_none());
            table.radio_destroy.unwrap()(table.context, a);
            table.radio_destroy.unwrap()(table.context, b);
            drop(producer);
            if scenario == Scenario::Ticket {
                assert!(
                    physical_refs() > 0,
                    "the independent ticket must retain the provider group after all radio and plan owners are gone"
                );
                assert_eq!(ticket.source.unwrap()(ticket.context, 2), 0);
                assert_eq!(
                    ticket.take.unwrap()(ticket.context, None, ptr::null_mut()),
                    0
                );
                ticket.destroy.unwrap()(ticket.context);
            }
            assert_eq!(physical_refs(), 0);
        }
    }

    fn check_visit_refusal(request: &abi::rptadv_station_request_v1) {
        use crate::providers::{PhysicalProviders, ProviderSet, tests::replace_descriptor};

        unsafe extern "C" fn refuse(
            _: *const c_void,
            _: abi::UrpNativeConfigurationSink,
            _: *mut c_void,
        ) -> i32 {
            abi::URP_AST_NOT_READY
        }

        let library = "libusbradioplus_product.so.1";
        let mut set = ProviderSet::load_selected(None, |name| name == library).unwrap();
        let mut descriptor = *set.native_product_descriptor().unwrap();
        descriptor.native_configuration_visit = Some(refuse);
        replace_descriptor(&mut set, library, descriptor);
        let set = Box::leak(Box::new(set));
        let request = abi::rptadv_station_request_v1 {
            product: set.native_product_descriptor().unwrap(),
            ..*request
        };
        assert_eq!(
            StationPlan::prepare(PhysicalProviders::Existing(set), &request).err(),
            Some(abi::URP_AST_NOT_READY)
        );
    }

    unsafe fn check_control_lifecycle(
        table: &abi::rptadv_host_services_v11,
        radio: *mut c_void,
        providers: crate::providers::PhysicalProviders,
    ) {
        unsafe extern "C" fn metadata(_: *mut c_void, controls: u32, flags: *mut u32) -> i32 {
            unsafe { flags.write(controls) };
            0
        }
        unsafe extern "C" fn processing_status(
            _: *mut c_void,
            sink: abi::UrpNativeProcessingDiagnostic,
            context: *mut c_void,
        ) -> i32 {
            let text = b"processing=active\n";
            unsafe { sink.unwrap()(context, text.as_ptr(), text.len() as u32) };
            0
        }
        unsafe extern "C" fn collect(
            context: *mut c_void,
            data: *const std::ffi::c_char,
            length: usize,
        ) {
            let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) };
            unsafe { &mut *context.cast::<Vec<u8>>() }.extend_from_slice(bytes);
        }

        // SAFETY: the fixture retains the exact dormant reservation, its initialized
        // requests, and the synchronous diagnostic sink until the callbacks return.
        unsafe {
            let context = table.context;
            let bind = table.radio_metadata_bind.unwrap();
            let control = table.radio_control.unwrap();
            let expected = receive_policy(table, radio);
            let mut policy = receive_policy_request();
            policy.command.value = -1;
            policy.command.flags = u32::MAX;
            let mut short = policy;
            short.command.struct_size -= 4;
            let mut old = policy;
            old.command.abi_version += 1;
            let mut different_command = policy;
            different_command.command.command = 0;
            let mut scoped = policy;
            scoped.command.target = 1;
            for mut invalid in [short, old, different_command, scoped] {
                assert_eq!(
                    control(context, radio, &mut invalid, None, ptr::null_mut()),
                    -1
                );
                assert_eq!(
                    (invalid.command.value, invalid.command.flags),
                    (-1, u32::MAX)
                );
            }
            assert_eq!(receive_policy(table, radio), expected);

            let mut processing: abi::rptadv_radio_control_v1 = std::mem::zeroed();
            processing.struct_size = size_of_val(&processing) as u32;
            processing.abi_version = 1;
            processing.operation = 5;
            let mut report = Vec::<u8>::new();
            assert_eq!(bind(context, radio, Some(metadata)), 0);
            assert_eq!(table.radio_update.unwrap()(context, radio, 2), -7);
            assert_eq!(
                control(
                    context,
                    radio,
                    &mut processing,
                    Some(collect),
                    ptr::from_mut(&mut report).cast()
                ),
                -7
            );
            assert!(report.is_empty());

            let mut api = crate::radio_activation::tests::remote_fixture_api();
            api.native_processing_status_text = Some(processing_status);
            let active = crate::radio_activation::tests::fixture_station_radio(api, providers);
            let radio_handle = &mut *radio.cast::<RadioHandle>();
            assert_eq!(super::super::finish_activation(radio_handle, Ok(active)), 0);
            assert_eq!(
                table.radio_activate.unwrap()(
                    context,
                    radio,
                    None,
                    ptr::null_mut(),
                    None,
                    ptr::null_mut()
                ),
                -1,
                "an active reservation cannot be opened again"
            );
            assert_eq!(table.radio_ready.unwrap()(context, radio), 1);
            assert_eq!(bind(context, radio, None), -1);
            let mut flags = 0;
            let retained = (*radio.cast::<RadioHandle>()).metadata.unwrap();
            assert_eq!(retained(ptr::null_mut(), 3, &mut flags), 0);
            assert_eq!(flags, 3);

            assert_eq!(
                control(
                    context,
                    radio,
                    &mut processing,
                    Some(collect),
                    ptr::from_mut(&mut report).cast()
                ),
                0
            );
            assert_eq!(report, b"processing=active\n");

            let mut physical: abi::rptadv_radio_physical_status_v1 = std::mem::zeroed();
            physical.request.struct_size = size_of_val(&physical) as u32;
            physical.request.abi_version = 1;
            physical.request.operation = abi::RPTADV_RADIO_CONTROL_PHYSICAL_STATUS;
            physical.status.struct_size = size_of_val(&physical.status) as u32;
            physical.status.abi_version = 1;
            assert_eq!(
                control(
                    context,
                    radio,
                    ptr::from_mut(&mut physical).cast(),
                    None,
                    ptr::null_mut()
                ),
                -7
            );
            assert_eq!(physical.accepted_abi_version, 0);
        }
    }

    unsafe fn check_feedback(
        table: &abi::rptadv_host_services_v11,
        active: *mut c_void,
        dormant: *mut c_void,
    ) {
        unsafe extern "C" fn publish(_: *mut c_void, _: *const abi::UrpRadioFeedback) {}

        let control = table.radio_control.unwrap();
        let invoke = |radio, request| {
            // SAFETY: the fixture owns the two handles and the full borrowed control record.
            unsafe { control(table.context, radio, request, None, ptr::null_mut()) }
        };
        // SAFETY: zero is valid for the scalar and nullable fields of this ABI wrapper.
        let mut binding: abi::rptadv_radio_feedback_binding_v1 = unsafe { std::mem::zeroed() };
        binding.request.struct_size = size_of_val(&binding) as u32;
        binding.request.abi_version = 1;
        binding.request.operation = abi::RPTADV_RADIO_CONTROL_BIND_FEEDBACK;
        binding.port.struct_size = size_of_val(&binding.port) as u32;
        binding.port.abi_version = abi::URP_RADIO_FEEDBACK_ABI_VERSION;
        binding.port.publish = Some(publish);

        assert_eq!(invoke(dormant, ptr::null_mut()), -1);
        let mut short_header = binding;
        short_header.request.struct_size = size_of::<[u32; 2]>() as u32;
        let mut old_header = binding;
        old_header.request.abi_version += 1;
        let mut short = binding;
        short.request.struct_size -= 4;
        let mut reserved = binding;
        reserved.reserved = 1;
        let mut short_port = binding;
        short_port.port.struct_size -= 4;
        let mut old_port = binding;
        old_port.port.abi_version += 1;
        for mut invalid in [
            short_header,
            old_header,
            short,
            reserved,
            short_port,
            old_port,
        ] {
            assert_eq!(invoke(dormant, ptr::from_mut(&mut invalid).cast()), -1);
            assert_eq!(invalid.accepted_abi_version, 0);
        }
        assert_eq!(invoke(active, ptr::from_mut(&mut binding).cast()), -1);
        assert_eq!(invoke(dormant, ptr::from_mut(&mut binding).cast()), 0);
        assert_eq!(binding.accepted_abi_version, 1);
        assert_eq!(invoke(dormant, ptr::from_mut(&mut binding).cast()), -1);

        // SAFETY: this separate status wrapper also contains only scalars and nullable fields.
        let mut status: abi::rptadv_radio_physical_status_v1 = unsafe { std::mem::zeroed() };
        status.request.struct_size = size_of_val(&status) as u32;
        status.request.abi_version = 1;
        status.request.operation = abi::RPTADV_RADIO_CONTROL_PHYSICAL_STATUS;
        status.status.struct_size = size_of_val(&status.status) as u32;
        status.status.abi_version = 1;
        let mut wrong_size = status;
        wrong_size.request.struct_size -= 4;
        let mut reserved_status = status;
        reserved_status.reserved = 1;
        let mut short_status = status;
        short_status.status.struct_size -= 4;
        let mut wrong_version = status;
        wrong_version.status.abi_version += 1;
        for mut invalid in [wrong_size, reserved_status, short_status, wrong_version] {
            assert_eq!(invoke(active, ptr::from_mut(&mut invalid).cast()), -1);
            assert_eq!(invalid.accepted_abi_version, 0);
        }
        assert_eq!(invoke(dormant, ptr::from_mut(&mut status).cast()), -7);
        assert_eq!(status.accepted_abi_version, 0);
        assert_eq!(invoke(active, ptr::from_mut(&mut status).cast()), 0);
        assert_eq!(status.accepted_abi_version, 1);
        assert_eq!(status.status.running, 1);
        assert_eq!(status.status.transmit_output_peak, 0.25);
        assert_eq!(invoke(active, ptr::from_mut(&mut status).cast()), -1);
        status.accepted_abi_version = 0;
        assert_eq!(invoke(active, ptr::from_mut(&mut status).cast()), 0);
        assert_eq!(status.accepted_abi_version, 1);
    }

    fn receive_policy_request() -> abi::rptadv_radio_control_v1 {
        // SAFETY: this control record contains only scalar fields.
        let mut cmd: abi::rptadv_radio_control_v1 = unsafe { std::mem::zeroed() };
        cmd.struct_size = size_of_val(&cmd) as u32;
        cmd.abi_version = 1;
        cmd.operation = 7;
        cmd.command.struct_size = size_of_val(&cmd.command) as u32;
        cmd.command.abi_version = 1;
        cmd.command.command = abi::URP_AST_COMMAND_GET_RECEIVE_POLICY;
        cmd
    }

    unsafe fn receive_policy(
        table: &abi::rptadv_host_services_v11,
        radio: *mut c_void,
    ) -> (i64, u32) {
        // SAFETY: the fixture owns the retained radio and complete writable control record.
        unsafe {
            let mut cmd = receive_policy_request();
            assert_eq!(
                table.radio_control.unwrap()(table.context, radio, &mut cmd, None, ptr::null_mut()),
                0
            );
            (cmd.command.value, cmd.command.flags)
        }
    }

    unsafe fn check_update(
        scenario: Scenario,
        table: &abi::rptadv_host_services_v11,
        radio: *mut c_void,
        next: *mut c_void,
        competing: *mut c_void,
    ) {
        // SAFETY: the fixture retains the radio, candidate plans and complete host callbacks through all polls.
        unsafe {
            let ops = &*table.station_binding;
            let policy = || receive_policy(table, radio).0;
            let finish_update = table.radio_update.unwrap();
            BEGINS.set(0);
            BEGIN_STATUS.set(if scenario == Scenario::FailedBegin {
                -6
            } else {
                0
            });
            PREPARE_STATUS.set(match scenario {
                Scenario::FailedPrepare => -11,
                Scenario::RequiresHandoff => -3,
                _ => 0,
            });
            PREPARE_TRANSFERS_TOKEN.set(true);
            ACCEPT_STATUS.set(1);
            FINISH_STATUS.set(1);
            if matches!(
                scenario,
                Scenario::FailedPrepare | Scenario::RequiresHandoff
            ) {
                if scenario == Scenario::RequiresHandoff {
                    let plan = &*(*next.cast::<Binding>()).plan;
                    let mut operations =
                        *plan.providers.as_ref().native_product_descriptor().unwrap();
                    operations.native_finish_update = None;
                    let mut legacy = crate::radio_activation::tests::fixture_station_radio(
                        operations,
                        plan.providers.clone(),
                    );
                    PREPARE_STATUS.set(-11);
                    assert_eq!(legacy.stage_typed(plan, 2, 960), 1);
                    assert!(!legacy.has_typed_update());
                    assert_eq!(BEGINS.get(), 0);
                    PREPARE_STATUS.set(-3);
                }
                let status = if scenario == Scenario::RequiresHandoff {
                    1
                } else {
                    -11
                };
                assert_eq!(
                    ops.stage_update.unwrap()(table.context, radio, next),
                    status
                );
                assert_eq!(policy(), 0);
                assert_ne!(finish_update(table.context, radio, 1), 0);
                assert_eq!(finish_update(table.context, radio, 2), 0);
                assert_eq!(BEGINS.get(), 0);
            } else if scenario == Scenario::FailedBegin {
                for (begin_status, expected) in [(-6, -6), (3, -7)] {
                    BEGIN_STATUS.set(begin_status);
                    BEGINS.set(0);
                    assert_eq!(
                        ops.stage_update.unwrap()(table.context, radio, next),
                        expected
                    );
                    assert_eq!(BEGINS.get(), 1);
                    assert_eq!(policy(), 0);
                    assert_ne!(finish_update(table.context, radio, 1), 0);
                    assert_ne!(ops.stage_update.unwrap()(table.context, radio, next), 0);
                    FINISH_STATUS.set(-11);
                    assert_eq!(finish_update(table.context, radio, 2), -11);
                    FINISH_STATUS.set(1);
                    assert_eq!(finish_update(table.context, radio, 2), 2);
                    assert_ne!(finish_update(table.context, radio, 1), 0);
                    FINISH_STATUS.set(0);
                    assert_eq!(finish_update(table.context, radio, 2), 0);
                    assert_eq!(policy(), 0);
                }
            } else {
                let stage = ops.stage_update.unwrap();
                PREPARE_TRANSFERS_TOKEN.set(false);
                assert_eq!(stage(table.context, radio, next), -1);
                assert_eq!(BEGINS.get(), 0);
                assert_eq!(policy(), 0);
                assert_eq!(finish_update(table.context, radio, 1), -7);
                PREPARE_TRANSFERS_TOKEN.set(true);

                assert_eq!(stage(table.context, radio, next), 2);
                // A duplicate direct stage leaves the admitted update available to poll.
                let context = &*table.context.cast::<StandaloneHostContext>();
                let generation = context
                    .radio
                    .next_generation
                    .load(std::sync::atomic::Ordering::Relaxed);
                let handle = &mut *radio.cast::<RadioHandle>();
                let plan = &(*next.cast::<Binding>()).plan;
                let active = handle.active.as_mut().unwrap();
                assert_eq!(
                    active.stage_typed(plan, generation, handle.reservation.maximum_frames),
                    -5
                );
                assert_eq!(finish_update(table.context, radio, 3), -1);
                assert_eq!(policy(), 0);
                assert_eq!(table.radio_service.unwrap()(table.context, radio), -31);
                assert_ne!(finish_update(table.context, radio, 1), 0);
                assert_eq!(ops.stage_update.unwrap()(table.context, radio, next), 2);
                ACCEPT_STATUS.set(0);
                assert!(!competing.is_null());
                assert_eq!(
                    ops.stage_update.unwrap()(table.context, radio, competing),
                    -5
                );
                assert_eq!(policy(), 0);
                assert_eq!(BEGINS.get(), 1);
                assert_eq!(stage(table.context, radio, next), 0);
                assert_eq!(BEGINS.get(), 1);
                assert_eq!(policy(), 2);

                // The acknowledged plan stays ready without consuming another native receipt.
                ACCEPT_STATUS.set(-11);
                assert_eq!(stage(table.context, radio, next), 0);
                assert_eq!(policy(), 2);

                assert_eq!(finish_update(table.context, radio, 2), 2);
                assert_eq!(policy(), 0);
                assert_eq!(finish_update(table.context, radio, 1), -7);
                FINISH_STATUS.set(0);
                assert_eq!(finish_update(table.context, radio, 2), 0);
                assert_eq!(policy(), 0);
                assert_eq!(table.radio_ready.unwrap()(table.context, radio), 1);

                let host = &*table.context.cast::<StandaloneHostContext>();
                host.radio
                    .next_generation
                    .store(u64::MAX - 1, std::sync::atomic::Ordering::Relaxed);
                ACCEPT_STATUS.set(0);
                FINISH_STATUS.set(1);
                assert_eq!(stage(table.context, radio, next), 0);
                assert_eq!(BEGINS.get(), 2);
                assert_eq!(policy(), 2);
                assert_eq!(finish_update(table.context, radio, 1), 2);
                assert_eq!(table.radio_service.unwrap()(table.context, radio), -31);
                FINISH_STATUS.set(0);
                assert_eq!(finish_update(table.context, radio, 1), 0);
                assert_eq!(policy(), 2);

                // The last generation belongs to the committed owner and cannot be reissued.
                assert_eq!(stage(table.context, radio, competing), -1);
                assert_eq!(BEGINS.get(), 2);
                assert_eq!(policy(), 2);
                assert_eq!(finish_update(table.context, radio, 1), -7);
            }
        }
    }
}
