//! A completed native echo call retains its registered socket, registrar and account generation.
use super::*;
use crate::calls::{echo_account_generation, echo_pbx};

fn endpoint(address: SocketAddr) -> abi::rptadv_iax2_endpoint_v1 {
    let SocketAddr::V4(address) = address else {
        panic!("this registrar fixture uses IPv4");
    };
    let mut octets = [0; 16];
    octets[..4].copy_from_slice(&address.ip().octets());
    abi::rptadv_iax2_endpoint_v1 {
        family: 4,
        port: address.port(),
        address: octets,
        flowinfo: 0,
        scope_id: 0,
    }
}

fn bytes(value: &str) -> abi::rptadv_iax2_bytes_v1 {
    abi::rptadv_iax2_bytes_v1 {
        data: value.as_ptr(),
        length: value.len(),
    }
}

unsafe extern "C" fn wideband_rate(_: *const c_void) -> u32 {
    16_000
}

fn check_admission(listener: &Listener, call: ProviderCall) {
    let registered = listener.registered().unwrap();
    let mut state = Admission {
        local: Some(registered.local),
        id: &listener.id,
        port: &listener.port,
        route: &listener.route,
        client: &listener.server._owner,
        call: None,
    };
    // Both ABI records consist of integer fields, arrays, and nullable byte views.
    let mut input: abi::rptadv_iax2_provider_incoming_v1 = unsafe { std::mem::zeroed() };
    input.struct_size = std::mem::size_of_val(&input) as u32;
    input.abi_version = 1;
    input.account = bytes(state.id);
    input.local_binding = bytes(state.port);
    input.username = bytes(state.route.account.username());
    input.receipt.struct_size = std::mem::size_of_val(&input.receipt) as u32;
    input.receipt.abi_version = 1;
    input.receipt.account_generation = call.receipt.account_generation;
    input.receipt.call_generation = call.receipt.call_generation;
    input.receipt.format = call.receipt.format;
    input.receipt.local_call = call.receipt.local_call;
    input.receipt.remote_call = call.receipt.remote_call;
    input.receipt.local = endpoint(call.receipt.local);
    input.receipt.remote = endpoint(call.receipt.remote);
    let context = ptr::from_mut(&mut state).cast();
    assert_eq!(unsafe { authorize(ptr::null_mut(), &input) }, -1);
    assert_eq!(unsafe { authorize(context, ptr::null()) }, -1);
    assert_eq!(
        unsafe { accept(ptr::null_mut(), &input, ptr::null_mut()) },
        -1
    );
    assert_eq!(unsafe { authorize(context, &input) }, 0);
    assert_eq!(unsafe { accept(context, &input, ptr::null_mut()) }, -1);

    let mut earlier_header = input;
    earlier_header.struct_size -= 1;
    let mut other_version = input;
    other_version.abi_version = 2;
    let mut other_account = input;
    other_account.account = bytes("other");
    let mut other_port = input;
    let different_port = uuid::Uuid::from_bytes([9; 16]).to_string();
    other_port.local_binding = bytes(&different_port);
    let mut missing_login = input;
    missing_login.username.data = ptr::null();
    let mut other_login = input;
    // Preserve the byte extent so account selection checks the actual name.
    let different_login = "x".repeat(input.username.length);
    other_login.username = bytes(&different_login);
    let mut retired = input;
    retired.receipt.account_generation -= 1;
    for rejected in [
        earlier_header,
        other_version,
        other_account,
        other_port,
        missing_login,
        other_login,
        retired,
    ] {
        assert_eq!(unsafe { authorize(context, &rejected) }, -1);
        assert_eq!(unsafe { accept(context, &rejected, ptr::null_mut()) }, -1);
    }

    let mut other_rate = IaxClient::open(
        Path::new("librptadviax2.so.2"),
        Path::new("librptadv_codec_g711.so.1"),
    )
    .unwrap();
    Arc::get_mut(&mut other_rate.0).unwrap().api.sample_rate_hz = Some(wideband_rate);
    state.client = &other_rate;
    // Zero transfers the genuine provider handle. Keep exactly one destructor even
    // if the assertion detects an unintended transfer.
    let call = std::mem::ManuallyDrop::new(call);
    let result = unsafe {
        accept(
            ptr::from_mut(&mut state).cast(),
            &input,
            call.peer.raw_handle(),
        )
    };
    assert_ne!(
        result, 0,
        "a wideband peer must not enter the private G.711 mix"
    );
    let call = std::mem::ManuallyDrop::into_inner(call);
    assert_eq!(result, -1);
    assert!(state.call.is_none());

    state.call = Some(call);
    let context = ptr::from_mut(&mut state).cast();
    assert_eq!(unsafe { authorize(context, &input) }, -1);
    assert_eq!(unsafe { accept(context, &input, ptr::null_mut()) }, -1);
}

