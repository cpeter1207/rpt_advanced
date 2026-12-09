//! Native provider receipts must match both the selected registration and the listener.
use super::*;
use std::net::UdpSocket;

const RELEASED_IAX: &str = "librptadviax2.so.2";
const RELEASED_G711: &str = "librptadv_codec_g711.so.1";

fn account_route(remote: SocketAddr, jitter_ms: [u32; 3]) -> Arc<Route> {
    let profile = crate::phone::PreparedAccount::copy(crate::phone::AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 17,
        protocol: crate::phone::Protocol::Iax2,
        server: "127.0.0.1",
        port: remote.port(),
        username: "native-account",
        credential: b"fixture-only",
        jitter_ms,
    })
    .unwrap();
    Arc::new(Route::new(Arc::new(profile), remote).unwrap())
}

#[test]
fn private_listener_requires_a_native_registration_before_it_accepts_any_call() {
    let remote = UdpSocket::bind("127.0.0.1:0").unwrap();
    let route = account_route(remote.local_addr().unwrap(), [20, 40, 100]);
    let client = IaxClient::open(Path::new(RELEASED_IAX), Path::new(RELEASED_G711)).unwrap();

    let competing = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = competing.local_addr().unwrap();
    assert!(matches!(
        Listener::bind(client.clone(), Arc::clone(&route), address),
        Err(IaxError::Bind)
    ));
    drop(competing);
    let mut listener = Listener::bind(client, route, address).unwrap();
    assert!(matches!(
        UdpSocket::bind(address),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse
    ));

    assert!(listener.registered().is_none());
    // The unrelated UDP socket is not an IAX registrar and can never grant account ownership.
    assert!(listener.register(false, 100).is_err());
    assert!(listener.registered().is_none());
    assert!(listener.dial("123").is_err());
    assert!(listener.poll().unwrap().is_none());
}

impl IaxClient {
    pub(crate) fn omit_optional_dial_extension_for_test(&mut self) {
        let owner = Arc::get_mut(&mut self.0).expect("test owns the opened provider");
        assert!(owner.provider_dial.take().is_some());
    }

    pub(crate) fn use_legacy_executor_for_test(&mut self) {
        let mut legacy = executor_descriptor(self);
        legacy.struct_size = std::mem::offset_of!(
            abi::rptadv_iax2_async_descriptor_v1,
            peer_configure_private_jitter
        ) as u32;
        let owner = Arc::get_mut(&mut self.0).expect("test owns the opened provider");
        // The released prefix is backed by this owner's live native callbacks.
        owner.executor = unsafe { executor::Executor::new(ptr::from_ref(&legacy).cast()) }.unwrap();
    }
}

fn executor_descriptor(client: &IaxClient) -> abi::rptadv_iax2_async_descriptor_v1 {
    type Descriptor = abi::rptadv_iax2_async_descriptor_v1;
    // SAFETY: the pinned provider exports this descriptor; the client retains its library.
    unsafe {
        let query = client
            .0
            ._library
            .get::<unsafe extern "C" fn() -> *const Descriptor>(
                b"rptadv_iax2_async_descriptor_v1\0",
            )
            .unwrap();
        let raw = query();
        assert!(!raw.is_null());
        assert!((*raw).struct_size as usize >= size_of::<Descriptor>());
        raw.read()
    }
}

#[test]
fn released_iax_tables_reject_each_missing_required_callback() {
    let client = IaxClient::open(Path::new(RELEASED_IAX), Path::new(RELEASED_G711)).unwrap();
    let server = client.0.server;
    let api = client.0.api;
    let dial = client
        .0
        .provider_dial
        .expect("released asynchronous provider dial");

    macro_rules! rejects_missing {
        ($table:expr, $admit:ident, $($callback:ident),+ $(,)?) => {
            $(
                let mut missing = $table;
                missing.$callback = None;
                assert_eq!(
                    $admit(&missing),
                    Err(IaxError::IncompatibleAdapter),
                    "missing {}",
                    stringify!($callback)
                );
            )+
        };
    }

    let check_client =
        |candidate: &ClientDescriptor| validate_required_operations(candidate, &server);
    let check_server = |candidate: &ServerDescriptor| validate_required_operations(&api, candidate);

    // Remove only nullable fields in independent copies. The admitted client stays live.
    rejects_missing!(
        api,
        check_client,
        open_catalog,
        close_catalog,
        destroy,
        hangup,
        send_digit,
        sample_rate_hz,
        prepare_audio,
        elapsed_ms,
        reset_encoder,
        poll_timed,
        send_prepared_audio_timed,
        retire_egress,
    );
    rejects_missing!(
        server,
        check_server,
        bind,
        destroy,
        configure_accounts,
        register_account,
        poll_accounts,
        dial_provider_account,
    );
    let check_dial = |table: &ProviderDialDescriptor| {
        unsafe { checked_provider_dial(ptr::from_ref(table)) }.map(|_| ())
    };
    rejects_missing!(dial, check_dial, begin, poll, cancel);
    let other_version = ProviderDialDescriptor {
        abi_version: 2,
        ..dial
    };
    assert_eq!(
        check_dial(&other_version),
        Err(IaxError::IncompatibleAdapter)
    );
}

