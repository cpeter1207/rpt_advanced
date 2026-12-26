//! Private registrar-only worker client; registration is not a controller network operation.

#[cfg(test)]
mod tests {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};
    use std::num::{NonZeroU16, NonZeroU64};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Trial {
        Complete,
        Withdraw,
        InvalidStatus,
        InvalidState,
    }

    #[tokio::test]
    async fn registration_reports_exact_observations_and_withdraws() {
        for trial in [
            Trial::Complete,
            Trial::Withdraw,
            Trial::InvalidStatus,
            Trial::InvalidState,
        ] {
            registration_roundtrip(trial).await;
        }
    }

    async fn registration_roundtrip(trial: Trial) {
        let (client, worker) = UnixStream::pair().unwrap();
        let station = Uuid::from_bytes([3; 16]);
        let worker_id = Uuid::from_bytes([4; 16]);
        let account = Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::new(1).unwrap(),
            wire: NonZeroU64::new(716701).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        };
        let server = async move {
            let mut worker = Channel::<LIMIT>::negotiate(worker, service_uid())
                .await
                .unwrap();
            worker
                .send(&json!({"worker":worker_id,"role":"registration"}))
                .await
                .unwrap();
            let prepared = worker.receive().await.unwrap();
            let grant = &prepared["grant"];
            assert_eq!(grant["station"], json!(station));
            assert_eq!(grant["worker"], json!(worker_id));
            assert_eq!(grant["port_id"], json!(Uuid::from_bytes([1; 16])));
            assert_eq!(grant["account_id"], json!(Uuid::from_bytes([2; 16])));
            assert_eq!(grant["generation"], 1);
            assert_eq!(prepared["op"], "prepare_registration");
            assert_eq!(
                prepared["account"],
                json!({
                    "node":716701,"port":4569,"codecs":[],
                    "registrar":{"url":"https://localhost.invalid/", "interval_s":60,
                    "record_version":Uuid::from_bytes([5;16]),"credential_b64":"c3ludGhldGljIQ=="}
                })
            );
            worker
                .send(&json!({"state":"prepared","grant":grant}))
                .await
                .unwrap();
            match trial {
                Trial::Withdraw => {
                    assert_eq!(
                        worker.receive().await.unwrap(),
                        json!({"op":"withdraw","grant":grant})
                    );
                    worker
                        .send(&json!({"state":"withdrawn","grant":grant}))
                        .await
                        .unwrap();
                    return;
                }
                Trial::InvalidStatus | Trial::InvalidState => {
                    assert_eq!(
                        worker.receive().await.unwrap(),
                        json!({"op":"activate","grant":grant})
                    );
                    let (state, registration) = if trial == Trial::InvalidStatus {
                        ("active", "unknown")
                    } else {
                        ("unknown", "pending")
                    };
                    worker
                        .send(&json!({"state":state,"grant":grant,"registration":registration}))
                        .await
                        .unwrap();
                    return;
                }
                Trial::Complete => {}
            }
            for (op, status) in [("activate", "pending"), ("observe", "registered")] {
                assert_eq!(
                    worker.receive().await.unwrap(),
                    json!({"op":op,"grant":grant})
                );
                worker
                    .send(&json!({"state":"active","grant":grant,"registration":status}))
                    .await
                    .unwrap();
            }
            assert_eq!(
                worker.receive().await.unwrap(),
                json!({"op":"withdraw","grant":grant})
            );
            worker
                .send(&json!({"state":"withdrawn","grant":grant}))
                .await
                .unwrap();
        };
        let caller = async move {
            let credential = SecretBytes::new(b"synthetic!".to_vec());
            let settings = Settings {
                endpoint: "https://localhost.invalid/",
                interval_s: 60,
                record_version: [5; 16],
                credential: &credential,
            };
            let pid = std::process::id().try_into().unwrap();
            let worker =
                Worker::authenticate(client, service_uid(), pid, station, Some("registration"))
                    .await
                    .unwrap();
            let prepared = Prepared::prepare(worker, account, settings).await.unwrap();
            match trial {
                Trial::Withdraw => {
                    prepared.withdraw().await.unwrap();
                    return;
                }
                Trial::InvalidStatus | Trial::InvalidState => {
                    assert_eq!(
                        prepared.activate().await.err().unwrap().kind(),
                        ErrorKind::InvalidData
                    );
                    return;
                }
                Trial::Complete => {}
            }
            let registration = prepared.activate().await.unwrap();
            assert_eq!(registration.state, State::Pending);
            let registration = registration.observe().await.unwrap();
            assert_eq!(registration.state, State::Registered);
            registration.withdraw().await.unwrap();
        };
        timeout(EXCHANGE, async {
            tokio::join!(server, caller);
        })
        .await
        .unwrap();
    }
    #[test]
    fn registration_prepare_rejects_invalid_settings_and_short_buffers() {
        let account = Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::new(1).unwrap(),
            wire: NonZeroU64::new(1).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        };
        let credential = SecretBytes::new(b"fixture".to_vec());
        let empty = SecretBytes::new(Vec::new());
        let grant = json!({});
        let valid = || Settings {
            endpoint: "https://localhost.invalid/",
            interval_s: 60,
            record_version: [5; 16],
            credential: &credential,
        };
        let mut frame = [0; 1024];
        for (identity, settings) in [
            (
                Authority {
                    station: [0; 16],
                    ..account
                },
                valid(),
            ),
            (
                Authority {
                    account: [0; 16],
                    ..account
                },
                valid(),
            ),
            (
                account,
                Settings {
                    record_version: [0; 16],
                    ..valid()
                },
            ),
            (
                account,
                Settings {
                    credential: &empty,
                    ..valid()
                },
            ),
            (
                account,
                Settings {
                    interval_s: 29,
                    ..valid()
                },
            ),
            (
                account,
                Settings {
                    interval_s: 601,
                    ..valid()
                },
            ),
            (
                account,
                Settings {
                    endpoint: "http://localhost.invalid/",
                    ..valid()
                },
            ),
        ] {
            assert_eq!(
                encode(identity, settings, &grant, &mut frame)
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidInput
            );
        }
        let length = encode(account, valid(), &grant, &mut frame).unwrap();
        assert!(length > 16);
        for capacity in 0..length {
            assert!(encode(account, valid(), &grant, &mut frame[..capacity]).is_err());
        }
    }
}

