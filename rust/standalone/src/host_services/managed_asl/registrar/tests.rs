use super::*;
use rptadv_station_ipc::{Channel, service_uid};
use serde_json::json;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use tokio::net::UnixListener;
use uuid::Uuid;

fn id() -> RegistrarIdentity {
    RegistrarIdentity {
        station: [1; 16],
        account: [2; 16],
        record_version: [3; 16],
        attempt: NonZeroU64::MIN,
    }
}

fn prepare(target: &Gateway) -> ManagedRegistrar {
    ManagedRegistrar::prepare_for(
        Some(target),
        id(),
        NonZeroU64::new(716701).unwrap(),
        Some("https://127.0.0.1:1/"),
        NonZeroU16::new(4569).unwrap(),
        60,
        Some("fixture-only"),
    )
    .unwrap()
}

#[test]
fn the_station_requires_an_explicit_role_and_a_complete_credential() {
    assert!(select(None).unwrap().is_none());
    assert!(select(Some("1".into())).unwrap().is_some());
    assert!(select(Some("true".into())).is_err());
    let gateway = Gateway::systemd_registration();
    for (endpoint, seconds, password) in [
        (None, 60, Some("fixture")),
        (Some("http://127.0.0.1/"), 60, Some("fixture")),
        (Some("https://127.0.0.1/"), 60, None),
        (Some("https://127.0.0.1/"), 60, Some("")),
        (Some("https://127.0.0.1/"), 60, Some(&"x".repeat(4097))),
        (Some("https://127.0.0.1/"), 29, Some("fixture")),
    ] {
        assert!(
            ManagedRegistrar::prepare_for(
                Some(&gateway),
                id(),
                NonZeroU64::MIN,
                endpoint,
                NonZeroU16::MIN,
                seconds,
                password
            )
            .is_none()
        );
    }
    let mut dormant = prepare(&gateway);
    assert_eq!(dormant.state(), RegistrarState::Dormant);
    assert!(dormant.withdraw());
    assert!(dormant.start().is_err());
}

async fn station(socket: &UnixListener, mode: &str, attempt: u64, authorized: Arc<AtomicBool>) {
    let stream = socket.accept().await.unwrap().0;
    let mut channel = Channel::<8192>::negotiate(stream, service_uid())
        .await
        .unwrap();
    let worker = Uuid::new_v4();
    channel
        .send(&json!({"worker":worker,"role":if mode=="role"{"dial"}else{"registration"}}))
        .await
        .unwrap();
    if mode == "role" {
        assert!(channel.receive().await.is_err());
        return;
    }
    let request = channel.receive().await.unwrap();
    let grant = &request["grant"];
    assert_eq!(grant["generation"], attempt);
    assert_eq!(grant["port_id"], json!(Uuid::from_bytes(id().station)));
    assert_eq!(grant["account_id"], json!(Uuid::from_bytes(id().account)));
    assert_eq!(grant["worker"], json!(worker));
    assert_eq!(
        request,
        json!({"op":"prepare_registration","grant":grant,"account":{
            "node":716701,"port":4569,"codecs":[],"registrar":{
                "url":"https://127.0.0.1:1/","interval_s":60,
                "record_version":Uuid::from_bytes(id().record_version),"credential_b64":"Zml4dHVyZS1vbmx5"
            }
        }})
    );
    channel
        .send(&json!({"grant":grant,"state":"prepared"}))
        .await
        .unwrap();
    assert_eq!(
        channel.receive().await.unwrap(),
        json!({"op":"activate","grant":grant})
    );
    if mode == "lost" {
        return;
    }
    channel
        .send(&json!({"grant":grant,"state":"active","registration":"pending"}))
        .await
        .unwrap();
    if mode == "live" || mode == "lost-status" {
        assert_eq!(
            channel.receive().await.unwrap(),
            json!({"op":"observe","grant":grant})
        );
        if mode == "lost-status" {
            return;
        }
        channel
            .send(&json!({"grant":grant,"state":"active","registration":"registered"}))
            .await
            .unwrap();
    }
    assert_eq!(
        channel.receive().await.unwrap(),
        json!({"op":"withdraw","grant":grant})
    );
    while !authorized.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let mut receipt = json!({"grant":grant,"state":"withdrawn"});
    if mode == "stale" {
        receipt["grant"]["generation"] = json!(2);
    }
    channel.send(&receipt).await.unwrap();
}

