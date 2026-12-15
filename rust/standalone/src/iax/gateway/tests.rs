use super::*;
use rptadv_station_ipc::service_uid;
use std::{
    num::{NonZeroU16, NonZeroU64},
    path::PathBuf,
};
use tokio::net::UnixListener;

struct Socket(UnixListener, PathBuf);
impl Drop for Socket {
    fn drop(&mut self) {
        std::fs::remove_file(&self.1).unwrap();
    }
}

fn fixture() -> (Socket, Gateway) {
    let mut owner = Gateway::systemd();
    assert_eq!(
        owner.path,
        PathBuf::from("/run/rpt-advanced-asl-gateway.sock")
    );
    assert_eq!((owner.uid, owner.pid), (0, 1));
    assert!(!owner.station.is_nil());
    owner.path = std::env::temp_dir().join(format!("asl-{}", Uuid::new_v4().simple()));
    owner.uid = service_uid();
    owner.pid = std::process::id().try_into().unwrap();
    let server = Socket(UnixListener::bind(&owner.path).unwrap(), owner.path.clone());
    (server, owner)
}

fn selected(port: u16) -> Authority {
    Authority {
        station: [1; 16],
        account: [2; 16],
        generation: NonZeroU64::new(52).unwrap(),
        wire: NonZeroU64::new(716701).unwrap(),
        port: NonZeroU16::new(port).unwrap(),
    }
}

fn registration(credential: &SecretBytes) -> Registration<'_> {
    Registration {
        endpoint: "https://127.0.0.1/",
        interval_s: 60,
        record_version: [3; 16],
        credential,
    }
}

impl Socket {
    async fn hello(&self, hello: Value) -> Channel<LIMIT> {
        let mut control = Channel::negotiate(self.0.accept().await.unwrap().0, service_uid())
            .await
            .unwrap();
        control.send(&hello).await.unwrap();
        control
    }
    async fn request(&self, station: Uuid, register: bool) -> (Channel<LIMIT>, Value) {
        let worker = Uuid::new_v4();
        let mut control = self.hello(json!({"worker":worker})).await;
        let body = control.receive().await.unwrap();
        let request = Uuid::parse_str(body["grant"]["request_id"].as_str().unwrap()).unwrap();
        assert!(!request.is_nil());
        let grant = json!({"worker":worker,"station":station,"request_id":request,
            "port_id":Uuid::from_bytes([1;16]),"account_id":Uuid::from_bytes([2;16]),"generation":52});
        let mut account = json!({"node":716701,"port":4569,"codecs":["ulaw","opus"]});
        if register {
            account["registrar"] = json!({"url":"https://127.0.0.1/","interval_s":60,
            "record_version":Uuid::from_bytes([3;16]),"credential_b64":STANDARD.encode(b"gateway-credential")});
        }
        assert_eq!(
            body,
            json!({"op":"prepare","grant":grant,"account":account})
        );
        (control, grant)
    }
}

async fn command(control: &mut Channel<LIMIT>, op: &str, grant: &Value) {
    assert_eq!(
        control.receive().await.unwrap(),
        json!({"op":op,"grant":grant})
    );
}

async fn select(owner: Gateway, register: bool) -> io::Result<Prepared> {
    let credential = SecretBytes::new(b"gateway-credential".to_vec());
    owner
        .prepare(
            selected(4569),
            &["ulaw".into(), "opus".into()],
            register.then(|| registration(&credential)),
        )
        .await
}

#[tokio::test]
async fn registration_is_distinct_from_listener_activation_and_requires_matching_terminal_receipt()
{
    let (server, owner) = fixture();
    let station = owner.station;
    let task = tokio::spawn(async move {
        for register in [true, false] {
            let (mut control, grant) = server.request(station, register).await;
            control
                .send(&json!({"grant":grant,"state":"prepared"}))
                .await
                .unwrap();
            for (op, state) in [
                ("activate", "pending"),
                ("observe", "registered"),
                ("observe", "retry"),
            ] {
                command(&mut control, op, &grant).await;
                control.send(&json!({"grant":grant,"state":"active","registration":if register{state}else{"off"}})).await.unwrap();
            }
            command(&mut control, "withdraw", &grant).await;
            control
                .send(&json!({"grant":grant,"state":"withdrawn"}))
                .await
                .unwrap();
        }
        let (mut control, grant) = server.request(station, false).await;
        control
            .send(&json!({"grant":grant,"state":"prepared"}))
            .await
            .unwrap();
        command(&mut control, "withdraw", &grant).await;
        control
            .send(&json!({"grant":grant,"state":"withdrawn"}))
            .await
            .unwrap();
    });
    let mut owner = owner;
    for register in [true, false] {
        let prepared = select(owner, register).await.unwrap();
        let live = prepared.activate().await.unwrap();
        assert_eq!(
            live.registration(),
            register.then_some(RegistrarState::Pending)
        );
        let live = live.observe().await.unwrap();
        assert_eq!(
            live.registration(),
            register.then_some(RegistrarState::Registered)
        );
        let live = live.observe().await.unwrap();
        assert_eq!(
            live.registration(),
            register.then_some(RegistrarState::Retry)
        );
        owner = live.withdraw().await.unwrap();
        assert_eq!(owner.station, station);
    }
    let released = select(owner, false)
        .await
        .unwrap()
        .withdraw()
        .await
        .unwrap();
    assert_eq!(released.station, station);
    task.await.unwrap();
}

