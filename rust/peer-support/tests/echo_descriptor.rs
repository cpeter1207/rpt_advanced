//! Reject partial host capabilities before any provider side effect.

use rptadv_peer_support::echolink::{Api, abi};
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn account_record_appends_the_owned_aprs_endpoint_without_moving_the_policy() {
    assert_eq!(std::mem::offset_of!(abi::AccountConfig, aprs_server), 344);
    assert_eq!(size_of::<abi::AccountConfig>(), 360);
}

static CALLS: AtomicUsize = AtomicUsize::new(0);

#[test]
fn account_snapshot_has_space_for_the_complete_callsign_without_a_qso() {
    assert_eq!(size_of::<abi::AccountObservation>(), 280);
}

#[test]
fn peer_snapshot_has_space_for_the_ingress_credit_observation() {
    assert_eq!(size_of::<abi::PeerObservation>(), 288);
}

#[test]
fn echo_copies_only_the_validated_host_pcm_sink_prefix() {
    use std::{ffi::c_void, ptr};

    #[repr(C)]
    struct HostSink {
        prefix: abi::PcmSink,
        credit: u32,
    }

    unsafe extern "C" fn audio(
        context: *mut c_void,
        _: u64,
        _: *const f32,
        count: usize,
        _: u32,
    ) -> usize {
        unsafe { *context.cast::<usize>() += count };
        count
    }

    // Keep the foreign record checks on the runtime path in optimized tests.
    let copy_prefix = std::hint::black_box(
        abi::PcmSink::from_host_prefix
            as unsafe fn(*const c_void) -> Result<Option<abi::PcmSink>, abi::Status>,
    );
    assert!(unsafe { copy_prefix(ptr::null()) }.unwrap().is_none());
    let mut transferred = 0usize;
    let mut sink = HostSink {
        prefix: abi::PcmSink {
            struct_size: (size_of::<abi::PcmSink>() - 1) as u32,
            abi_version: 1,
            context: ptr::from_mut(&mut transferred).cast(),
            audio: Some(audio),
            gap: None,
        },
        credit: 32,
    };
    let read = |sink: &HostSink| unsafe { copy_prefix(ptr::from_ref(sink).cast()) };
    assert!(matches!(read(&sink), Err(abi::Status::Invalid)));
    sink.prefix.struct_size = size_of::<HostSink>() as u32;
    sink.prefix.abi_version = 2;
    assert!(matches!(read(&sink), Err(abi::Status::Invalid)));
    sink.prefix.abi_version = 1;
    let copied = read(&sink).unwrap().unwrap();
    assert_eq!(copied.struct_size as usize, size_of::<abi::PcmSink>());
    assert!(copied.gap.is_none());
    let pcm = [0.25, -0.5];
    assert_eq!(
        unsafe { copied.audio.unwrap()(copied.context, 0, pcm.as_ptr(), pcm.len(), 0) },
        2
    );
    assert_eq!(transferred, 2);
}

unsafe extern "C" fn create(
    _: *const abi::RuntimeConfig,
    _: *mut *mut abi::Context,
) -> abi::Status {
    CALLS.fetch_add(1, Ordering::Relaxed);
    abi::Status::Failed
}
unsafe extern "C" fn destroy_context(_: *mut abi::Context) {}
unsafe extern "C" fn prepare(
    _: *mut abi::Context,
    _: *const abi::AccountConfig,
    _: *const abi::AccountSecrets,
    _: *mut *mut abi::Account,
) -> abi::Status {
    abi::Status::Failed
}
unsafe extern "C" fn stop(_: *mut abi::Account) -> abi::Status {
    abi::Status::Ok
}
unsafe extern "C" fn destroy(_: *mut abi::Account) {}