#[tokio::test]
async fn the_original_credential_is_fenced_until_exact_confirmation_before_replacement() {
    for mode in ["role", "lost", "stale", "live", "lost-status"] {
        let path = std::env::temp_dir().join(format!("asl-register-{}", Uuid::new_v4().simple()));
        let socket = UnixListener::bind(&path).unwrap();
        let target = Gateway::test_listener(path.clone());
        let allow = Arc::new(AtomicBool::new(false));
        let release = allow.clone();
        let server = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(12), async {
                station(&socket, mode, 1, allow.clone()).await;
                if mode == "live" {
                    station(&socket, "replacement", 2, allow).await;
                }
            })
            .await
            .unwrap();
        });
        tokio::task::spawn_blocking(move || {
            let mut original = prepare(&target);
            let mut until = Instant::now() + Duration::from_secs(9);
            let start = original.start();
            if mode == "role" || mode == "lost" {
                assert!(start.is_err());
                assert_eq!(original.withdraw(), mode == "role");
                return;
            }
            assert!(start.is_ok());
            assert!(original.start().is_err());
            assert_eq!(original.state(), RegistrarState::Pending);
            if mode == "lost-status" {
                while original.state() != RegistrarState::Withdrawn {
                    assert!(Instant::now() < until);
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(!original.withdraw());
                return;
            }
            if mode == "live" {
                while original.state() != RegistrarState::Registered {
                    assert!(Instant::now() < until);
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            for _ in 0..6 {
                assert!(!original.withdraw());
                assert_eq!(original.state(), RegistrarState::Withdrawn);
                std::thread::sleep(Duration::from_millis(10));
            }
            release.store(true, Ordering::Release);
            if mode == "stale" {
                std::thread::sleep(Duration::from_millis(100));
                assert!(!original.withdraw());
                return;
            }
            until = Instant::now() + Duration::from_secs(3);
            while !original.withdraw() {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(2));
            }
            let mut next = original.replacement(NonZeroU64::new(2).unwrap());
            assert_eq!(next.state(), RegistrarState::Dormant);
            next.start().unwrap();
            assert_eq!(original.state(), RegistrarState::Withdrawn);
            while !next.withdraw() {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(2));
            }
        })
        .await
        .unwrap();
        server.await.unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn cancellation_before_authorization_withdraws_a_late_preparation_without_activation() {
    let path = std::env::temp_dir().join(format!("asl-late-{}", Uuid::new_v4().simple()));
    let socket = UnixListener::bind(&path).unwrap();
    let target = Gateway::test_listener(path.clone());
    let ManagedRegistrar::Remote(mut remote) = prepare(&target) else {
        panic!()
    };
    assert!(remote.start(Duration::ZERO).is_err());
    assert!(!remote.withdraw());
    report(&remote.state, RegistrarState::Registered);
    assert_eq!(*remote.state.lock().unwrap(), RegistrarState::Withdrawn);
    let stream = socket.accept().await.unwrap().0;
    let mut channel = Channel::<8192>::negotiate(stream, service_uid())
        .await
        .unwrap();
    channel
        .send(&json!({"worker":Uuid::new_v4(),"role":"registration"}))
        .await
        .unwrap();
    let request = channel.receive().await.unwrap();
    let grant = &request["grant"];
    channel
        .send(&json!({"grant":grant,"state":"prepared"}))
        .await
        .unwrap();
    assert_eq!(
        channel.receive().await.unwrap(),
        json!({"op":"withdraw","grant":grant})
    );
    channel
        .send(&json!({"grant":grant,"state":"withdrawn"}))
        .await
        .unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while !remote.withdraw() {
        assert!(Instant::now() < until);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn startup_checks_registration_selection_before_installing_any_callbacks() {
    const KEY: &str = "RPT_ADVANCED_ASL_REGISTER_GATEWAY";
    const TEST: &str = "RPT_ADVANCED_ASL_REGISTRATION_TEST";
    if let Some(mode) = std::env::var_os(TEST) {
        let mut host = crate::host_services::HostServicesOwner::new(None).unwrap();
        let result = host.install_asl();
        if mode == "1" {
            result.unwrap();
            let owner = ManagedRegistrar::prepare(
                id(),
                NonZeroU64::MIN,
                Some("https://127.0.0.1:1/"),
                NonZeroU16::MIN,
                60,
                Some("fixture"),
            )
            .unwrap();
            assert!(matches!(owner, ManagedRegistrar::Remote(_)));
            assert!(host.join_asl());
        } else {
            assert_eq!(result, Err(RuntimeError::Start));
            assert!(host.context.asl.is_none());
        }
        return;
    }
    for setting in ["1", "invalid"] {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(
                concat!(
                    module_path!(),
                    "::startup_checks_registration_selection_before_installing_any_callbacks"
                )
                .split_once("::")
                .unwrap()
                .1,
            )
            .env(KEY, setting)
            .env(TEST, setting)
            .status()
            .unwrap();
        assert!(child.success());
    }
}
