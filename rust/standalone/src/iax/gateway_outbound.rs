//! One exclusive dial worker. Native socket I/O never enters an audio callback.
use super::gateway_text;
use super::playout::{PlayoutControl, Receiver};
use gateway_pcm::{Audio, Events, PcmGrant, Pump, ScheduledSend, Sdk};
use rptadv_peer_support::allstarlink::Authority;
use rptadv_station_ipc::Channel;
use serde_json::{Value, json};
use std::{
    io::{self, ErrorKind},
    net::SocketAddr,
    os::fd::AsFd,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;

const SETUP: Duration = Duration::from_secs(7);
const EXCHANGE: Duration = Duration::from_secs(2);
const ENDPOINT: &str = "/run/rpt-advanced-asl-dial.sock";
type Pipe = Channel<8192>;

/// A copy of the Product-selected destination, not a directory query.
pub struct Dial<'a> {
    pub authority: Authority,
    pub station: Uuid,
    pub destination: &'a str,
    pub address: SocketAddr,
    pub expires: u64,
    pub jitter_ms: [u32; 3],
    pub codecs: &'a [String],
}

/// Callback owners. Remote key is an observation, never a local PTT request.
pub struct Media {
    pub audio: Audio,
    pub events: Events,
    pub scheduled: ScheduledSend,
    pub(crate) text: gateway_text::Peer,
    pub codec: String,
    pub rate: u32,
    pub origin_ns: u64,
    pub endpoint: Uuid,
}

pub struct Owner {
    channel: Pipe,
    grant: Value,
    pump: Pump,
    endpoint: Uuid,
    sequence: u64,
    playout: Option<Receiver>,
    text: Option<gateway_text::Transport>,
}

impl Owner {
    /// Register live Product delay edits on this exact confirmed call.
    pub fn connect_playout(&mut self) -> io::Result<PlayoutControl> {
        if self.playout.is_some() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        let (receive, control) = Receiver::pair();
        self.playout = Some(receive);
        Ok(control)
    }

    /// Called only by the non-audio executor. Failure retires the route.
    #[cfg(test)]
    pub fn turn(&mut self, now: u64) -> io::Result<()> {
        self.pump.turn(now)
    }

    /// Require the exact live-worker receipt; do not retain a lost channel.
    #[cfg(test)]
    pub async fn observe(mut self) -> io::Result<Self> {
        send_observe(&mut self.channel, &self.grant).await?;
        Ok(self)
    }

    /// Drive the pump concurrently with bounded control observations.
    /// Shutdown and media loss finish the current receipt before withdrawal.
    /// An uncertain control exchange is never replayed.
    pub async fn supervise(
        self,
        sdk: &Sdk,
        shutdown: impl std::future::Future<Output = ()>,
    ) -> io::Result<()> {
        self.supervise_at(sdk, shutdown, Duration::from_secs(5))
            .await
    }

    async fn supervise_at(
        self,
        sdk: &Sdk,
        shutdown: impl std::future::Future<Output = ()>,
        observe_every: Duration,
    ) -> io::Result<()> {
        let Owner {
            mut channel,
            grant,
            pump,
            endpoint,
            sequence,
            playout,
            text,
        } = self;
        let withdrawing = AtomicBool::new(false);
        let child_ended = tokio::sync::Notify::new();
        let transport = run_pcm(pump, sdk, || withdrawing.load(Ordering::Relaxed));
        let control = async {
            tokio::pin!(shutdown);
            let start = tokio::time::Instant::now() + observe_every;
            let mut edit_id = 0_u64;
            let mut clock = tokio::time::interval_at(start, observe_every);
            clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    () = &mut shutdown => break,
                    () = child_ended.notified() => break,
                    _ = clock.tick() => send_observe(&mut channel,&grant).await?,
                    edit = async {
                        if let Some(playout) = &playout { playout.next().await }
                        else { std::future::pending().await }
                    } => {
                        edit_id = edit_id.checked_add(1).ok_or(ErrorKind::InvalidData)?;
                        let applied = send_playout(&mut channel, &grant, endpoint, sequence, edit_id, edit.tuple()).await?;
                        edit.complete(applied);
                    }
                }
            }
            withdrawing.store(true, Ordering::Relaxed);
            send_withdraw(&mut channel, &grant).await
        };
        let text = async {
            let Some(text) = text else {
                return std::future::pending().await;
            };
            let result = text
                .run(sdk, &grant, endpoint, sequence, || {
                    withdrawing.load(Ordering::Relaxed)
                })
                .await;
            if withdrawing.load(Ordering::Relaxed) {
                std::future::pending().await
            } else {
                result
            }
        };
        // A remote hangup closes PCM and text independently of the parent.
        // Drop both media futures immediately but keep the same control
        // exchange alive until its bounded receipt and a single withdrawal.
        tokio::pin!(control);
        let child = tokio::select! {
            biased;
            result = &mut control => return result,
            result = transport => result,
            result = text => result,
        };
        child_ended.notify_one();
        control.await?;
        child
    }

    #[cfg(test)]
    pub async fn withdraw(mut self) -> io::Result<()> {
        send_withdraw(&mut self.channel, &self.grant).await
    }
}