#[test]
fn completed_echo_dials_require_their_current_registration_and_exact_transport() {
    use crate::phone::{AccountRow, PreparedAccount, Protocol};

    let (_first_pbx, first_port) = echo_pbx();
    let (_other_pbx, other_port) = echo_pbx();
    let client = IaxClient::open(
        Path::new("librptadviax2.so.2"),
        Path::new("librptadv_codec_g711.so.1"),
    )
    .unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], first_port));
    let sip = PreparedAccount::copy(AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 17,
        protocol: Protocol::Sip,
        server: "127.0.0.1",
        port: first_port,
        username: "fixture",
        credential: b"fixture-only",
        jitter_ms: [20, 40, 100],
    })
    .unwrap();
    let sip = Arc::new(Route::new(Arc::new(sip), address).unwrap());
    let iax = echo_account_generation(first_port, 17, [20, 40, 100]);
    let iax = Arc::new(Route::new(Arc::new(iax), address).unwrap());
    for (route, address) in [(sip, "127.0.0.1:0"), (iax, "[::1]:0")] {
        assert!(matches!(
            Listener::bind(client.clone(), route, address.parse().unwrap()),
            Err(IaxError::InvalidParameters)
        ));
    }

    let register = |port, generation| {
        let remote = SocketAddr::from(([127, 0, 0, 1], port));
        let profile = echo_account_generation(port, generation, [20, 40, 100]);
        let route = Arc::new(Route::new(Arc::new(profile), remote).unwrap());
        let mut listener =
            Listener::bind(client.clone(), route, "127.0.0.1:0".parse().unwrap()).unwrap();
        listener.register(false, 5_000).unwrap();
        listener
    };

    let mut first = register(first_port, 17);
    let mut other = register(other_port, 17);
    let first_registration = first.registered().unwrap();
    let other_registration = other.registered().unwrap();
    let first_socket = first_registration.local;
    let other_socket = other_registration.local;
    assert_ne!(first_socket, other_socket);

    // A failed provider poll must report failure without publishing an incoming call.
    unsafe extern "C" fn poll_failed(
        _: *mut c_void,
        _: u32,
        _: ServerAuthorize,
        _: ServerAccept,
        _: records::ProviderAuthorize,
        _: records::ProviderAccept,
        _: *mut c_void,
    ) -> i32 {
        -1
    }
    let real_poll = first.server.api.poll_accounts.replace(poll_failed);
    let failed = first.poll();
    first.server.api.poll_accounts = real_poll;
    assert!(matches!(failed, Err(IaxError::Operation)));
    assert_eq!(first.registered().unwrap().local, first_socket);

    assert_eq!(
        require_unchanged_socket(Some(first_registration), other_registration),
        Err(IaxError::Operation)
    );
    assert_eq!(
        require_unchanged_socket(Some(first_registration), first_registration),
        Ok(())
    );

    // Abandon one unclaimed native setup. The next Echo still uses the registered socket.
    drop(first.begin_dial("999").unwrap());
    let mut setup = first.begin_dial("999").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let first_call = loop {
        if let Some(call) = first.poll_dial(&mut setup).unwrap() {
            break call;
        }
        assert!(
            Instant::now() < deadline,
            "Echo did not complete the next dial"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    // A late cancellation cannot affect the peer already transferred from this setup.
    setup.cancel();
    assert_eq!(first_call.peer.sample_rate_hz(), 8_000);
    assert_eq!(first_call.receipt.local, first_socket);
    assert!(matches!(
        first.check_dial(first_call, other_socket),
        Err(IaxError::Rejected)
    ));
    let other_call = other.dial("999").unwrap();
    assert_eq!(other_call.receipt.remote, other.route.remote);
    assert!(matches!(
        first.check_dial(other_call, other_socket),
        Err(IaxError::Rejected)
    ));

    let withdrawn = first.dial("999").unwrap();
    let previous = first.dial("999").unwrap();
    first.register(true, 5_000).unwrap();
    assert!(matches!(
        first.check_dial(withdrawn, first_socket),
        Err(IaxError::Rejected)
    ));
    first.withdraw_local().unwrap();
    let old_request = dial_request(&first.id, first.route.generation(), "999");
    assert!(matches!(
        first.server.begin_provider_dial(&old_request),
        Err(IaxError::InvalidParameters)
    ));

    let mut successor = register(first_port, 18);
    assert_eq!(previous.receipt.account_generation, 17);
    assert!(matches!(
        successor.check_dial(previous, first_socket),
        Err(IaxError::Rejected)
    ));
    // A peer may be safely owned by the provider but unsuitable for this media chain.
    let registered = successor.registered().unwrap().local;
    let mut wideband = successor.dial("999").unwrap();
    wideband.peer.api.sample_rate_hz = Some(wideband_rate);
    assert!(matches!(
        successor.check_dial(wideband, registered),
        Err(IaxError::Rejected)
    ));

    let mut wideband = successor.dial("999").unwrap();
    wideband.peer.api.sample_rate_hz = Some(wideband_rate);
    let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
        .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
    let jitter = unsafe { crate::JitterProvider::load(Path::new(&path)) }.unwrap();
    assert!(matches!(
        Call::new(wideband, &successor.route, jitter, [20, 40, 100]),
        Err(crate::Error::Retired)
    ));

    let current = successor.dial("999").unwrap();
    assert_eq!(current.receipt.account_generation, 18);
    assert_eq!(current.receipt.local, successor.registered().unwrap().local);
    check_admission(&successor, current);
    let (receipt, _, _) = successor.registration.unwrap();
    let expired = Instant::now() - Duration::from_secs(1);
    successor.registration = Some((receipt, expired, expired));
    assert!(successor.refresh_due());
    assert!(successor.registered().is_none());
    assert!(matches!(
        successor.begin_dial("999"),
        Err(IaxError::Rejected)
    ));
    successor.register(true, 5_000).unwrap();
    other.register(true, 5_000).unwrap();
}
