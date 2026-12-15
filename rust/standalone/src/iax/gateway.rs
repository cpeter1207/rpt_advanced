//! Opt-in standalone control for one listener. Neither the default host nor
//! Asterisk selects this transport. Use only from a non-audio Tokio owner.
//! Each effect consumes its handle. A failed or cancelled exchange drops
//! the stream and cannot implicitly retry or fall back to a local listener.
use super::managed::Authority;
use crate::registration::RegistrarState;
use base64::{Engine, engine::general_purpose::STANDARD};
use rptadv_peer_support::sealed_records::SecretBytes;
use rptadv_station_ipc::Channel;
use serde_json::{Value, json};
use std::{
    io::{self, ErrorKind, Write},
    path::PathBuf,
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

const LIMIT: u32 = 8192;
const EXCHANGE: Duration = Duration::from_secs(2);
// The worker allows sixteen seconds for a bounded HTTPS exchange and DNS drain.
const RETIRE: Duration = Duration::from_secs(18);

/// HTTPS settings borrowed from one selected, authenticated account.
#[derive(Clone, Copy)]
pub struct Registration<'a> {
    /// The configured registrar endpoint.
    pub endpoint: &'a str,
    /// Configured refresh period in seconds.
    pub interval_s: u16,
    /// Exact encrypted-record version used to resolve this credential.
    pub record_version: [u8; 16],
    /// Opaque password for this registrar only.
    pub credential: &'a SecretBytes,
}

/// An idle station incarnation. Recover this owner only on confirmed withdrawal.
pub struct Gateway {
    path: PathBuf,
    uid: u32,
    pid: i32,
    station: Uuid,
}

/// Reversible selection. Neither the socket nor registrar is active yet.
pub struct Prepared(Session);

/// Acknowledged listener, including its most recent distinct registrar state.
pub struct Active {
    session: Session,
    registration: Option<RegistrarState>,
}

struct Session {
    owner: Gateway,
    channel: Channel<LIMIT>,
    grant: Value,
    registering: bool,
}

impl Gateway {
    /// The Accept=yes listener belongs to PID 1. SocketUser restricts callers.
    /// Construction alone never starts the service or opens a connection.
    pub fn systemd() -> Self {
        Self {
            path: "/run/rpt-advanced-asl-gateway.sock".into(),
            uid: 0,
            pid: 1,
            station: Uuid::new_v4(),
        }
    }

    /// Authenticate one new process before exposing any account settings.
    /// A timeout, stale receipt or loss after sending the frame requires
    /// reconciliation by the station, never an automatic second attempt.
    pub async fn prepare(
        self,
        account: Authority,
        codecs: &[String],
        registration: Option<Registration<'_>>,
    ) -> io::Result<Prepared> {
        timeout(EXCHANGE, async {
            let stream = UnixStream::connect(&self.path).await?;
            let mut channel = Channel::connect(stream, self.uid, Some(self.pid)).await?;
            let hello = channel.receive().await?;
            let worker = hello["worker"].as_str()
                .and_then(|value| Uuid::parse_str(value).ok())
                .ok_or(ErrorKind::InvalidData)?;
            if worker.is_nil() || hello != json!({"worker":worker}) {
                return Err(ErrorKind::InvalidData.into());
            }
            let grant = json!({
                "station":self.station, "worker":worker, "request_id":Uuid::new_v4(),
                "port_id":Uuid::from_bytes(account.station), "account_id":Uuid::from_bytes(account.account),
                "generation":account.generation
            });
            {
                let mut bytes = Zeroizing::new([0; LIMIT as usize]);
                let size = frame(account, codecs, registration, &grant, &mut bytes[..])?;
                channel.send_bytes(&bytes[..size]).await?;
            }
            let mut session = Session {
                owner: self,
                channel,
                grant,
                registering: registration.is_some(),
            };
            session.receipt("prepared").await?;
            Ok(Prepared(session))
        }).await?
    }
}