pub(crate) async fn run_pcm(
    mut pump: Pump,
    sdk: &Sdk,
    retiring: impl Fn() -> bool,
) -> io::Result<()> {
    let mut clock = tokio::time::interval(Duration::from_millis(1));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        clock.tick().await;
        if let Err(error) = pump.turn(sdk.now_ns()) {
            if retiring() {
                return std::future::pending().await;
            }
            return Err(error);
        }
    }
}

async fn send_playout(
    channel: &mut Pipe,
    grant: &Value,
    endpoint: Uuid,
    sequence: u64,
    id: u64,
    jitter_ms: [u32; 3],
) -> io::Result<bool> {
    timeout(EXCHANGE, async {
        let change = json!({"endpoint":endpoint,"sequence":sequence,"id":id,"jitter_ms":jitter_ms});
        channel
            .send(&json!({"grant":grant,"op":{"playout":change}}))
            .await?;
        let result = channel.receive().await?;
        if result == json!({"grant":grant,"state":"applied","playout":change}) {
            return Ok(true);
        }
        exact(
            result,
            json!({"grant":grant,"state":"refused","playout":change}),
        )?;
        Ok(false)
    })
    .await?
}

async fn send_observe(channel: &mut Pipe, grant: &Value) -> io::Result<()> {
    timeout(EXCHANGE, async {
        channel.send(&json!({"op":"observe","grant":grant})).await?;
        exact(
            channel.receive().await?,
            json!({"state":"active","grant":grant,"registration":"off"}),
        )
    })
    .await?
}

async fn send_withdraw(channel: &mut Pipe, grant: &Value) -> io::Result<()> {
    timeout(EXCHANGE, async {
        channel
            .send(&json!({"op":"withdraw","grant":grant}))
            .await?;
        exact(
            channel.receive().await?,
            json!({"state":"withdrawn","grant":grant}),
        )
    })
    .await?
}

/// Connect to the packaged systemd socket and do at most one scoped dial.
/// Dropping this future retires its session and prevents an uncertain retry.
pub async fn dial(
    sdk: &Sdk,
    call: Dial<'_>,
    current: impl FnMut() -> bool,
) -> io::Result<Option<(Owner, Media)>> {
    timeout(SETUP, async {
        let stream = UnixStream::connect(ENDPOINT).await?;
        on_stream(sdk, stream, 0, 1, call, current).await
    })
    .await?
}

fn exact(actual: Value, expected: Value) -> io::Result<()> {
    if actual == expected {
        Ok(())
    } else {
        Err(ErrorKind::InvalidData.into())
    }
}

