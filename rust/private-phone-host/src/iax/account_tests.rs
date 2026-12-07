//! Native provider receipts must match both the selected registration and the listener.
use super::*;
use std::net::UdpSocket;

const RELEASED_IAX: &str = "librptadviax2.so.2";
const RELEASED_G711: &str = "librptadv_codec_g711.so.1";

#[test]
fn private_listener_requires_a_native_registration_before_it_accepts_any_call() {
    let remote = UdpSocket::bind("127.0.0.1:0").unwrap();
    let profile = crate::phone::PreparedAccount::copy(crate::phone::AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 17,
        protocol: crate::phone::Protocol::Iax2,
        server: "127.0.0.1",
        port: remote.local_addr().unwrap().port(),
        username: "native-account",
        credential: b"fixture-only",
        jitter_ms: [20, 40, 100],
    })
    .unwrap();
    let route = Arc::new(
        crate::accounts::Route::new(Arc::new(profile), remote.local_addr().unwrap()).unwrap(),
    );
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
    rejects_missing!(dial, validate_provider_dial_operations, begin, poll, cancel);
}

#[test]
fn released_iax_catalog_rejects_a_directory_without_a_codec() {
    assert_eq!(
        IaxClient::open(Path::new(RELEASED_IAX), &std::env::temp_dir()).err(),
        Some(IaxError::Codec)
    );
}
