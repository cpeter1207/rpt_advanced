//! One genuine bidirectional native PCM attachment. Tests explicitly drive the two
//! pumps so admission, delivery and disposition are separate observable events.
use super::*;
use crate::phone::{AccountRow, PreparedAccount, Protocol};
use std::os::unix::net::UnixStream;

pub(crate) fn account(id: u8, protocol: Protocol) -> PreparedAccount {
    PreparedAccount::copy(AccountRow {
        port_id: [id; 16],
        account_id: [id + 16; 16],
        generation: 1,
        protocol,
        server: "127.0.0.1",
        port: 5060,
        username: "fixture",
        credential: b"fake-test-only",
        jitter_ms: [20, 40, 100],
    })
    .unwrap()
}

pub(crate) fn pair() -> (Worker, Audio, sdk::Pump, Audio) {
    let sdk = provider().unwrap();
    let grant = sdk::PcmGrant {
        station: [1; 16],
        worker: [2; 16],
        endpoint: [3; 16],
        generation: 1,
        downlink: 0,
        uplink: 0,
        rate: 8000,
        expires: now_ns() + 2_000_000_000,
    };
    let (a, b) = UnixStream::pair().unwrap();
    let offer = sdk.offer(a.as_fd(), &grant).unwrap();
    let (remote, output) = sdk.accept_offer(b.as_fd(), &grant).unwrap();
    let (local, input) = offer.confirm().unwrap();
    (Worker(local), input, remote, output)
}

pub(crate) fn turn(local: &mut Worker, remote: &mut sdk::Pump) {
    let now = now_ns();
    local.0.turn(now).unwrap();
    remote.turn(now).unwrap();
    local.0.turn(now).unwrap();
}