use super::{
    Authority,
    worker::{EXCHANGE, LIMIT, Worker},
};
use crate::sealed_records::SecretBytes;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::io::{self, ErrorKind, Write};
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Private credential and settings for one exact registrar authority.
pub struct Settings<'a> {
    /// Selected HTTPS registration URL.
    pub endpoint: &'a str,
    /// Selected refresh period.
    pub interval_s: u16,
    /// Encrypted credential record identity, distinct from account identity.
    pub record_version: [u8; 16],
    /// Secret borrowed for the one bounded worker request.
    pub credential: &'a SecretBytes,
}

/// Last matched status reported by the worker for this grant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    /// No registration result yet.
    Pending,
    /// The worker is waiting to retry.
    Retry,
    /// The worker reported a successful registration.
    Registered,
}

/// One live registrar-only grant. The host never contacts the registration server.
pub struct Registrar {
    worker: Worker,
    /// Last confirmed status under this exact registration grant.
    pub state: State,
}

/// An acknowledged registration that has not requested any outbound work.
pub struct Prepared(Worker);

impl Prepared {
    /// Prepare one registration against the authenticated, systemd-owned socket.
    pub async fn connect(
        station: Uuid,
        account: Authority,
        settings: Settings<'_>,
    ) -> io::Result<Self> {
        Self::connect_at(
            "/run/rpt-advanced-asl-register.sock".as_ref(),
            0,
            1,
            station,
            account,
            settings,
        )
        .await
    }