fn lifecycle() -> abi::Descriptor {
    abi::Descriptor {
        struct_size: size_of::<abi::Descriptor>() as u32,
        abi_version: 1,
        capability: *b"rptadv.echolink.v1\0\0\0\0\0\0",
        capabilities: 1,
        context_create: Some(create),
        context_destroy: Some(destroy_context),
        account_prepare: Some(prepare),
        account_activate: None,
        account_reconfigure: None,
        account_stop: Some(stop),
        account_destroy: Some(destroy),
        dial: None,
        validate_pending: None,
        peer_info: None,
        peer_attach: None,
        peer_stop: None,
        peer_detach: None,
        peer_wake: None,
        peer_set_deadline: None,
        peer_destroy: None,
        peer_read: None,
        peer_prepare_audio: None,
        peer_reset_encoder: None,
        peer_send_prepared: None,
        peer_elapsed_ms: None,
        peer_send_text: None,
        account_apply_prepared: None,
        account_observe: None,
        peer_observe: None,
    }
}

#[test]
fn partial_descriptor_fails_before_side_effect() {
    assert!(unsafe { Api::open(std::ptr::null()) }.is_err());
    let mut short = lifecycle();
    short.struct_size = 8;
    assert!(unsafe { Api::open(&short) }.is_err());
    for changed in 0..10 {
        let mut table = lifecycle();
        match changed {
            0 => table.abi_version = 2,
            1 => table.capability[0] = b'X',
            2 => table.context_create = None,
            3 => table.context_destroy = None,
            4 => table.account_prepare = None,
            5 => table.account_stop = None,
            6 => table.account_destroy = None,
            7 => table.capabilities = 2,
            8 => table.capabilities = 3,
            _ => table.capabilities = 0x8000_0001,
        }
        assert!(unsafe { Api::open(&table) }.is_err());
    }
    let table = lifecycle();
    let api = unsafe { Api::open(&table) }.unwrap();
    assert!(!api.network_available());
    assert_eq!(CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(
        unsafe { api.table().context_create.unwrap()(std::ptr::null(), std::ptr::null_mut()) },
        abi::Status::Failed
    );
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
}

#[test]
fn runtime_resource_tail_preserves_the_three_word_lifecycle_prefix() {
    use std::mem::offset_of;
    let config = abi::RuntimeConfig {
        gsm_library: abi::ByteSpan {
            data: b"gsm.so".as_ptr(),
            length: 6,
        },
        speex_library: abi::ByteSpan::default(),
        jitter_library: abi::ByteSpan {
            data: b"jitter.so".as_ptr(),
            length: 9,
        },
        ..Default::default()
    };
    assert_eq!(offset_of!(abi::RuntimeConfig, worker_threads), 8);
    assert_eq!(offset_of!(abi::RuntimeConfig, gsm_library), 16);
    assert_eq!(offset_of!(abi::RuntimeConfig, speex_library), 32);
    assert_eq!(offset_of!(abi::RuntimeConfig, jitter_library), 48);
    assert_eq!(config.struct_size, 64);
    let words = unsafe { std::slice::from_raw_parts(std::ptr::from_ref(&config).cast::<u32>(), 3) };
    assert_eq!(words, [64, 1, 0]);
}

#[test]
fn lifecycle_prefix_does_not_require_the_new_qso_destruction_tail() {
    let mut table = lifecycle();
    table.struct_size = std::mem::offset_of!(abi::Descriptor, peer_destroy) as u32;
    let api = unsafe { Api::open(&table) }.unwrap();
    assert!(!api.network_available());
    assert!(api.table().peer_destroy.is_none());
}

#[test]
fn incoming_qso_transfer_has_an_explicit_writable_ownership_acknowledgement() {
    let mut taken = 0_u32;
    let event = abi::Event {
        struct_size: size_of::<abi::Event>() as u32,
        kind: 1,
        qso: std::ptr::null_mut(),
        generation: 9,
        status: abi::Status::Pending,
        taken: &mut taken,
    };
    assert_eq!(std::mem::offset_of!(abi::Event, taken), 32);
    assert_eq!(taken, 0);
    unsafe { event.taken.write(1) };
    assert_eq!(taken, 1);
}