#[test]
fn released_iax_catalog_rejects_a_directory_without_a_codec() {
    assert_eq!(
        IaxClient::open(Path::new(RELEASED_IAX), &std::env::temp_dir()).err(),
        Some(IaxError::Codec)
    );
}

#[test]
fn iax_descriptor_admission_requires_the_right_provider_and_complete_pointer_slots() {
    let codec = Path::new(RELEASED_G711);
    assert_eq!(
        IaxClient::open(&std::env::temp_dir(), codec).err(),
        Some(IaxError::Load)
    );
    assert_eq!(
        IaxClient::open(codec, codec).err(),
        Some(IaxError::MissingSymbol)
    );
    // An unrelated released provider has no optional IAX dial extension.
    let other_provider = unsafe { libloading::Library::new(codec) }.unwrap();
    assert!(matches!(
        unsafe { load_provider_dial(&other_provider) },
        Ok(None)
    ));
    let client = IaxClient::open(Path::new(RELEASED_IAX), codec).unwrap();
    let api = client.0.api;
    let minimum = std::mem::offset_of!(ClientDescriptor, retire_egress);
    let capability = *b"rptadv.iax2.v2\0\0";
    // Each table is a complete native copy. The declared optional tail can
    // be absent, but it may only contain complete callback pointer slots.
    let checked = |table: &ClientDescriptor| unsafe {
        descriptor_prefix(ptr::from_ref(table), minimum, ABI_VERSION, capability)
    };
    let mut prefix = api;
    prefix.struct_size = minimum as u32;
    assert!(checked(&api).is_ok());
    assert!(checked(&prefix).is_ok());
    let mut other_abi = api;
    other_abi.abi_version += 1;
    let mut other_kind = api;
    other_kind.capability = *b"rptadv.iaxsrv2\0\0";
    let mut short = prefix;
    short.struct_size -= 1;
    let mut partial = prefix;
    partial.struct_size += 1;
    for table in [other_abi, other_kind, short, partial] {
        assert!(matches!(
            checked(&table),
            Err(IaxError::IncompatibleAdapter)
        ));
    }
    assert!(matches!(
        unsafe {
            descriptor_prefix::<ClientDescriptor>(ptr::null(), minimum, ABI_VERSION, capability)
        },
        Err(IaxError::IncompatibleAdapter)
    ));
}

#[test]
fn private_listener_admits_jitter_policies_supported_by_each_released_executor_prefix() {
    type Descriptor = abi::rptadv_iax2_async_descriptor_v1;
    let mut client = IaxClient::open(Path::new(RELEASED_IAX), Path::new(RELEASED_G711)).unwrap();
    let mut descriptor = executor_descriptor(&client);
    let absent = unsafe { executor::Executor::new(ptr::null()) };
    assert!(matches!(absent, Err(executor::Error::Descriptor)));
    // The released alpha6 table ended at peer_observe, before wake and deadline support.
    descriptor.struct_size = std::mem::offset_of!(Descriptor, peer_wake) as u32;
    // SAFETY: the live provider backs every callback and the copy includes the whole prefix.
    let legacy = unsafe { executor::Executor::new(ptr::from_ref(&descriptor).cast()) };
    assert!(matches!(legacy, Err(executor::Error::Descriptor)));

    // An unsupported capability/version or unavailable required callback never
    // gets as far as creating the runtime. Keep every field in owned storage.
    let mut current = descriptor;
    current.struct_size = size_of::<Descriptor>() as u32;
    let mut other_version = current;
    other_version.abi_version = 2;
    let mut other_capability = current;
    other_capability.capability = *b"rptadv.iaxother\0";
    let mut missing_wake = current;
    missing_wake.peer_wake = None;
    for unsupported in [other_version, other_capability, missing_wake] {
        let rejected = unsafe { executor::Executor::new(ptr::from_ref(&unsupported).cast()) };
        assert!(matches!(rejected, Err(executor::Error::Descriptor)));
    }

    let remote = UdpSocket::bind("127.0.0.1:0").unwrap();
    let local = "127.0.0.1:0".parse().unwrap();
    for (extent, configured, live) in [
        (
            std::mem::offset_of!(Descriptor, peer_configure_private_jitter),
            false,
            false,
        ),
        (
            std::mem::offset_of!(Descriptor, peer_set_private_jitter),
            true,
            false,
        ),
        (size_of::<Descriptor>(), true, true),
    ] {
        descriptor.struct_size = extent as u32;
        // SAFETY: each complete published prefix fits in the copied table; its callbacks
        // still belong to the live client library. No listener spans an executor change.
        Arc::get_mut(&mut client.0).unwrap().executor =
            unsafe { executor::Executor::new(ptr::from_ref(&descriptor).cast()) }.unwrap();
        assert_eq!(client.supports_live_policy(), live);
        for (delays, admitted) in [([20, 40, 100], true), ([30, 85, 140], configured)] {
            let route = account_route(remote.local_addr().unwrap(), delays);
            let listener = Listener::bind(client.clone(), route, local);
            if admitted {
                assert!(listener.unwrap().registered().is_none());
            } else {
                assert!(matches!(listener, Err(IaxError::IncompatibleAdapter)));
            }
        }
    }
}