    async fn connect_at(
        path: &std::path::Path,
        uid: u32,
        pid: i32,
        station: Uuid,
        account: Authority,
        settings: Settings<'_>,
    ) -> io::Result<Self> {
        timeout(EXCHANGE, async {
            let socket = UnixStream::connect(path).await?;
            let worker =
                Worker::authenticate(socket, uid, pid, station, Some("registration")).await?;
            Self::prepare(worker, account, settings).await
        })
        .await?
    }

    async fn prepare(
        mut worker: Worker,
        account: Authority,
        settings: Settings<'_>,
    ) -> io::Result<Self> {
        worker.grant["port_id"] = json!(Uuid::from_bytes(account.station));
        worker.grant["account_id"] = json!(Uuid::from_bytes(account.account));
        worker.grant["generation"] = json!(account.generation);
        {
            let mut frame = Zeroizing::new([0; LIMIT as usize]);
            let size = encode(account, settings, &worker.grant, &mut frame[..])?;
            worker.channel.send_bytes(&frame[..size]).await?;
        }
        worker.receipt("prepared").await?;
        Ok(Self(worker))
    }

    /// Activate exactly once; a lost reply is uncertain and must not be replayed.
    pub async fn activate(self) -> io::Result<Registrar> {
        timeout(EXCHANGE, Registrar::status(self.0, "activate")).await?
    }

    /// Confirm withdrawal of a candidate that was never activated.
    pub async fn withdraw(self) -> io::Result<()> {
        self.0.withdraw().await
    }
}

impl Registrar {
    async fn status(mut worker: Worker, operation: &str) -> io::Result<Self> {
        worker.send(operation).await?;
        let result = worker.channel.receive().await?;
        let state = match result["registration"].as_str() {
            Some("pending") => State::Pending,
            Some("retry") => State::Retry,
            Some("registered") => State::Registered,
            _ => return Err(ErrorKind::InvalidData.into()),
        };
        if result
            != json!({"state":"active","grant":worker.grant,"registration":result["registration"]})
        {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(Self { worker, state })
    }

    /// Refresh the current grant; do not reuse it after an uncertain response.
    pub async fn observe(self) -> io::Result<Self> {
        timeout(EXCHANGE, Self::status(self.worker, "observe")).await?
    }

    /// Wait for confirmed worker withdrawal before replacing or removing an account.
    pub async fn withdraw(self) -> io::Result<()> {
        self.worker.withdraw().await
    }
}

// Keep credentials out of serde values and growing buffers.
fn encode(
    account: Authority,
    settings: Settings<'_>,
    grant: &Value,
    frame: &mut [u8],
) -> io::Result<usize> {
    let secret = settings.credential.expose_bytes();
    if account.station == [0; 16]
        || account.account == [0; 16]
        || settings.record_version == [0; 16]
        || !(1..=4096).contains(&secret.len())
        || !(30..=600).contains(&settings.interval_s)
        || !settings.endpoint.starts_with("https://")
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut writer = io::Cursor::new(&mut *frame);
    write!(
        writer,
        r#"{{"op":"prepare_registration","grant":{grant},"account":{{"node":{},"port":{},"codecs":[],"registrar":{{"url":"#,
        account.wire, account.port
    )?;
    serde_json::to_writer(&mut writer, settings.endpoint)?;
    write!(
        writer,
        r#","interval_s":{},"record_version":"{}","credential_b64":""#,
        settings.interval_s,
        Uuid::from_bytes(settings.record_version)
    )?;
    let start = writer.position() as usize;
    let trailer = br#""}}}"#;
    let limit = frame.len().saturating_sub(trailer.len());
    let target = frame.get_mut(start..limit).ok_or(ErrorKind::InvalidInput)?;
    let size = STANDARD
        .encode_slice(secret, target)
        .map_err(|_| ErrorKind::InvalidInput)?;
    let end = start + size;
    frame[end..end + trailer.len()].copy_from_slice(trailer);
    Ok(end + trailer.len())
}

mod managed;
pub use managed::{ManagedRegistrar, RegistrarIdentity, RegistrarState};

#[cfg(feature = "allstarlink-fixture")]
pub mod fixture;
