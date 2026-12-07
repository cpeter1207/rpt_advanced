//! Native listener receipts preserve complete endpoint and call identity.
use super::*;

type NativeCall = abi::rptadv_iax2_provider_call_receipt_v1;

const EMPTY: abi::rptadv_iax2_endpoint_v1 = abi::rptadv_iax2_endpoint_v1 {
    family: 0,
    port: 0,
    address: [0; 16],
    flowinfo: 0,
    scope_id: 0,
};

fn loopback_v4() -> abi::rptadv_iax2_endpoint_v1 {
    let mut value = EMPTY;
    value.family = 4;
    value.port = 4_569;
    value.address[..4].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    value
}

fn call() -> NativeCall {
    let mut native = empty_call_receipt();
    native.abi_version = 1;
    native.account_generation = 7;
    native.call_generation = 19;
    native.format = 4;
    native.local_call = 2;
    native.remote_call = 3;
    native.local = loopback_v4();
    native.remote = native.local;
    native
}

#[test]
fn receipt_keeps_scoped_ipv6_endpoints_and_exact_call_numbers() {
    let mut native = call();
    native.local_call = 1;
    native.remote_call = 32_767;
    let address: Ipv6Addr = "fe80::f".parse().unwrap();
    native.remote = abi::rptadv_iax2_endpoint_v1 {
        family: 6,
        port: 16_384,
        address: address.octets(),
        flowinfo: 5,
        scope_id: 3,
    };
    let receipt = call_receipt(native, 7).unwrap();
    assert_eq!(
        (receipt.account_generation, receipt.call_generation),
        (7, 19)
    );
    assert_eq!((receipt.local_call, receipt.remote_call), (1, 32_767));
    assert_eq!(receipt.format, 4);
    assert_eq!(
        receipt.local,
        "127.0.0.1:4569".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(
        receipt.remote,
        SocketAddr::V6(SocketAddrV6::new(address, 16_384, 5, 3))
    );
    assert_eq!(endpoint(EMPTY), Ok(None));
}

#[test]
fn receipt_requires_endpoints_and_the_current_account_generation() {
    let mut valid = call();

    let invalid: [fn(&mut NativeCall); 10] = [
        |receipt| receipt.struct_size -= 1,
        |receipt| receipt.abi_version = 0,
        |receipt| receipt.account_generation -= 1,
        |receipt| receipt.call_generation = 0,
        |receipt| receipt.format = 6,
        |receipt| receipt.local_call = 0,
        |receipt| receipt.remote_call = 32_768,
        |receipt| receipt.reserved = 1,
        |receipt| receipt.local = EMPTY,
        |receipt| receipt.remote = EMPTY,
    ];
    for mutate in invalid {
        let mut native = valid;
        mutate(&mut native);
        assert_eq!(call_receipt(native, 7), Err(IaxError::Operation));
    }
    valid.account_generation = 0;
    assert_eq!(call_receipt(valid, 0), Err(IaxError::Operation));
}

#[test]
fn receipt_rejects_ambiguous_or_incomplete_endpoint_records() {
    type Endpoint = abi::rptadv_iax2_endpoint_v1;
    let invalid_absent: [fn(&mut Endpoint); 4] = [
        |value| value.port = 1,
        |value| value.address[0] = 1,
        |value| value.flowinfo = 1,
        |value| value.scope_id = 1,
    ];
    for mutate in invalid_absent {
        let mut value = EMPTY;
        mutate(&mut value);
        assert_eq!(endpoint(value), Err(IaxError::Operation));
    }

    let invalid_address: [fn(&mut Endpoint); 6] = [
        |value| value.port = 0,
        |value| value.address[4] = 1,
        |value| value.flowinfo = 1,
        |value| value.scope_id = 1,
        |value| value.family = 5,
        |value| {
            value.family = 6;
            value.port = 0;
        },
    ];
    for mutate in invalid_address {
        let mut value = loopback_v4();
        mutate(&mut value);
        assert_eq!(endpoint(value), Err(IaxError::Operation));
    }
}