async fn on_stream(
    sdk: &Sdk,
    stream: UnixStream,
    uid: u32,
    pid: i32,
    call: Dial<'_>,
    mut current: impl FnMut() -> bool,
) -> io::Result<Option<(Owner, Media)>> {
    if call.station.is_nil()
        || call.authority.station == [0; 16]
        || call.authority.account == [0; 16]
        || !(1..=63).contains(&call.destination.len())
        || !call.destination.bytes().all(|b| b.is_ascii_digit())
        || call.codecs.is_empty()
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut allowed = || -> io::Result<()> {
        if current() && sdk.now_ns() < call.expires {
            Ok(())
        } else {
            Err(ErrorKind::PermissionDenied.into())
        }
    };
    allowed()?;
    let mut channel = Pipe::connect(stream, uid, Some(pid)).await?;
    let hello = channel.receive().await?;
    let worker = hello["worker"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|id| !id.is_nil())
        .ok_or(ErrorKind::InvalidData)?;
    exact(hello, json!({"worker":worker,"role":"dial"}))?;
    let grant = json!({"station":call.station,"worker":worker,"request_id":Uuid::new_v4(),
        "port_id":Uuid::from_bytes(call.authority.station),"account_id":Uuid::from_bytes(call.authority.account),
        "generation":call.authority.generation});
    channel
        .send(&json!({"op":"prepare_dial","grant":grant,"account":{
            "node":call.authority.wire,"port":call.authority.port,"codecs":call.codecs
        }}))
        .await?;
    exact(
        channel.receive().await?,
        json!({"state":"prepared","grant":grant}),
    )?;
    channel
        .send(&json!({"op":"activate","grant":grant}))
        .await?;
    exact(
        channel.receive().await?,
        json!({"state":"active","grant":grant,"registration":"off"}),
    )?;
    allowed()?;
    let endpoint = Uuid::new_v4();
    let sequence = 1;
    channel
        .send(
            &json!({"grant":grant,"op":{"dial":{"endpoint":endpoint,"sequence":sequence,
                "destination":call.destination,"address":call.address,"expires":call.expires,
                "jitter_ms":call.jitter_ms,"lease":"supervised","events":"asl-v2","text":"asl-radio-ingress-v1"
            }}}),
        )
        .await?;
    let result = channel.receive().await?;
    let refused = json!({"grant":grant,"endpoint":endpoint,"sequence":sequence,"state":"refused"});
    if result == refused {
        send_withdraw(&mut channel, &grant).await?;
        return Ok(None);
    }
    let codec = result["codec"]
        .as_str()
        .filter(|c| call.codecs.iter().any(|allowed| allowed == *c))
        .ok_or(ErrorKind::InvalidData)?;
    let rate = result["rate"]
        .as_u64()
        .filter(|hz| (8000..=48000).contains(hz))
        .ok_or(ErrorKind::InvalidData)? as u32;
    let origin_ns = result["origin_ns"]
        .as_u64()
        .filter(|value| *value <= sdk.now_ns())
        .ok_or(ErrorKind::InvalidData)?;
    let mut receipt = json!({"grant":grant,"endpoint":endpoint,"sequence":sequence,"state":"answered",
        "codec":codec,"rate":rate,"events":"asl-v2","text":"asl-radio-ingress-v1","origin_ns":origin_ns,"lease":"supervised"});
    exact(result.clone(), receipt.clone())?;
    allowed()?;
    let offered = sdk.offer(
        channel.as_ref().as_fd(),
        &PcmGrant {
            station: *call.station.as_bytes(),
            worker: *worker.as_bytes(),
            endpoint: *endpoint.as_bytes(),
            generation: sequence,
            downlink: 0,
            uplink: 0,
            expires: u64::MAX,
            rate,
        },
    )?;
    let child = gateway_text::offer(channel.as_ref())?;
    receipt["state"] = json!("attached");
    exact(channel.receive().await?, receipt)?;
    let (mut pump, audio) = offered.confirm()?;
    let events = pump.open_events()?;
    let scheduled = pump.open_scheduled_send()?;
    allowed()?;
    let (text_owner, text) = gateway_text::Transport::attached_radio(child);
    let media = Media {
        audio,
        events,
        scheduled,
        text,
        codec: codec.to_owned(),
        rate,
        origin_ns,
        endpoint,
    };
    Ok(Some((
        Owner {
            channel,
            grant,
            pump,
            endpoint,
            sequence,
            playout: None,
            text: Some(text_owner),
        },
        media,
    )))
}

#[path = "gateway_dial_manager.rs"]
mod manager;
pub(crate) use manager::{Outbound, Ready as LeaseMedia};

#[cfg(test)]
#[path = "gateway_outbound_tests.rs"]
/// Local native dial-worker protocol fixtures.
pub(crate) mod tests;
