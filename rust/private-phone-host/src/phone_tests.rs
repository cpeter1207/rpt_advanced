//! Validate the prepared private account before any provider can register it.
use super::*;
#[cfg(feature = "native-fixtures")]
use crate::accounts::Route;

fn sip_row() -> AccountRow<'static> {
    AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 3,
        protocol: Protocol::Sip,
        server: "registrar.fixture.invalid",
        port: 5060,
        username: "desk",
        credential: b"fixture-only",
        jitter_ms: [20, 60, 120],
    }
}

#[test]
fn a_rejected_configuration_cannot_prepare_a_transport_account() {
    let overlong = "a".repeat(256);
    let cases = [
        (
            "nil port",
            AccountRow {
                port_id: [0; 16],
                ..sip_row()
            },
        ),
        (
            "nil account",
            AccountRow {
                account_id: [0; 16],
                ..sip_row()
            },
        ),
        (
            "same IDs",
            AccountRow {
                account_id: [1; 16],
                ..sip_row()
            },
        ),
        (
            "zero generation",
            AccountRow {
                generation: 0,
                ..sip_row()
            },
        ),
        (
            "zero port",
            AccountRow {
                port: 0,
                ..sip_row()
            },
        ),
        (
            "empty authority",
            AccountRow {
                server: "",
                ..sip_row()
            },
        ),
        (
            "overlong authority",
            AccountRow {
                server: &overlong,
                ..sip_row()
            },
        ),
        (
            "unexpected URI routing",
            AccountRow {
                server: "registrar.fixture.invalid;transport=tcp",
                ..sip_row()
            },
        ),
        (
            "empty user",
            AccountRow {
                username: "",
                ..sip_row()
            },
        ),
        (
            "overlong user",
            AccountRow {
                username: &overlong,
                ..sip_row()
            },
        ),
        (
            "control in user",
            AccountRow {
                username: "desk\u{1}",
                ..sip_row()
            },
        ),
        (
            "unsafe Digest user",
            AccountRow {
                username: "desk:2",
                ..sip_row()
            },
        ),
        (
            "whitespace in Digest user",
            AccountRow {
                username: "two desks",
                ..sip_row()
            },
        ),
        (
            "empty credential",
            AccountRow {
                credential: b"",
                ..sip_row()
            },
        ),
        (
            "overlong credential",
            AccountRow {
                credential: &[b'x'; 4097],
                ..sip_row()
            },
        ),
        (
            "nontext credential",
            AccountRow {
                credential: b"\xff",
                ..sip_row()
            },
        ),
        (
            "embedded terminator",
            AccountRow {
                credential: b"test\0end",
                ..sip_row()
            },
        ),
        (
            "unsafe Digest credential",
            AccountRow {
                credential: b"test:phone",
                ..sip_row()
            },
        ),
        (
            "initial below minimum",
            AccountRow {
                jitter_ms: [70, 60, 120],
                ..sip_row()
            },
        ),
        (
            "maximum below initial",
            AccountRow {
                jitter_ms: [20, 60, 50],
                ..sip_row()
            },
        ),
    ];
    for (label, row) in cases {
        assert!(
            matches!(PreparedAccount::copy(row), Err(Error::Input)),
            "{label}"
        );
    }
}

#[test]
fn reuse_requires_the_same_transport_identity_but_allows_jitter_changes() {
    let account = PreparedAccount::copy(sip_row()).unwrap();
    let changed_jitter = PreparedAccount::copy(AccountRow {
        jitter_ms: [10, 40, 80],
        ..sip_row()
    })
    .unwrap();
    assert_eq!(changed_jitter.jitter_ms(), [10, 40, 80]);
    assert!(account.same_registration(&changed_jitter));
    for changed in [
        AccountRow {
            port_id: [4; 16],
            ..sip_row()
        },
        AccountRow {
            account_id: [4; 16],
            ..sip_row()
        },
        AccountRow {
            generation: 4,
            ..sip_row()
        },
        AccountRow {
            protocol: Protocol::Iax2,
            ..sip_row()
        },
        AccountRow {
            server: "second.fixture.invalid",
            ..sip_row()
        },
        AccountRow {
            port: 5061,
            ..sip_row()
        },
        AccountRow {
            username: "other",
            ..sip_row()
        },
        AccountRow {
            credential: b"different-fixture-secret",
            ..sip_row()
        },
    ] {
        assert!(!account.same_registration(&PreparedAccount::copy(changed).unwrap()));
    }
}

#[test]
#[cfg(feature = "native-fixtures")]
fn sip_addresses_preserve_literal_identity_and_only_route_to_usable_endpoints() {
    let account = Arc::new(
        PreparedAccount::copy(AccountRow {
            server: "[2001:0db8::5]",
            username: "desk-1_é+",
            ..sip_row()
        })
        .unwrap(),
    );
    assert_eq!(account.username(), "desk-1_é+");
    assert_eq!(account.sip_uri(None), "sip:[2001:db8::5]:5060");
    assert_eq!(
        account.sip_uri(Some(account.username())),
        "sip:desk-1_%C3%A9%2B@[2001:db8::5]:5060"
    );
    let valid = "[2001:db8::10]:5060".parse().unwrap();
    let route = Route::new(Arc::clone(&account), valid).unwrap();
    assert_eq!(route.remote(), valid);
    assert_eq!(route.generation(), account.generation());
    for unusable in ["[2001:db8::10]:5061", "[::]:5060", "[ff02::1]:5060"] {
        assert!(Route::new(Arc::clone(&account), unusable.parse().unwrap()).is_none());
    }
}

#[test]
#[cfg(feature = "native-fixtures")]
fn native_preparation_keeps_the_account_inert_until_activation() {
    use std::{
        path::PathBuf,
        thread,
        time::{Duration, Instant},
    };

    let path = std::env::var_os("RPTADV_SIP_TEST_PROVIDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| "librptadv_sip_adapter.so.2".into());
    let provider = unsafe { Provider::load(&path) }.unwrap();
    let row = PreparedAccount::copy(AccountRow {
        server: "127.0.0.1",
        ..sip_row()
    })
    .unwrap();
    let wrong_protocol = PreparedAccount::copy(AccountRow {
        protocol: Protocol::Iax2,
        ..sip_row()
    })
    .unwrap();
    let route = "127.0.0.1:5060".parse().unwrap();
    assert!(matches!(
        wrong_protocol.open_sip(&provider, route),
        Err(SipError::Contract)
    ));
    assert!(matches!(
        row.open_sip(&provider, "127.0.0.1:5061".parse().unwrap()),
        Err(SipError::Contract)
    ));
    let account = row.open_sip(&provider, route).unwrap();
    assert_eq!(account.status().unwrap().state, 0);
    account.shutdown().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while account.status().unwrap().state != 7 {
        assert!(
            Instant::now() < deadline,
            "prepared SIP account did not stop"
        );
        account.service().unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    account.destroy().unwrap();
}
