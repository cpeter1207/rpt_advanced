//! The credential-checked channel and exact grant shared by the AllStarLink worker roles.
use rptadv_station_ipc::Channel;
use serde_json::{Value, json};
use std::{io, io::ErrorKind, time::Duration};
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;

pub(super) const LIMIT: u32 = 8192;
pub(super) const EXCHANGE: Duration = Duration::from_secs(2);
// The worker allows sixteen seconds for a bounded HTTPS exchange and DNS drain.
const RETIRE: Duration = Duration::from_secs(18);

pub(super) struct Worker {
    pub(super) channel: Channel<LIMIT>,
    pub(super) grant: Value,
    pub(super) incarnation: Uuid,
}

impl Worker {
    pub(super) async fn authenticate(
        stream: UnixStream,
        uid: u32,
        pid: i32,
        station: Uuid,
        role: Option<&str>,
    ) -> io::Result<Self> {
        if station.is_nil() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut channel = Channel::connect(stream, uid, Some(pid)).await?;
        let hello = channel.receive().await?;
        let worker = hello["worker"]
            .as_str()
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|worker| !worker.is_nil())
            .ok_or(ErrorKind::InvalidData)?;
        let mut expected = json!({"worker":worker});
        if let Some(role) = role {
            expected["role"] = json!(role);
        }
        if hello != expected {
            return Err(ErrorKind::InvalidData.into());
        }
        let grant = json!({"station":station,"worker":worker,"request_id":Uuid::new_v4()});
        Ok(Self {
            channel,
            grant,
            incarnation: worker,
        })
    }

    pub(super) async fn send(&mut self, op: &str) -> io::Result<()> {
        self.channel
            .send(&json!({"op":op,"grant":self.grant}))
            .await
    }

    pub(super) async fn receipt(&mut self, state: &str) -> io::Result<()> {
        if self.channel.receive().await? != json!({"state":state,"grant":self.grant}) {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    pub(super) async fn withdraw(mut self) -> io::Result<()> {
        timeout(RETIRE, async {
            self.send("withdraw").await?;
            self.receipt("withdrawn").await
        })
        .await?
    }
}