#[tokio::test]
async fn unauthenticated_or_ambiguous_preparation_never_authorizes_activation() {
    for by_uid in [true, false] {
        let (server, mut owner) = fixture();
        if by_uid {
            owner.uid ^= 1;
        } else {
            owner.pid ^= 1;
        }
        assert_eq!(
            select(owner, false).await.err().unwrap().kind(),
            ErrorKind::PermissionDenied
        );
        let (mut socket, _) = server.0.accept().await.unwrap();
        let mut data = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut socket, &mut data)
            .await
            .unwrap();
        assert!(data.is_empty());
    }
    for hello in [
        json!({"worker":Uuid::nil()}),
        json!({"worker":Uuid::new_v4(),"x":0}),
        json!({"worker":"invalid"}),
    ] {
        let (server, owner) = fixture();
        let task = tokio::spawn(async move {
            let mut control = server.hello(hello).await;
            assert_eq!(
                control.receive().await.unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        });
        assert!(select(owner, true).await.is_err());
        task.await.unwrap();
    }
    for fault in [
        "prepare",
        "activate",
        "registration",
        "wrong-owner",
        "observe",
        "withdraw",
        "lost",
    ] {
        let (server, owner) = fixture();
        let station = owner.station;
        let task = tokio::spawn(async move {
            let (mut control, grant) = server.request(station, true).await;
            for (op, state) in [
                ("prepare", "prepared"),
                ("activate", "active"),
                ("observe", "active"),
                ("withdraw", "withdrawn"),
            ] {
                if op != "prepare" {
                    command(&mut control, op, &grant).await;
                }
                let mut ack = json!({"grant":grant,"state":state});
                if state == "active" {
                    ack["registration"] = json!("pending");
                }
                if op == fault {
                    ack["grant"]["generation"] = json!(51);
                }
                if op == "activate" {
                    match fault {
                        "lost" => return,
                        "registration" => ack["registration"] = json!("untrusted"),
                        "wrong-owner" => ack["registration"] = json!("off"),
                        _ => {}
                    }
                }
                control.send(&ack).await.unwrap();
                if op == fault
                    || (op == "activate" && matches!(fault, "registration" | "wrong-owner"))
                {
                    assert_eq!(
                        control.receive().await.unwrap_err().kind(),
                        ErrorKind::UnexpectedEof
                    );
                    return;
                }
            }
        });
        let attempt = async {
            select(owner, true)
                .await?
                .activate()
                .await?
                .observe()
                .await?
                .withdraw()
                .await
        };
        assert!(attempt.await.is_err(), "{fault}");
        task.await.unwrap();
    }
}

#[test]
fn oversized_or_unbound_selections_cannot_yield_a_frame() {
    let mut bytes = [0u8; LIMIT as usize];
    let order = ["ulaw".into()];
    let secret = SecretBytes::new(vec![42; 4097]);
    let encode = |a, codecs: &[String], r: Option<Registration<'_>>, buf: &mut [u8]| {
        frame(a, codecs, r, &json!({}), buf)
    };
    let account = selected(4569);
    for broken in [
        Authority {
            station: [0; 16],
            ..account
        },
        Authority {
            account: [0; 16],
            ..account
        },
    ] {
        assert!(encode(broken, &order, None, &mut bytes).is_err());
    }
    assert!(encode(account, &[], None, &mut bytes).is_err());
    assert!(encode(account, &order, Some(registration(&secret)), &mut bytes).is_err());
    // Every possible truncation, including during metadata and before the closing bytes.
    let short = SecretBytes::new(vec![42]);
    let registrar = registration(&short);
    let complete = encode(account, &order, Some(registrar), &mut bytes).unwrap();
    for limit in 0..complete {
        assert!(encode(account, &order, Some(registrar), &mut bytes[..limit]).is_err());
    }
    let success = SecretBytes::new(vec![42; 4096]);
    let normal = registration(&success);
    let size = encode(account, &order, Some(normal), &mut bytes).unwrap();
    assert!(encode(account, &order, Some(normal), &mut bytes[..size - 1]).is_err());
    assert!(encode(account, &order, Some(normal), &mut bytes[..size]).is_ok());
    assert!(
        encode(
            account,
            &order,
            Some(Registration {
                record_version: [0; 16],
                ..normal
            }),
            &mut bytes
        )
        .is_err()
    );
    let empty = SecretBytes::new(vec![]);
    assert!(encode(account, &order, Some(registration(&empty)), &mut bytes).is_err());
}