/// Serialize public strings directly to the fixed frame. As with the phone
/// gateway, never place the credential in a serde value or a growing buffer.
fn frame(
    account: Authority,
    codecs: &[String],
    registration: Option<Registration<'_>>,
    grant: &Value,
    frame: &mut [u8],
) -> io::Result<usize> {
    if account.station == [0; 16] || account.account == [0; 16] || codecs.is_empty() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut writer = io::Cursor::new(&mut *frame);
    write!(
        writer,
        r#"{{"op":"prepare","grant":{grant},"account":{{"node":{},"port":{},"codecs":"#,
        account.wire, account.port
    )?;
    serde_json::to_writer(&mut writer, codecs)?;
    let Some(registration) = registration else {
        writer.write_all(b"}}")?;
        return Ok(writer.position() as usize);
    };
    let secret = registration.credential.expose_bytes();
    if registration.record_version == [0; 16] || !(1..=4096).contains(&secret.len()) {
        return Err(ErrorKind::InvalidInput.into());
    }
    writer.write_all(br#","registrar":{"url":"#)?;
    serde_json::to_writer(&mut writer, registration.endpoint)?;
    write!(
        writer,
        r#","interval_s":{},"record_version":"{}","credential_b64":""#,
        registration.interval_s,
        Uuid::from_bytes(registration.record_version)
    )?;
    let start = writer.position() as usize;
    let trailer = br#""}}}"#;
    let limit = frame.len().saturating_sub(trailer.len());
    let target = frame.get_mut(start..limit).ok_or(ErrorKind::InvalidInput)?;
    let count = STANDARD
        .encode_slice(secret, target)
        .map_err(|_| ErrorKind::InvalidInput)?;
    let end = start + count;
    frame[end..end + trailer.len()].copy_from_slice(trailer);
    Ok(end + trailer.len())
}

impl Session {
    async fn receipt(&mut self, state: &str) -> io::Result<()> {
        if self.channel.receive().await? != json!({"state":state,"grant":self.grant}) {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    async fn command(&mut self, op: &str) -> io::Result<()> {
        self.channel
            .send(&json!({"op":op,"grant":self.grant}))
            .await
    }

    async fn active(mut self, op: &str) -> io::Result<Active> {
        timeout(EXCHANGE, async {
            self.command(op).await?;
            let result = self.channel.receive().await?;
            let registration = match (self.registering, result["registration"].as_str()) {
                (false, Some("off")) => None,
                (true, Some("pending")) => Some(RegistrarState::Pending),
                (true, Some("retry")) => Some(RegistrarState::Retry),
                (true, Some("registered")) => Some(RegistrarState::Registered),
                _ => return Err(ErrorKind::InvalidData.into()),
            };
            if result != json!({"state":"active","grant":self.grant,"registration":result["registration"]}) {
                return Err(ErrorKind::InvalidData.into());
            }
            Ok(Active {session:self, registration})
        }).await?
    }

    async fn withdraw(mut self) -> io::Result<Gateway> {
        timeout(RETIRE, async {
            self.command("withdraw").await?;
            self.receipt("withdrawn").await?;
            Ok(self.owner)
        })
        .await?
    }
}

impl Prepared {
    /// Commit the listener and optional registrar once on this grant.
    pub async fn activate(self) -> io::Result<Active> {
        self.0.active("activate").await
    }

    /// Cancel a dormant selection with an exact worker receipt.
    pub async fn withdraw(self) -> io::Result<Gateway> {
        self.0.withdraw().await
    }
}

impl Active {
    /// Last matching remote observation, or None when no registrar was selected.
    pub fn registration(&self) -> Option<RegistrarState> {
        self.registration
    }

    /// Renew before the fifteen-second command lease expires. A failed
    /// observation invalidates the previous handle and all its observations.
    pub async fn observe(self) -> io::Result<Self> {
        self.session.active("observe").await
    }

    /// Confirm that the worker released both the listener and the registrar.
    pub async fn withdraw(self) -> io::Result<Gateway> {
        self.session.withdraw().await
    }
}
