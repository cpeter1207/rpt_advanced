//! One ASL leg's text sideband on its existing ordered station grant.
use base64::{Engine, engine::general_purpose::STANDARD};
use gateway_pcm::Sdk;
use rptadv_station_ipc::Channel;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{self, ErrorKind},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;
use uuid::Uuid;

const MAX_TEXT: usize = 65_507;
const CHUNK: usize = 4_096;
const DEPTH: usize = 8;
const LIFETIME: u64 = 2_000_000_000;
const RECEIPT_GRACE: u64 = 2_000_000_000;
const MARKER: u8 = b'T';

pub(crate) type Child = Channel<8192>;

/// Send the child after PCM and before the outer exact attachment acknowledgment.
pub(crate) fn offer(parent: &tokio::net::UnixStream) -> io::Result<Child> {
    Child::offer_child_stream(parent, MARKER)
}

/// After exact attachment, publish the Product queue and drive only this child.
pub(crate) struct Transport {
    channel: Child,
    owner: Owner,
}

pub(crate) struct DetachedTransport {
    channel: rptadv_station_ipc::DetachedChannel<8192>,
    owner: Owner,
}

impl DetachedTransport {
    pub(crate) async fn run(
        self,
        sdk: &Sdk,
        grant: &Value,
        endpoint: Uuid,
        sequence: u64,
    ) -> io::Result<()> {
        Transport {
            channel: self.channel.bind()?,
            owner: self.owner,
        }
        .run(sdk, grant, endpoint, sequence, || false)
        .await
    }
}

impl Transport {
    pub(crate) fn detach(self) -> io::Result<DetachedTransport> {
        Ok(DetachedTransport {
            channel: self.channel.detach()?,
            owner: self.owner,
        })
    }

    #[cfg(test)]
    pub(crate) fn attached(channel: Child) -> (Self, Peer) {
        let (owner, peer) = Owner::pair();
        (Self { channel, owner }, peer)
    }

    /// Only exact matched new-profile attachments expose native radio facts.
    pub(crate) fn attached_radio(channel: Child) -> (Self, Peer) {
        let (owner, peer) = Owner::pair_with_radio(true);
        (Self { channel, owner }, peer)
    }

