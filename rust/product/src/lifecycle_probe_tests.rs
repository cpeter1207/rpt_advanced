//! Exercise the private socket with kernel peer credentials and the live station fixture.
use super::super::REFUSE_WORKER_START;
use super::*;
use crate::{
    fixture,
    lifecycle::{SKIP_TICKER_THREAD, tests as lifecycle},
    management::Observed,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::Shutdown,
    os::unix::{fs::MetadataExt, net::UnixStream},
    process::Command,
    sync::atomic::Ordering,
};

const HELLO: &str = r#"{"versions":[2,1]}"#;
const HEALTH: &str = r#"{"op":"health"}"#;

fn send(client: &mut UnixStream, body: &str) {
    client
        .write_all(&(body.len() as u32).to_be_bytes())
        .unwrap();
    client.write_all(body.as_bytes()).unwrap();
}

fn receive(client: &mut UnixStream) -> Value {
    let mut length = [0; 4];
    client.read_exact(&mut length).unwrap();
    let length = u32::from_be_bytes(length);
    assert!((1..=1024).contains(&length));
    let mut bytes = vec![0; length as usize];
    client.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn closed(client: &mut UnixStream) {
    let mut byte = [0; 1];
    match client.read(&mut byte) {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        outcome => panic!("expected closed stream, got {outcome:?}"),
    }
}

fn wait_for(ready: impl Fn() -> bool) {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            std::time::Instant::now() < until,
            "station probe startup timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn station_probe_is_an_optional_private_reader_of_live_station_health() {
    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    // SAFETY: the linked fixture descriptors remain live through the final stop.
    let engine = unsafe {
        lifecycle::fixture_engine(
            fixture::station::prepare(&[], &[]),
            fixture::host_descriptor(),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let temp = Command::new("mktemp").arg("-d").output().unwrap();
    assert!(temp.status.success());
    let directory = Path::new(std::str::from_utf8(&temp.stdout).unwrap().trim());
    let path = directory.join("station-probe.sock");
    let uid = fs::metadata(directory).unwrap().uid();
    let connect = || {
        let client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
    };
    let enabled = Some(OsStr::new("1"));
    let runtime = Some(directory.as_os_str());
    for (setting, actual) in [
        (None, runtime),
        (Some(OsStr::new("true")), runtime),
        (enabled, None),
        (enabled, Some(OsStr::new("/run/asterisk"))),
    ] {
        engine.start_channel_at(Endpoint::Probe, setting, actual, directory, uid);
        assert!(engine.jobs.lock().unwrap().is_empty());
        assert!(!path.exists());
    }
    fs::write(&path, b"not a socket").unwrap();
    engine.start_channel_at(Endpoint::Probe, enabled, runtime, directory, uid);
    wait_for(|| lifecycle::fixture_jobs_finished(&engine));
    assert_eq!(fs::read(&path).unwrap(), b"not a socket");
    fs::remove_file(&path).unwrap();
    REFUSE_WORKER_START.set(true);
    engine.start_channel_at(Endpoint::Probe, enabled, runtime, directory, uid);
    assert!(!path.exists());
    engine.start_channel_at(Endpoint::Probe, enabled, runtime, directory, uid);
    wait_for(|| UnixStream::connect(&path).is_ok());
    let recovery = directory.join("station-recovery.sock");
    engine.start_channel_at(
        Endpoint::Recovery(StationWriter::disconnected()),
        enabled,
        runtime,
        directory,
        uid,
    );
    wait_for(|| UnixStream::connect(&recovery).is_ok());
    let reload = directory.join("station-reload.sock");
    engine.start_channel_at(
        Endpoint::Reload(StationWriter::disconnected()),
        enabled,
        runtime,
        directory,
        uid,
    );
    wait_for(|| UnixStream::connect(&reload).is_ok());
    for (request, allowed) in [(r#"{"op":"desired"}"#, false), (r#"{"op":"boot"}"#, true)] {
        let mut client = UnixStream::connect(&reload).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        send(&mut client, HELLO);
        assert_eq!(receive(&mut client), json!({"version":1}));
        send(&mut client, request);
        if allowed {
            assert_eq!(receive(&mut client), json!({"error":"unavailable"}));
        }
        closed(&mut client);
    }
    let recovery_client = || {
        let mut client = UnixStream::connect(&recovery).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        send(&mut client, HELLO);
        assert_eq!(receive(&mut client), json!({"version":1}));
        client
    };
    let mut client = recovery_client();
    send(&mut client, HEALTH);
    closed(&mut client);
    let mut client = recovery_client();
    send(&mut client, r#"{"op":"desired"}"#);
    assert_eq!(receive(&mut client), json!({"error":"unavailable"}));
    closed(&mut client);
    let hello = || {
        let mut client = connect();
        send(&mut client, HELLO);
        assert_eq!(receive(&mut client), json!({"version":1}));
        client
    };

    for invalid in [
        HEALTH,
        "[]",
        r#"{"versions":[2]}"#,
        r#"{"versions":[1.1]}"#,
        r#"{"versions":[1],"versions":[1]}"#,
        r#"{"versions":[1],"uid":0}"#,
        "{",
    ] {
        let mut client = connect();
        send(&mut client, invalid);
        closed(&mut client);
    }
    for invalid in [
        HELLO,
        r#"{"op":"desired"}"#,
        r#"{"op":"apply_configuration"}"#,
        r#"{"op":"health","revision":"other"}"#,
        r#"{"op":"health","op":"health"}"#,
    ] {
        let mut client = hello();
        send(&mut client, invalid);
        closed(&mut client);
    }
    for bytes in [
        0_u32.to_be_bytes().as_slice(),
        &1025_u32.to_be_bytes(),
        &[0, 0],
        &[0, 0, 0, 4, b'{'],
    ] {
        let mut client = connect();
        client.write_all(bytes).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        closed(&mut client);
    }
    // A partial second request has no independent extension of the handshake timeout.
    let mut stalled = hello();
    stalled.write_all(&[0]).unwrap();
    let revision = "93e4ca1b-a938-4dd9-a042-5c94f1ea00dc";
    engine.management_state.fixture_observed(Observed {
        active_revision: Some(revision.into()),
        ..Observed::default()
    });
    closed(&mut stalled);
    let check = |ready: bool, revision: Option<&str>| {
        let mut client = hello();
        send(&mut client, &format!("{HEALTH: <1024}"));
        assert_eq!(
            receive(&mut client),
            json!({"ready":ready,"active_revision":revision})
        );
        closed(&mut client);
    };
    check(true, Some(revision));
    // A slow publication must not turn the probe into a blocking reader or
    // return a stale observation. Release the lock before any assertion.
    let mut busy = hello();
    let publication = engine.management_state.state.lock().unwrap();
    send(&mut busy, HEALTH);
    let outcome = busy.read(&mut [0]);
    drop(publication);
    assert_eq!(outcome.unwrap(), 0);
    check(true, Some(revision));
    engine.accepting.store(false, Ordering::Release);
    check(false, Some(revision));
    engine.accepting.store(true, Ordering::Release);
    engine.reloading.store(true, Ordering::Release);
    check(false, Some(revision));
    engine.reloading.store(false, Ordering::Release);
    engine.inhibit_modular();
    check(false, Some(revision));
    engine
        .management_state
        .fixture_observed(Observed::default());
    check(false, None);
    engine.management_state.fixture_observed(Observed {
        active_revision: Some("x".repeat(1024)),
        ..Observed::default()
    });
    let mut oversize = hello();
    send(&mut oversize, HEALTH);
    closed(&mut oversize);
    let mut pending = hello();
    let mut recovery_pending = recovery_client();
    assert_eq!(lifecycle::fixture_stop(), 0);
    closed(&mut pending);
    closed(&mut recovery_pending);
    assert!(!path.exists());
    assert!(!recovery.exists());
    assert!(!reload.exists());
    fs::remove_dir(directory).unwrap();
}

#[tokio::test]
async fn station_probe_authenticates_before_negotiating() {
    let (server, _client) = tokio::net::UnixStream::pair().unwrap();
    let other = server.peer_cred().unwrap().uid() ^ 1;
    let result = timeout(
        Duration::from_secs(2),
        Channel::<1024>::negotiate(server, other),
    )
    .await
    .expect("authorization waited for peer input");
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::PermissionDenied));
}