    pub(crate) async fn run(
        mut self,
        sdk: &Sdk,
        grant: &Value,
        endpoint: Uuid,
        sequence: u64,
        retiring: impl Fn() -> bool,
    ) -> io::Result<()> {
        let mut clock = tokio::time::interval(Duration::from_millis(10));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            clock.tick().await;
            if retiring() {
                return Ok(());
            }
            tokio::time::timeout(
                Duration::from_secs(2),
                self.owner
                    .turn(&mut self.channel, grant, endpoint, sequence, sdk.now_ns()),
            )
            .await??;
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fragment {
    token: u64,
    expires: u64,
    offset: usize,
    length: usize,
    bytes_b64: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sent {
    token: u64,
    accepted: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    grant: Value,
    endpoint: Uuid,
    sequence: u64,
    state: String,
    sent: Option<Sent>,
    received: Option<Fragment>,
    radio_ingress: Option<RadioIngress>,
}

#[derive(Clone, Copy, Debug, Deserialize, Default, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RadioIngress {
    pub explicit_unkey_serial: u64,
    pub key_unkey_serial: Option<u64>,
    pub tagged_through: Option<u64>,
    pub voice: Option<RadioVoice>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RadioVoice {
    pub position: u64,
    pub born_ns: u64,
    pub unkey_serial: u64,
}

type RadioState = Arc<Mutex<RadioIngress>>;

struct Message {
    token: u64,
    expires: u64,
    bytes: Vec<u8>,
}

struct Outbound {
    message: Message,
    offset: usize,
}

struct Inbound {
    message: Message,
    length: usize,
}

/// Product's copied text queues; they can be used before Product's serial attach.
pub(crate) struct Peer {
    send: mpsc::Sender<Message>,
    receive: mpsc::Receiver<Message>,
    radio: Option<RadioState>,
}

impl Peer {
    /// Off-audio native-control snapshot; never proceeds through text/PCM queues.
    pub(crate) fn radio_enabled(&self) -> bool {
        self.radio.is_some()
    }

    pub(crate) fn radio_ingress(&self) -> Option<RadioIngress> {
        Some(*self.radio.as_ref()?.lock().ok()?)
    }

    /// Success means the exact live leg owns the copied bytes, not that the
    /// gateway has acknowledged a native send. Never block a Product callback.
    pub(crate) fn send(&self, now: u64, bytes: &[u8]) -> bool {
        if bytes.is_empty() || bytes.len() > MAX_TEXT || bytes.contains(&0) {
            return false;
        }
        let Ok(slot) = self.send.try_reserve() else {
            return false;
        };
        slot.send(Message {
            token: 0,
            expires: now.saturating_add(LIFETIME),
            bytes: bytes.to_owned(),
        });
        true
    }

    /// Deliver one complete, fresh, native text packet; keep native bytes.
    pub(crate) fn receive(&mut self, now: u64) -> Option<Vec<u8>> {
        for _ in 0..DEPTH {
            let message = self.receive.try_recv().ok()?;
            if message.expires > now {
                return Some(message.bytes);
            }
        }
        None
    }
}

/// Non-audio exclusive owner, retained independently of Product serial attach.
pub(crate) struct Owner {
    send: mpsc::Receiver<Message>,
    receive: mpsc::Sender<Message>,
    outbound: Option<Outbound>,
    inbound: Option<Inbound>,
    sent: u64,
    received: u64,
    radio: Option<RadioState>,
}

impl Owner {
    #[cfg(test)]
    pub(crate) fn pair() -> (Self, Peer) {
        Self::pair_with_radio(false)
    }

    fn pair_with_radio(radio: bool) -> (Self, Peer) {
        let radio = radio.then(|| Arc::new(Mutex::new(RadioIngress::default())));
        let (tx, send) = mpsc::channel(DEPTH);
        let (receive, rx) = mpsc::channel(DEPTH);
        (
            Self {
                send,
                receive,
                outbound: None,
                inbound: None,
                sent: 0,
                received: 0,
                radio: radio.clone(),
            },
            Peer {
                send: tx,
                receive: rx,
                radio,
            },
        )
    }

    fn observe_radio(&self, ingress: Option<RadioIngress>) -> io::Result<()> {
        let Some(ingress) = ingress else {
            return Ok(());
        };
        let mut current = self
            .radio
            .as_ref()
            .ok_or(ErrorKind::InvalidData)?
            .lock()
            .map_err(|_| ErrorKind::InvalidData)?;
        if ingress.explicit_unkey_serial < current.explicit_unkey_serial
            || ingress
                .key_unkey_serial
                .is_some_and(|key| key != ingress.explicit_unkey_serial)
            || (ingress.tagged_through.is_some()
                && ingress.key_unkey_serial != Some(ingress.explicit_unkey_serial))
            || current.tagged_through.is_some_and(|old| {
                if current.explicit_unkey_serial == ingress.explicit_unkey_serial {
                    ingress.tagged_through.is_none_or(|new| new < old)
                } else {
                    ingress.tagged_through.is_some_and(|new| new < old)
                }
            })
            || ingress.voice.is_some_and(|voice| {
                voice.position == 0 || voice.unkey_serial > ingress.explicit_unkey_serial
            })
            || current.voice.is_some_and(|old| {
                ingress.voice.is_none_or(|voice| {
                    voice.position < old.position
                        || voice.born_ns < old.born_ns
                        || voice.unkey_serial < old.unkey_serial
                        || (voice.position == old.position && voice != old)
                })
            })
        {
            return Err(ErrorKind::InvalidData.into());
        }
        *current = ingress;
        Ok(())
    }

    /// Issue at most one outbound fragment and optional inbound credit per
    /// ordered control exchange. Do not retry or reuse a fragment after loss.
    pub(crate) async fn turn<const LIMIT: u32>(
        &mut self,
        channel: &mut rptadv_station_ipc::Channel<LIMIT>,
        grant: &Value,
        endpoint: Uuid,
        sequence: u64,
        now: u64,
    ) -> io::Result<()> {
        use serde_json::json;
        self.prepare(now)?;
        let fragment = self.fragment();
        let credit = self.inbound.is_some() || self.receive.capacity() > 0;
        let mut query = json!({"endpoint":endpoint,"sequence":sequence,"receive":credit});
        if let Some(fragment) = fragment {
            query["send"] = json!(fragment);
        }
        channel
            .send(&json!({"grant":grant,"op":{"text":query}}))
            .await?;
        let reply: Reply =
            serde_json::from_value(channel.receive().await?).map_err(|_| ErrorKind::InvalidData)?;
        if *grant != reply.grant
            || reply.endpoint != endpoint
            || reply.sequence != sequence
            || reply.state != "text"
            || (!credit && reply.received.is_some())
        {
            return Err(ErrorKind::InvalidData.into());
        }
        self.observe_radio(reply.radio_ingress)?;
        if query.get("send").is_some() {
            let queued = self.outbound.as_mut().ok_or(ErrorKind::InvalidData)?;
            queued.offset = queued
                .offset
                .saturating_add(CHUNK)
                .min(queued.message.bytes.len());
        }
        self.apply_sent(reply.sent)?;
        if let Some(fragment) = reply.received {
            self.receive_fragment(fragment, now)?;
        }
        Ok(())
    }

    fn prepare(&mut self, now: u64) -> io::Result<()> {
        if let Some(outbound) = &self.outbound {
            if now >= outbound.message.expires.saturating_add(RECEIPT_GRACE)
                || now >= outbound.message.expires && outbound.offset < outbound.message.bytes.len()
            {
                // A partial may already be live at the peer. Retire the
                // route rather than send another token into uncertain state.
                return Err(ErrorKind::TimedOut.into());
            }
        } else {
            for _ in 0..DEPTH {
                let Ok(mut message) = self.send.try_recv() else {
                    break;
                };
                if now >= message.expires {
                    if message.bytes == b"!NEWKEY1!" {
                        return Err(ErrorKind::TimedOut.into());
                    }
                    continue;
                }
                self.sent = self.sent.checked_add(1).ok_or(ErrorKind::InvalidData)?;
                message.token = self.sent;
                self.outbound = Some(Outbound { message, offset: 0 });
                break;
            }
        }
        Ok(())
    }

    fn fragment(&self) -> Option<Fragment> {
        let Outbound { message, offset } = self.outbound.as_ref()?;
        let length = message.bytes.len();
        let bytes = message.bytes.get(*offset..(*offset + CHUNK).min(length))?;
        (!bytes.is_empty()).then(|| Fragment {
            token: message.token,
            expires: message.expires,
            offset: *offset,
            length,
            bytes_b64: STANDARD.encode(bytes),
        })
    }

    fn apply_sent(&mut self, sent: Option<Sent>) -> io::Result<()> {
        let Some(sent) = sent else {
            return Ok(());
        };
        let Some(outbound) = self.outbound.take() else {
            return Err(ErrorKind::InvalidData.into());
        };
        if sent.token != outbound.message.token || outbound.offset != outbound.message.bytes.len() {
            return Err(ErrorKind::InvalidData.into());
        }
        // Product's initialization is mandatory. A post-initialization
        // refusal is not retried; unlike the handshake its action can be advisory.
        if !sent.accepted && outbound.message.bytes == b"!NEWKEY1!" {
            return Err(ErrorKind::ConnectionRefused.into());
        }
        Ok(())
    }

    fn receive_fragment(&mut self, fragment: Fragment, now: u64) -> io::Result<()> {
        if self
            .inbound
            .as_ref()
            .is_some_and(|old| now >= old.message.expires && old.message.token != fragment.token)
        {
            let old = self.inbound.take().ok_or(ErrorKind::InvalidData)?;
            self.received = old.message.token;
        }
        if fragment.bytes_b64.len() > CHUNK.div_ceil(3) * 4
            || !(1..=MAX_TEXT).contains(&fragment.length)
            || fragment.token == 0
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let bytes = STANDARD
            .decode(fragment.bytes_b64)
            .map_err(|_| ErrorKind::InvalidData)?;
        let end = fragment
            .offset
            .checked_add(bytes.len())
            .ok_or(ErrorKind::InvalidData)?;
        if !(1..=CHUNK).contains(&bytes.len()) || end > fragment.length {
            return Err(ErrorKind::InvalidData.into());
        }
        if self.inbound.is_none() {
            if fragment.offset != 0 || fragment.token <= self.received {
                return Err(ErrorKind::InvalidData.into());
            }
            self.inbound = Some(Inbound {
                message: Message {
                    token: fragment.token,
                    expires: fragment.expires,
                    bytes: Vec::new(),
                },
                length: fragment.length,
            });
        }
        let inbound = self.inbound.as_mut().ok_or(ErrorKind::InvalidData)?;
        if inbound.message.token != fragment.token
            || inbound.message.expires != fragment.expires
            || inbound.length != fragment.length
            || inbound.message.bytes.len() != fragment.offset
        {
            return Err(ErrorKind::InvalidData.into());
        }
        inbound.message.bytes.extend_from_slice(&bytes);
        if end == fragment.length {
            let complete = self.inbound.take().ok_or(ErrorKind::InvalidData)?.message;
            self.received = complete.token;
            if complete.expires > now {
                self.receive
                    .try_send(complete)
                    .map_err(|_| ErrorKind::BrokenPipe)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::{join, net::UnixStream};

    #[tokio::test]
    async fn fragments_full_native_text_respects_credit_and_exact_lease_identity() {
        type Pipe = rptadv_station_ipc::Channel<8192>;
        let (host, worker) = UnixStream::pair().unwrap();
        let credentials = host.peer_cred().unwrap();
        let (host, worker) = join!(
            Pipe::connect(host, credentials.uid(), credentials.pid()),
            Pipe::negotiate(worker, credentials.uid())
        );
        let mut host = host.unwrap();
        let mut worker = worker.unwrap();
        let (mut owner, mut peer) = Owner::pair();
        let endpoint = Uuid::from_bytes([3; 16]);
        let now = 100;
        let grant = json!({"station":"bench","grant_index":1});
        let text = vec![0xef; MAX_TEXT];
        assert!(peer.send(now, &text));
        assert!(!peer.send(now, b"NUL\0"));
        assert!(!peer.send(now, &vec![1; MAX_TEXT + 1]));
        for (index, bytes) in text.chunks(CHUNK).enumerate() {
            let offset = index * CHUNK;
            let exchange = owner.turn(&mut host, &grant, endpoint, 7, now);
            let provider = async {
                let request = worker.receive().await.unwrap();
                assert_eq!(
                    request,
                    json!({"grant":grant,"op":{"text":{"endpoint":endpoint,"sequence":7,
                      "receive":true,"send":{"token":1,"expires":now+LIFETIME,
                        "offset":offset,"length":text.len(),"bytes_b64":STANDARD.encode(bytes)}}}})
                );
                let mut response = json!({"grant":grant,"endpoint":endpoint,"sequence":7,"state":"text",
                    "received":{"token":5,"expires":now+LIFETIME,"offset":offset,
                        "length":text.len(),"bytes_b64":STANDARD.encode(bytes)}});
                if offset + bytes.len() == text.len() {
                    response["sent"] = json!({"token":1,"accepted":true});
                }
                worker.send(&response).await.unwrap();
            };
            assert!(join!(exchange, provider).0.is_ok());
        }
        assert_eq!(peer.receive(now), Some(text));
        assert_eq!(peer.receive(now), None);
        for token in 6..6 + DEPTH {
            let exchange = owner.turn(&mut host, &grant, endpoint, 7, now);
            let provider = async {
                let request = worker.receive().await.unwrap();
                assert_eq!(request["op"]["text"]["receive"], true);
                assert!(request["op"]["text"].get("send").is_none());
                worker.send(&json!({"grant":grant,"endpoint":endpoint,"sequence":7,"state":"text",
                    "received":{"token":token,"expires":now+LIFETIME,"offset":0,"length":1,"bytes_b64":"QQ=="}})).await.unwrap();
            };
            assert!(join!(exchange, provider).0.is_ok());
        }
        let exchange = owner.turn(&mut host, &grant, endpoint, 7, now);
        let provider = async {
            let request = worker.receive().await.unwrap();
            assert_eq!(request["op"]["text"]["receive"], false);
            worker
                .send(&json!({"grant":grant,"endpoint":endpoint,"sequence":8,"state":"text"}))
                .await
                .unwrap();
        };
        assert!(matches!(join!(exchange,provider).0,Err(e) if e.kind()==ErrorKind::InvalidData));
        for _ in 0..DEPTH {
            assert_eq!(peer.receive(now), Some(b"A".to_vec()));
        }
        assert_eq!(peer.receive(now), None);
    }

    #[test]
    fn radio_profile_observes_release_outside_text_credit_and_rejects_retimed_voice() {
        let (owner, peer) = Owner::pair_with_radio(true);
        let voice = RadioVoice {
            position: 1000,
            born_ns: 1_000,
            unkey_serial: 0,
        };
        assert_eq!(peer.radio_ingress(), Some(RadioIngress::default()));
        owner
            .observe_radio(Some(RadioIngress {
                explicit_unkey_serial: 1,
                key_unkey_serial: None,
                tagged_through: None,
                voice: Some(voice),
            }))
            .unwrap();
        assert_eq!(peer.radio_ingress().unwrap().explicit_unkey_serial, 1);
        assert_eq!(peer.radio_ingress().unwrap().voice, Some(voice));
        assert!(
            owner
                .observe_radio(Some(RadioIngress {
                    explicit_unkey_serial: 1,
                    key_unkey_serial: None,
                    tagged_through: None,
                    voice: Some(RadioVoice {
                        born_ns: 1_001,
                        ..voice
                    }),
                }),)
                .is_err()
        );
        assert_eq!(peer.radio_ingress().unwrap().voice, Some(voice));
        assert!(
            owner
                .observe_radio(Some(RadioIngress {
                    explicit_unkey_serial: 1,
                    key_unkey_serial: Some(0),
                    tagged_through: None,
                    voice: Some(voice),
                }))
                .is_err()
        );
        owner
            .observe_radio(Some(RadioIngress {
                explicit_unkey_serial: 1,
                key_unkey_serial: Some(1),
                tagged_through: None,
                voice: Some(voice),
            }))
            .unwrap();
        assert_eq!(peer.radio_ingress().unwrap().key_unkey_serial, Some(1));
        let (legacy, _) = Owner::pair();
        assert!(legacy.observe_radio(peer.radio_ingress()).is_err());
    }

    #[test]
    fn late_native_receipt_retires_instead_of_freezing_queued_text() {
        let (mut owner, peer) = Owner::pair();
        assert!(peer.send(10, b"addressed legacy text"));
        owner.prepare(10).unwrap();
        let queued = owner.outbound.as_mut().unwrap();
        queued.offset = queued.message.bytes.len();
        let late = queued.message.expires + RECEIPT_GRACE;
        assert!(matches!(owner.prepare(late), Err(e) if e.kind()==ErrorKind::TimedOut));
    }

    #[test]
    fn mandatory_initial_text_refusal_is_terminal_and_never_replayed() {
        let (mut owner, peer) = Owner::pair();
        assert!(peer.send(10, b"!NEWKEY1!"));
        owner.prepare(10).unwrap();
        let queued = owner.outbound.as_mut().unwrap();
        queued.offset = queued.message.bytes.len();
        assert!(
            matches!(owner.apply_sent(Some(Sent { token:1,accepted:false })),
            Err(e) if e.kind()==ErrorKind::ConnectionRefused)
        );
        assert!(owner.fragment().is_none());
    }
}

#[cfg(test)]
mod dedicated_tests {
    use super::*;
    use serde_json::json;
    use tokio::{join, net::UnixStream, time::timeout};
    use uuid::Uuid;

    #[tokio::test]
    async fn retiring_text_owner_releases_the_socket_without_an_exchange() {
        let sdk = crate::gateway_pcm_test_sdk();
        let (station, worker) = UnixStream::pair().unwrap();
        let credentials = station.peer_cred().unwrap();
        let (station, worker) = join!(
            Child::connect(station, credentials.uid(), credentials.pid()),
            Child::negotiate(worker, credentials.uid())
        );
        let (text, _peer) = Transport::attached_radio(station.unwrap());
        let mut worker = worker.unwrap();
        text.run(&sdk, &json!({}), Uuid::new_v4(), 1, || true)
            .await
            .unwrap();
        assert!(matches!(
            timeout(Duration::from_secs(1), worker.receive_frame()).await,
            Ok(Ok(None))
        ));
    }

    #[tokio::test]
    async fn detached_text_owner_returns_when_the_child_closes() {
        let sdk = crate::gateway_pcm_test_sdk();
        let (station, worker) = UnixStream::pair().unwrap();
        let credentials = station.peer_cred().unwrap();
        let (station, worker) = join!(
            Child::connect(station, credentials.uid(), credentials.pid()),
            Child::negotiate(worker, credentials.uid())
        );
        let (text, _peer) = Transport::attached_radio(station.unwrap());
        let detached = text.detach().unwrap();
        drop(worker.unwrap());
        let result = timeout(
            Duration::from_secs(1),
            detached.run(&sdk, &json!({}), Uuid::new_v4(), 1),
        )
        .await
        .expect("detached owner did not retire after child closure");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn dedicated_text_ignores_blocked_other_call_and_failed_child_does_not_close_group() {
        let sdk = crate::gateway_pcm_test_sdk();
        let (station, worker) = UnixStream::pair().unwrap();
        let credentials = station.peer_cred().unwrap();
        let (station, worker) = join!(
            Child::connect(station, credentials.uid(), credentials.pid()),
            Child::negotiate(worker, credentials.uid())
        );
        let (mut station, mut worker) = (station.unwrap(), worker.unwrap());
        assert!(
            matches!(Child::accept_child_stream(worker.as_ref(), b'T'),Err(e) if e.kind()==ErrorKind::WouldBlock)
        );
        let child = offer(station.as_ref()).unwrap();
        let mut gateway = Child::accept_child_stream(worker.as_ref(), b'T').unwrap();
        assert!(
            timeout(Duration::from_millis(2), gateway.as_ref().readable())
                .await
                .is_err()
        );
        let first = Uuid::from_bytes([3; 16]);
        let other = Uuid::from_bytes([4; 16]);
        let grant = json!({"scope":"exact-group"});
        station
            .send(&json!({"grant":grant,"op":{"listen":{"endpoint":other,"sequence":8}}}))
            .await
            .unwrap();
        assert_eq!(
            worker.receive().await.unwrap()["op"]["listen"]["endpoint"],
            json!(other)
        );
        // The broker deliberately holds this new call's admission receipt.
        // Existing text still progresses only on the first call's child.
        let (text, mut product) = Transport::attached(child);
        assert!(product.send(sdk.now_ns(), b"!NEWKEY1!"));
        let exercise = async {
            let outgoing = gateway.receive().await.unwrap();
            assert_eq!(outgoing["op"]["text"]["endpoint"], json!(first));
            assert_eq!(outgoing["op"]["text"]["sequence"], 7);
            assert_eq!(outgoing["op"]["text"]["send"]["bytes_b64"], "IU5FV0tFWTEh");
            assert_eq!(outgoing["op"]["text"]["receive"], true);
            let expires = sdk.now_ns() + 1_000_000_000;
            gateway.send(&json!({"grant":grant,"endpoint":first,"sequence":7,"state":"text","sent":{"token":1,"accepted":true},
                "received":{"token":9,"expires":expires,"offset":0,"length":8,"bytes_b64":"IUlBWEtFWSE="}})).await.unwrap();
            loop {
                let now = sdk.now_ns();
                if let Some(body) = product.receive(now) {
                    assert_eq!(body, b"!IAXKEY!");
                    break;
                }
                tokio::task::yield_now().await;
            }
            // Terminal per-call child error. The parent remains authenticated.
            drop(gateway);
        };
        let (driver, ()) = timeout(Duration::from_secs(1), async {
            join!(text.run(&sdk, &grant, first, 7, || false), exercise)
        })
        .await
        .unwrap();
        assert!(driver.is_err());
        worker
            .send(&json!({"grant":grant,"endpoint":other,"sequence":8,"state":"refused"}))
            .await
            .unwrap();
        assert_eq!(station.receive().await.unwrap()["endpoint"], json!(other));
    }
}

#[cfg(test)]
mod ordering_tests {
    use super::*;

    /// Exercise the copied queues without timers or a native transport.
    fn part(token: u64, expires: u64, offset: usize, length: usize, bytes: &[u8]) -> Fragment {
        Fragment {
            token,
            expires,
            offset,
            length,
            bytes_b64: STANDARD.encode(bytes),
        }
    }

    #[test]
    fn stale_partial_replacement_and_expired_completed_packets_never_replay() {
        let (mut owner, mut peer) = Owner::pair();
        owner.receive_fragment(part(1, 10, 0, 2, b"A"), 5).unwrap();
        owner.receive_fragment(part(2, 20, 0, 1, b"B"), 10).unwrap();
        assert_eq!(peer.receive(10), Some(b"B".to_vec()));
        owner.receive_fragment(part(3, 20, 0, 1, b"C"), 20).unwrap();
        for token in 4..4 + DEPTH as u64 {
            owner
                .receive_fragment(part(token, 30, 0, 1, b"D"), 20)
                .unwrap();
        }
        assert_eq!(owner.receive.capacity(), 0);
        assert!(peer.receive(30).is_none());
        assert_eq!(owner.receive.capacity(), DEPTH);
        owner
            .receive_fragment(part(20, 40, 0, 1, b"E"), 30)
            .unwrap();
        assert_eq!(peer.receive(30), Some(b"E".to_vec()));
    }

    #[test]
    fn copied_text_requires_exact_bounds_and_contiguous_identity() {
        let (mut owner, mut peer) = Owner::pair();
        let mut refused = |item| {
            let err = owner.receive_fragment(item, 10).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidData);
            assert!(peer.receive(10).is_none());
        };
        for item in [
            part(1, 20, 0, MAX_TEXT, &vec![1; CHUNK + 3]),
            part(1, 20, 0, MAX_TEXT + 1, b"A"),
            part(0, 20, 0, 1, b"A"),
            part(1, 20, 0, 1, b""),
            part(1, 20, 0, 1, b"AB"),
            part(1, 20, 1, 2, b"B"),
        ] {
            refused(item);
        }
        owner.receive_fragment(part(1, 20, 0, 2, b"A"), 10).unwrap();
        for item in [
            part(2, 20, 1, 2, b"B"),
            part(1, 21, 1, 2, b"B"),
            part(1, 20, 1, 3, b"B"),
            part(1, 20, 0, 2, b"A"),
        ] {
            let err = owner.receive_fragment(item, 10).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidData);
            assert!(peer.receive(10).is_none());
        }
        owner.receive_fragment(part(1, 20, 1, 2, b"B"), 10).unwrap();
        assert_eq!(peer.receive(10), Some(b"AB".to_vec()));
        let err = owner
            .receive_fragment(part(1, 20, 0, 2, b"AB"), 10)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
        assert!(peer.receive(10).is_none());
    }

    #[test]
    fn credit_and_receipt_expiry_distinguish_initial_and_advisory_text() {
        let (mut owner, peer) = Owner::pair();
        assert!(!peer.send(1, b""));
        for _ in 0..DEPTH {
            assert!(peer.send(1, b"advisory"));
        }
        assert!(!peer.send(1, b"queue full"));
        owner.prepare(1 + LIFETIME).unwrap();
        assert!(owner.fragment().is_none());
        assert!(peer.send(2 + LIFETIME, b"!NEWKEY1!"));
        assert_eq!(
            owner.prepare(2 + 2 * LIFETIME).unwrap_err().kind(),
            ErrorKind::TimedOut
        );

        for (token, offset, expected) in [
            (1, None, Err(ErrorKind::InvalidData)),
            (2, Some(1), Err(ErrorKind::InvalidData)),
            (1, Some(0), Err(ErrorKind::InvalidData)),
            (1, Some(1), Ok(())),
        ] {
            let (mut owner, peer) = Owner::pair();
            if let Some(offset) = offset {
                assert!(peer.send(0, b"A"));
                owner.prepare(0).unwrap();
                owner.outbound.as_mut().unwrap().offset = offset;
            }
            let result = owner.apply_sent(Some(Sent {
                token,
                accepted: false,
            }));
            assert_eq!(result.map_err(|e| e.kind()), expected);
            assert!(owner.fragment().is_none());
        }

        for (offset, expected) in [(CHUNK, Err(ErrorKind::TimedOut)), (CHUNK + 1, Ok(()))] {
            let (mut owner, peer) = Owner::pair();
            assert!(peer.send(0, &vec![1; CHUNK + 1]));
            owner.prepare(0).unwrap();
            owner.outbound.as_mut().unwrap().offset = offset;
            assert_eq!(owner.prepare(LIFETIME).map_err(|e| e.kind()), expected);
        }
    }

    #[test]
    fn radio_cursor_advances_with_a_new_pcm_observation_in_the_same_epoch() {
        let (owner, peer) = Owner::pair_with_radio(true);
        let initial = RadioIngress {
            explicit_unkey_serial: 2,
            key_unkey_serial: Some(2),
            voice: Some(RadioVoice {
                position: 12,
                born_ns: 20,
                unkey_serial: 2,
            }),
            tagged_through: Some(120),
        };
        owner.observe_radio(Some(initial)).unwrap();
        let advanced = RadioIngress {
            voice: Some(RadioVoice {
                position: 172,
                born_ns: 20_000_020,
                unkey_serial: 2,
            }),
            tagged_through: Some(280),
            ..initial
        };
        owner.observe_radio(Some(advanced)).unwrap();
        assert_eq!(peer.radio_ingress(), Some(advanced));
    }

    #[test]
    fn radio_cursor_never_regresses_within_or_across_key_epochs() {
        let (owner, peer) = Owner::pair_with_radio(true);
        let voice = RadioVoice {
            position: 12,
            born_ns: 20,
            unkey_serial: 2,
        };
        let initial = RadioIngress {
            explicit_unkey_serial: 2,
            key_unkey_serial: Some(2),
            voice: Some(voice),
            tagged_through: Some(120),
        };
        owner.observe_radio(Some(initial)).unwrap();
        owner.observe_radio(Some(initial)).unwrap();
        let next = RadioIngress {
            explicit_unkey_serial: 3,
            key_unkey_serial: Some(3),
            ..initial
        };
        for bad in [
            RadioIngress {
                explicit_unkey_serial: 1,
                ..initial
            },
            RadioIngress {
                key_unkey_serial: None,
                ..initial
            },
            RadioIngress {
                tagged_through: None,
                ..initial
            },
            RadioIngress {
                tagged_through: Some(119),
                ..initial
            },
            RadioIngress {
                tagged_through: Some(119),
                ..next
            },
        ] {
            assert_eq!(
                owner.observe_radio(Some(bad)).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
            assert_eq!(peer.radio_ingress(), Some(initial));
        }
        for stale in [
            RadioVoice {
                position: 0,
                ..voice
            },
            RadioVoice {
                unkey_serial: 3,
                ..voice
            },
            RadioVoice {
                position: 11,
                ..voice
            },
            RadioVoice {
                born_ns: 19,
                ..voice
            },
            RadioVoice {
                unkey_serial: 1,
                ..voice
            },
        ] {
            let rejected = RadioIngress {
                voice: Some(stale),
                ..initial
            };
            assert_eq!(
                owner.observe_radio(Some(rejected)).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
            assert_eq!(peer.radio_ingress(), Some(initial));
        }
        owner.observe_radio(Some(next)).unwrap();
        assert_eq!(peer.radio_ingress(), Some(next));
    }

    #[tokio::test]
    async fn replies_cannot_replace_queued_text_without_exact_scope_and_credit() {
        use serde_json::json;
        let grant = json!({"station":"bench","grant_index":1});
        let endpoint = Uuid::from_bytes([3; 16]);
        for (field, value) in [
            ("grant", json!({"station":"bench","grant_index":2})),
            ("endpoint", json!(Uuid::from_bytes([4; 16]))),
            ("state", json!("withdrawn")),
            ("received", json!(part(20, 50, 0, 1, b"B"))),
            ("idle", serde_json::Value::Null),
        ] {
            let (host, provider) = tokio::net::UnixStream::pair().unwrap();
            let credentials = host.peer_cred().unwrap();
            let (host, provider) = tokio::join!(
                Child::connect(host, credentials.uid(), credentials.pid()),
                Child::negotiate(provider, credentials.uid())
            );
            let (mut host, mut provider) = (host.unwrap(), provider.unwrap());
            let (mut owner, mut peer) = Owner::pair();
            for token in 1..=DEPTH as u64 {
                owner
                    .receive_fragment(part(token, 50, 0, 1, b"A"), 10)
                    .unwrap();
            }
            let station = owner.turn(&mut host, &grant, endpoint, 7, 10);
            let gateway = async {
                let query = provider.receive().await.unwrap();
                assert_eq!(query["op"]["text"]["receive"], false);
                let mut reply =
                    json!({"grant":grant,"endpoint":endpoint,"sequence":7,"state":"text"});
                if field != "idle" {
                    reply[field] = value;
                }
                provider.send(&reply).await.unwrap();
            };
            let (result, ()) = tokio::join!(station, gateway);
            if field == "idle" {
                assert!(result.is_ok());
            } else {
                assert_eq!(
                    result.unwrap_err().kind(),
                    ErrorKind::InvalidData,
                    "{field}"
                );
            }
            for _ in 0..DEPTH {
                assert_eq!(peer.receive(10), Some(b"A".to_vec()));
            }
            assert!(peer.receive(10).is_none());
        }
    }
}
