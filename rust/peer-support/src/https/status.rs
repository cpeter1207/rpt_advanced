//! Bounded, read-only status streaming on an authenticated upgraded connection.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use hyper::header::{self, HeaderName, HeaderValue};
use hyper::{HeaderMap, Method, StatusCode, Version, upgrade};
use hyper_util::rt::TokioIo;
use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, sleep_until, timeout};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Error, Message,
        protocol::{CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode},
    },
};

mod compression;

const PROTOCOL: &str = "rptadv.status.v1";
const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// Highest status publication cadence in updates per second.
pub const STATUS_MAX_HZ: u8 = 15;
/// Supported meter publication cadences in updates per second.
pub const STATUS_METER_RATES: [u8; 5] = [1, 2, 5, 10, STATUS_MAX_HZ];

fn period(hz: u8) -> Duration {
    Duration::from_nanos(1_000_000_000u64.div_ceil(u64::from(hz)))
}

const STATE_LIMIT: usize = 128;
const DATA_BYTES: usize = super::http::RESPONSE_BYTES + 4096;
const IDLE: Duration = Duration::from_secs(15);
const WRITE_TIME: Duration = Duration::from_secs(2);
const FINISH_TIME: Duration = Duration::from_millis(150);

fn tokens(headers: &HeaderMap, name: HeaderName) -> impl Iterator<Item = &str> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(',').map(str::trim))
}

pub(super) struct Handshake {
    pub(super) accept: HeaderValue,
    pub(super) compression: Option<&'static str>,
}

/// Validate an upgrade independently of Product's selection and route authorization.
pub(super) fn accept_key(
    path: &str,
    method: &Method,
    version: Version,
    headers: &HeaderMap,
) -> Result<Option<Handshake>, StatusCode> {
    let offered = headers.contains_key(header::UPGRADE)
        || headers.contains_key(header::SEC_WEBSOCKET_KEY)
        || headers.contains_key(header::SEC_WEBSOCKET_PROTOCOL)
        || headers.contains_key(header::SEC_WEBSOCKET_VERSION);
    if method != Method::GET || !path.ends_with("/status/stream/") || !offered {
        return Ok(None);
    }
    let bad = StatusCode::BAD_REQUEST;
    if version != Version::HTTP_11
        || !tokens(headers, header::CONNECTION).any(|v| v.eq_ignore_ascii_case("upgrade"))
        || !super::http::single(headers, header::UPGRADE)?
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"))
        || super::http::single(headers, header::SEC_WEBSOCKET_VERSION)?
            .is_none_or(|v| v.as_bytes() != b"13")
        || !tokens(headers, header::SEC_WEBSOCKET_PROTOCOL).any(|v| v == PROTOCOL)
    {
        return Err(bad);
    }
    let key = super::http::single(headers, header::SEC_WEBSOCKET_KEY)?.ok_or(bad)?;
    if !STANDARD
        .decode(key.as_bytes())
        .is_ok_and(|bytes| bytes.len() == 16)
    {
        return Err(bad);
    }
    let mut digest = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
    digest.update(key.as_bytes());
    digest.update(GUID);
    let accept = HeaderValue::from_str(&STANDARD.encode(digest.finish())).map_err(|_| bad)?;
    Ok(Some(Handshake {
        accept,
        compression: compression::offer(headers),
    }))
}

pub(super) fn switch(
    handshake: Handshake,
) -> hyper::Response<http_body_util::Full<hyper::body::Bytes>> {
    let mut response = hyper::Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_ACCEPT, handshake.accept)
        .header(header::SEC_WEBSOCKET_PROTOCOL, PROTOCOL)
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(extension) = handshake.compression {
        response = response.header(header::SEC_WEBSOCKET_EXTENSIONS, extension);
    }
    response
        .body(http_body_util::Full::default())
        .expect("validated websocket response")
}

/// Reason a subscriber needs a new capture.
#[derive(Clone, Copy, Serialize, serde::Deserialize)]
pub enum StatusResyncReason {
    /// A producer lost a state edge.
    ProducerLoss,
    /// A subscriber exhausted its reliable state lane.
    StateOverflow,
    /// A stream writer exceeded its deadline.
    SlowReader,
}
impl StatusResyncReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::ProducerLoss => "producer_loss",
            Self::StateOverflow => "state_overflow",
            Self::SlowReader => "slow_reader",
        }
    }
}

/// One full meter observation and its stable, port-scoped wire identity.
#[derive(Clone)]
pub struct StatusMeter {
    key: Arc<str>,
    value: Arc<Value>,
}

impl StatusMeter {
    /// Construct a reading identified by its scope, stage and signal.
    pub fn new(key: String, value: Arc<Value>) -> Self {
        Self {
            key: key.into(),
            value,
        }
    }
}

/// Compare delivered observations without treating sample positions as level changes.
pub fn same_status_observation(previous: &Value, current: &Value) -> bool {
    match (previous, current) {
        (Value::Object(a), Value::Object(b)) => {
            let meaningful = |key: &str| {
                !matches!(
                    key,
                    "observed_at"
                        | "monotonic_ms"
                        | "receive_sample_monotonic_ms"
                        | "valid_samples"
                        | "first_sample"
                        | "end_sample"
                        | "first_rtp_timestamp"
                        | "end_rtp_timestamp"
                )
            };
            a.keys()
                .filter(|key| meaningful(key))
                .eq(b.keys().filter(|key| meaningful(key)))
                && a.iter()
                    .filter(|(key, _)| meaningful(key))
                    .all(|(key, value)| same_status_observation(value, &b[key]))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_status_observation(a, b))
        }
        _ => previous == current,
    }
}

/// Renew unchanged valid samples halfway to expiry, leaving room for stream pacing.
fn meter_observation_due(previous: &Value, current: &Value) -> bool {
    if !same_status_observation(previous, current) {
        return true;
    }
    if current["quality"] != "valid" {
        return false;
    }
    let Some(freshness_ms) = current["freshness_ms"].as_u64().filter(|&ms| ms > 0) else {
        return false;
    };
    let monotonic_ms = |value: &Value| value["monotonic_ms"].as_str()?.parse::<u64>().ok();
    monotonic_ms(previous)
        .zip(monotonic_ms(current))
        .is_some_and(|(last, next)| next.saturating_sub(last) >= freshness_ms.div_ceil(2))
}

#[derive(Clone)]
struct MeterBatch {
    records: Arc<[StatusMeter]>,
    serial: u64,
    offset: usize,
}

struct Inbox {
    events: VecDeque<Arc<Value>>,
    meters: Option<MeterBatch>,
    meter_serial: u64,
    sent_meters: BTreeMap<Arc<str>, Arc<Value>>,
    superseded_meters: u64,
    resync: Option<StatusResyncReason>,
    publisher_alive: bool,
    reader_alive: bool,
}

struct Lanes {
    inbox: Mutex<Inbox>,
    wake: Notify,
}

/// Per-subscriber publication handle. No socket work happens in its methods.
pub struct StatusPublisher {
    shared: Arc<Lanes>,
    meters_enabled: bool,
}

impl StatusPublisher {
    /// True if this subscriber still accepts observations.
    pub fn is_open(&self) -> bool {
        let inbox = self.shared.inbox.lock().expect("status stream");
        inbox.reader_alive && inbox.resync.is_none()
    }

    /// Publish an ordered event. Product supplies envelope fields other than type, boot and seq.
    pub fn event(&self, event: Arc<Value>) -> bool {
        let accepted = {
            let mut inbox = self.shared.inbox.lock().expect("status stream");
            if !inbox.reader_alive || inbox.resync.is_some() {
                return false;
            }
            if inbox.events.len() == STATE_LIMIT {
                inbox.resync = Some(StatusResyncReason::StateOverflow);
                false
            } else if event.as_object().is_none_or(|fields| {
                ["type", "boot_id", "seq"]
                    .iter()
                    .any(|key| fields.contains_key(*key))
            }) {
                inbox.resync = Some(StatusResyncReason::ProducerLoss);
                false
            } else {
                inbox.events.push_back(event);
                true
            }
        };
        self.shared.wake.notify_one();
        accepted
    }

    /// Start change detection from the observations in the initial snapshot.
    pub fn seed_meters(&self, meters: impl IntoIterator<Item = StatusMeter>) {
        self.shared.inbox.lock().expect("status stream").sent_meters =
            meters.into_iter().map(|row| (row.key, row.value)).collect();
    }

    /// Compare the current capture to what this reader actually received. A newer
    /// capture can supersede unsent values without losing changes in other meters.
    pub fn meters(&self, meters: &[StatusMeter]) {
        if !self.meters_enabled {
            return;
        }
        let retired = {
            let mut inbox = self.shared.inbox.lock().expect("status stream");
            if !inbox.reader_alive || inbox.resync.is_some() {
                return;
            }
            let keys = meters
                .iter()
                .map(|meter| &meter.key)
                .collect::<BTreeSet<_>>();
            inbox.sent_meters.retain(|key, _| keys.contains(key));
            let changed = meters
                .iter()
                .filter(|row| {
                    inbox
                        .sent_meters
                        .get(&row.key)
                        .is_none_or(|value| meter_observation_due(value, &row.value))
                })
                .cloned()
                .collect::<Vec<_>>();
            if changed.is_empty() && inbox.meters.is_none() {
                return;
            }
            inbox.meter_serial = inbox.meter_serial.saturating_add(1);
            let batch = (!changed.is_empty()).then_some(MeterBatch {
                records: changed.into(),
                serial: inbox.meter_serial,
                offset: 0,
            });
            let retired = std::mem::replace(&mut inbox.meters, batch);
            if retired.is_some() {
                inbox.superseded_meters = inbox.superseded_meters.saturating_add(1);
            }
            retired
        };
        drop(retired);
        self.shared.wake.notify_one();
    }

    /// Retire pending old-epoch meters with the Product state transition that invalidates them.
    pub fn invalidate_meters(&self) {
        let retired = self
            .shared
            .inbox
            .lock()
            .expect("status stream")
            .meters
            .take();
        drop(retired);
    }

    /// Report a state gap without waiting for the subscriber.
    pub fn resync(&self, reason: StatusResyncReason) {
        self.shared
            .inbox
            .lock()
            .expect("status stream")
            .resync
            .get_or_insert(reason);
        self.shared.wake.notify_one();
    }
}

impl Drop for StatusPublisher {
    fn drop(&mut self) {
        self.shared
            .inbox
            .lock()
            .expect("status stream")
            .publisher_alive = false;
        self.shared.wake.notify_one();
    }
}

/// Snapshot pages and ordered publications for one admitted status WebSocket.
pub struct StatusStream {
    shared: Arc<Lanes>,
    boot_id: String,
    pages: VecDeque<Value>,
    interval: Option<Duration>,
    meter_due: Instant,
    update_due: Instant,
    events_in_update: usize,
    meter_in_update: bool,
}

enum Outgoing {
    Snapshot(Value),
    Event(Arc<Value>),
    Meters(MeterBatch, u64),
    Resync(StatusResyncReason),
    Closed,
}

impl StatusStream {
    /// Allocate one pair. A missing meter rate disables the meter lane.
    pub fn new(
        boot_id: String,
        snapshot_pages: Vec<Value>,
        meter_hz: Option<u8>,
    ) -> (StatusPublisher, Self) {
        let shared = Arc::new(Lanes {
            inbox: Mutex::new(Inbox {
                events: VecDeque::with_capacity(STATE_LIMIT),
                meters: None,
                meter_serial: 0,
                sent_meters: BTreeMap::new(),
                superseded_meters: 0,
                resync: None,
                publisher_alive: true,
                reader_alive: true,
            }),
            wake: Notify::new(),
        });
        let interval = meter_hz
            .filter(|hz| STATUS_METER_RATES.contains(hz))
            .map(period);
        (
            StatusPublisher {
                shared: shared.clone(),
                meters_enabled: interval.is_some(),
            },
            Self {
                boot_id,
                shared,
                pages: snapshot_pages.into(),
                interval,
                meter_due: Instant::now(),
                update_due: Instant::now(),
                events_in_update: 0,
                meter_in_update: false,
            },
        )
    }

    /// Complete the initial capture outside the publisher's state boundary.
    pub fn set_snapshot_pages(&mut self, snapshot_pages: Vec<Value>) {
        self.pages = snapshot_pages.into();
    }

    pub(super) fn ready(&self) -> bool {
        let inbox = self.shared.inbox.lock().expect("status stream");
        !self.pages.is_empty() && inbox.publisher_alive && inbox.resync.is_none()
    }

    async fn next(&mut self, first: bool) -> Outgoing {
        // A gap during the opening handshake can interrupt later pages, but the
        // first frame still identifies the captured cut established by 101.
        if first && let Some(page) = self.pages.pop_front() {
            return Outgoing::Snapshot(page);
        }
        loop {
            let wake_at = {
                let mut inbox = self.shared.inbox.lock().expect("status stream");
                if let Some(reason) = inbox.resync {
                    return Outgoing::Resync(reason);
                }
                if !inbox.publisher_alive {
                    return Outgoing::Closed;
                }
                if let Some(page) = self.pages.pop_front() {
                    return Outgoing::Snapshot(page);
                }
                let now = Instant::now();
                // The rate caps publication batches. Keep all ordered state edges
                // within a batch even when several edges have the same deadline.
                let meter_ready = inbox.meters.is_some() && now >= self.meter_due;
                if !self.meter_in_update
                    && self.events_in_update == 0
                    && now >= self.update_due
                    && (!inbox.events.is_empty() || meter_ready)
                {
                    self.update_due = now + period(STATUS_MAX_HZ);
                    self.events_in_update = inbox.events.len();
                    self.meter_in_update = meter_ready;
                }
                if self.events_in_update != 0 {
                    self.events_in_update -= 1;
                    return Outgoing::Event(inbox.events.pop_front().expect("admitted event"));
                }
                if self.meter_in_update {
                    if inbox.events.is_empty()
                        && let Some(batch) = inbox.meters.as_ref()
                    {
                        return Outgoing::Meters(batch.clone(), inbox.superseded_meters);
                    }
                    self.meter_in_update = false;
                }
                if inbox.events.is_empty() {
                    inbox
                        .meters
                        .as_ref()
                        .map(|_| self.meter_due.max(self.update_due))
                } else {
                    Some(self.update_due)
                }
            };
            tokio::select! {
                _ = self.shared.wake.notified() => {}
                _ = async { if let Some(due) = wake_at { sleep_until(due).await } else { std::future::pending::<()>().await } } => {}
            }
        }
    }

    // A newer batch, loss, or state edge can arrive while this chunk is encoded.
    // Check the slot again before attempting any write, without waiting under the lock.
    fn admit_meter_chunk(&mut self, batch: &MeterBatch, count: usize) -> bool {
        let mut inbox = self.shared.inbox.lock().expect("status stream");
        if inbox.resync.is_some() || !inbox.events.is_empty() || !inbox.publisher_alive {
            return false;
        }
        let Some(current) = inbox
            .meters
            .as_mut()
            .filter(|current| current.serial == batch.serial && current.offset == batch.offset)
        else {
            return false;
        };
        if count != 0 {
            if current.offset == 0 {
                self.meter_due = Instant::now() + self.interval.expect("meter rate selected");
            }
            current.offset += count;
            if current.offset == current.records.len() {
                inbox.meters = None;
                self.meter_in_update = false;
            }
            for row in &batch.records[batch.offset..batch.offset + count] {
                inbox
                    .sent_meters
                    .insert(Arc::clone(&row.key), Arc::clone(&row.value));
            }
        }
        true
    }
}

impl Drop for StatusStream {
    fn drop(&mut self) {
        let (events, meters) = {
            let mut inbox = self.shared.inbox.lock().expect("status stream");
            inbox.reader_alive = false;
            (std::mem::take(&mut inbox.events), inbox.meters.take())
        };
        drop((events, meters));
    }
}

#[derive(Serialize)]
struct Envelope<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    boot_id: &'a str,
    seq: String,
    #[serde(flatten)]
    payload: Payload<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Payload<'a> {
    Snapshot { data: &'a Value },
    Event(&'a Map<String, Value>),
    MeterCount { superseded_meters: String },
    Resync { reason: &'static str },
}

struct BoundedFrame {
    bytes: Vec<u8>,
    limit: usize,
}

impl BoundedFrame {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }

    fn message(self) -> Option<Message> {
        Some(Message::text(String::from_utf8(self.bytes).ok()?))
    }
}
impl Write for BoundedFrame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MeterBatch {
    fn encode(&self, boot_id: &str, seq: u64, superseded: u64) -> Option<(Message, usize)> {
        let mut frame = BoundedFrame::new(super::http::RESPONSE_BYTES - 2);
        serde_json::to_writer(
            &mut frame,
            &Envelope {
                kind: "meters",
                boot_id,
                seq: seq.to_string(),
                payload: Payload::MeterCount {
                    superseded_meters: superseded.to_string(),
                },
            },
        )
        .ok()?;
        // Append the data array to the generated object. Each item is individually serialized
        // and either retained whole or left for the next bounded message.
        debug_assert_eq!(frame.bytes.last(), Some(&b'}'));
        frame.bytes.pop();
        frame.write_all(br#","data":["#).ok()?;
        let mut count = 0;
        for record in &self.records[self.offset..] {
            let mark = frame.bytes.len();
            if (count != 0 && frame.write_all(b",").is_err())
                || serde_json::to_writer(&mut frame, record.value.as_ref()).is_err()
            {
                frame.bytes.truncate(mark);
                break;
            }
            count += 1;
        }
        if count == 0 {
            return None;
        }
        frame.limit += 2;
        frame.write_all(b"]}").ok()?;
        Some((frame.message()?, count))
    }
}

impl Outgoing {
    fn encode(&self, boot_id: &str, seq: u64) -> Option<(Message, usize)> {
        let (kind, payload) = match self {
            Self::Snapshot(data) => ("snapshot", Payload::Snapshot { data }),
            Self::Event(event) => ("event", Payload::Event(event.as_object()?)),
            Self::Meters(batch, superseded) => return batch.encode(boot_id, seq, *superseded),
            Self::Resync(reason) => (
                "resync_required",
                Payload::Resync {
                    reason: reason.as_str(),
                },
            ),
            Self::Closed => return None,
        };
        let mut encoded = BoundedFrame::new(DATA_BYTES);
        serde_json::to_writer(
            &mut encoded,
            &Envelope {
                kind,
                boot_id,
                seq: seq.to_string(),
                payload,
            },
        )
        .ok()?;
        Some((encoded.message()?, 0))
    }
}

/// Authorization against the listener's current trust snapshot.
pub(super) enum Authorization {
    Allowed,
    Denied,
    Stopped,
}

async fn close(
    socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    code: CloseCode,
    reason: &'static str,
) {
    let _ = timeout(
        FINISH_TIME,
        socket.send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        }))),
    )
    .await;
}

async fn close_if_unauthorized(
    socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    authorization: Authorization,
) -> bool {
    let (code, reason) = match authorization {
        Authorization::Allowed => return false,
        Authorization::Denied => (CloseCode::Policy, "authorization_expired"),
        Authorization::Stopped => (CloseCode::Away, "shutdown"),
    };
    close(socket, code, reason).await;
    true
}

// Only the API side owns WebSocket framing, compression, heartbeats and
// per-client reauthorization. The station publishes one bounded ordered cut.
use super::http::relay::Link;

#[derive(Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Packet {
    frame: String,
    reason: Option<StatusResyncReason>,
}

pub(super) enum Feed {
    Local(StatusStream),
    Remote(tokio::sync::mpsc::Receiver<Packet>),
}

impl From<StatusStream> for Feed {
    fn from(stream: StatusStream) -> Self {
        Self::Local(stream)
    }
}

impl Feed {
    pub(super) fn remote(mut link: Link) -> Self {
        let (writer, reader) = tokio::sync::mpsc::channel(1);
        // read_exact is not cancellation-safe. Keep a single reader across
        // heartbeat and authorization ticks, stopping when the upgrade dies.
        tokio::spawn(async move {
            loop {
                let bytes = tokio::select! {
                    _ = writer.closed() => break,
                    result = link.receive_bytes() => result,
                };
                let Ok(bytes) = bytes else { break };
                let Ok(packet) = serde_json::from_slice::<Packet>(&bytes) else {
                    break;
                };
                if packet.frame.len() > DATA_BYTES || writer.send(packet).await.is_err() {
                    break;
                }
            }
        });
        Self::Remote(reader)
    }

    pub(super) async fn frame(&mut self, seq: u64) -> Option<Frame> {
        match self {
            Self::Remote(reader) => reader.recv().await.map(|packet| Frame {
                message: Message::text(packet.frame),
                reason: packet.reason,
                meter: None,
            }),
            Self::Local(stream) => {
                let outgoing = stream.next(seq == 1).await;
                if matches!(outgoing, Outgoing::Closed) {
                    return None;
                }
                let encoded = outgoing.encode(&stream.boot_id, seq);
                let meter = match &outgoing {
                    Outgoing::Meters(batch, _) => Some((
                        batch.clone(),
                        encoded.as_ref().map_or(0, |(_, count)| *count),
                    )),
                    _ => None,
                };
                let (message, reason) = match encoded {
                    Some((message, _)) => {
                        let reason = match outgoing {
                            Outgoing::Resync(reason) => Some(reason),
                            _ => None,
                        };
                        (message, reason)
                    }
                    None => {
                        let reason = StatusResyncReason::ProducerLoss;
                        let (message, _) = Outgoing::Resync(reason)
                            .encode(&stream.boot_id, seq)
                            .expect("bounded resync envelope");
                        (message, Some(reason))
                    }
                };
                Some(Frame {
                    message,
                    reason,
                    meter,
                })
            }
        }
    }

    // Authorization can observe a newer capture after encoding. Commit the
    // chunk only at the owning stream's final write boundary.
    fn current(&mut self, frame: &Frame) -> bool {
        match (self, &frame.meter) {
            (Self::Local(stream), Some((batch, count))) => stream.admit_meter_chunk(batch, *count),
            _ => true,
        }
    }
}

pub(super) struct Frame {
    pub(super) message: Message,
    pub(super) reason: Option<StatusResyncReason>,
    meter: Option<(MeterBatch, usize)>,
}

pub(super) async fn publish(stream: StatusStream, mut link: Link) -> io::Result<()> {
    let mut stream = Feed::Local(stream);
    let mut seq = 1u64;
    loop {
        let frame = tokio::select! {
            biased;
            _ = link.interrupted() => return Ok(()),
            frame = stream.frame(seq) => frame,
        };
        let Some(frame) = frame else { return Ok(()) };
        if !stream.send_frame(frame, &mut link, &mut seq).await? {
            return Ok(());
        }
    }
}

impl Feed {
    // Don't advance the sequence for a measurement superseded while encoding.
    async fn send_frame(
        &mut self,
        frame: Frame,
        link: &mut Link,
        seq: &mut u64,
    ) -> io::Result<bool> {
        if !self.current(&frame) {
            return Ok(true);
        }
        let Frame {
            message, reason, ..
        } = frame;
        let packet = Packet {
            frame: message
                .into_text()
                .expect("serialized status text")
                .to_string(),
            reason,
        };
        timeout(WRITE_TIME, link.send(&packet)).await??;
        *seq = seq.saturating_add(1);
        Ok(reason.is_none())
    }
}

/// Keep the socket and subscription on the exact TLS listener connection owner.
pub(super) async fn run(
    upgraded: upgrade::OnUpgrade,
    stream: impl Into<Feed>,
    compressed: bool,
    authorization: impl FnMut() -> Authorization,
    stop: watch::Receiver<bool>,
) {
    let Ok(Ok(upgraded)) = timeout(WRITE_TIME, upgraded).await else {
        return;
    };
    let config = WebSocketConfig::default()
        .read_buffer_size(4096)
        .write_buffer_size(0)
        .max_write_buffer_size(DATA_BYTES + 2048)
        .max_message_size(Some(1024))
        .max_frame_size(Some(1024));
    let socket =
        WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config)).await;
    stream_status(socket, stream, compressed, authorization, stop, IDLE).await;
}

async fn stream_status(
    mut socket: WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    stream: impl Into<Feed>,
    compressed: bool,
    mut authorization: impl FnMut() -> Authorization,
    mut stop: watch::Receiver<bool>,
    idle_period: Duration,
) {
    let mut stream = stream.into();
    let mut encoder = compressed.then(compression::Encoder::new);
    let mut policy = tokio::time::interval(Duration::from_secs(1));
    let mut idle = Instant::now() + idle_period;
    let mut awaiting_pong = None;
    let mut ping_nonce = 0u64;
    let mut seq = 1u64;
    loop {
        tokio::select! {
            biased;
            _ = async { let _ = stop.wait_for(|stopping| *stopping).await; } => {
                close(&mut socket, CloseCode::Away, "shutdown").await;
                break;
            }
            _ = policy.tick() => {
                if close_if_unauthorized(&mut socket, authorization()).await {
                    break;
                }
            }
            _ = sleep_until(idle) => {
                if awaiting_pong.is_some() {
                    close(&mut socket, CloseCode::Away, "heartbeat_timeout").await;
                    break;
                }
                ping_nonce = ping_nonce.wrapping_add(1);
                let payload = ping_nonce.to_be_bytes().to_vec();
                if !matches!(timeout(WRITE_TIME, socket.send(Message::Ping(payload.clone().into()))).await, Ok(Ok(()))) {
                    close(&mut socket, CloseCode::Again, "slow_reader").await;
                    break;
                }
                awaiting_pong = Some(payload);
                idle = Instant::now() + idle_period;
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Ping(_))) => {
                        // Reading Ping queues the required Pong in tungstenite.
                        if !matches!(timeout(WRITE_TIME, socket.flush()).await, Ok(Ok(()))) {
                            close(&mut socket, CloseCode::Again, "slow_reader").await;
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(payload))) => {
                        if awaiting_pong.as_deref() == Some(payload.as_ref()) {
                            awaiting_pong = None;
                        }
                    }
                    Some(Ok(Message::Close(_))) => {
                        let _ = timeout(FINISH_TIME, socket.flush()).await;
                        break;
                    }
                    Some(Ok(_)) | Some(Err(Error::Capacity(_))) => {
                        close(&mut socket, CloseCode::Policy, "application_frames_forbidden").await;
                        break;
                    }
                    Some(Err(Error::Protocol(_))) => {
                        close(&mut socket, CloseCode::Protocol, "invalid_frame").await;
                        break;
                    }
                    Some(Err(_)) | None => break,
                }
                if awaiting_pong.is_none() {
                    idle = Instant::now() + idle_period;
                }
            }
            frame = stream.frame(seq) => {
                let Some(frame) = frame else {
                    close(&mut socket, CloseCode::Away, "publisher_stopped").await;
                    break;
                };
                if close_if_unauthorized(&mut socket, authorization()).await {
                    break;
                }
                if !stream.current(&frame) { continue; }
                let Frame {message,reason:resync,..} = frame;
                let message = match &mut encoder {
                    Some(encoder) => encoder.encode(message),
                    None => message,
                };
                if !matches!(timeout(WRITE_TIME, socket.send(message)).await, Ok(Ok(()))) {
                    close(&mut socket, CloseCode::Again, StatusResyncReason::SlowReader.as_str()).await;
                    break;
                }
                if let Some(reason) = resync {
                    close(&mut socket, CloseCode::Again, reason.as_str()).await;
                    break;
                }
                seq = seq.saturating_add(1);
                if awaiting_pong.is_none() {
                    idle = Instant::now() + idle_period;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::pin::Pin;
    use std::task::{Context as TaskContext, Poll};
    use tokio::io::{DuplexStream, ReadBuf, duplex};

    struct FailedWrite {
        socket: DuplexStream,
        attempted: Arc<Mutex<Vec<u8>>>,
    }

    impl AsyncRead for FailedWrite {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut TaskContext<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.socket).poll_read(cx, buffer)
        }
    }

    impl AsyncWrite for FailedWrite {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut TaskContext<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            if let Some(first) = bytes.first() {
                self.attempted.lock().unwrap().push(first & 0x0f);
            }
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn websocket_retires_after_required_control_or_snapshot_writes_fail() {
        for (role, incoming, pages, idle, first_opcode) in [
            (Role::Client, None, Vec::new(), Duration::ZERO, 9),
            (
                Role::Client,
                Some(Message::Ping(b"status".to_vec().into())),
                Vec::new(),
                IDLE,
                10,
            ),
            (Role::Client, None, vec![json!({"port":"radio"})], IDLE, 1),
            (
                Role::Server,
                Some(Message::text("status")),
                Vec::new(),
                IDLE,
                8,
            ),
        ] {
            let (server, peer) = duplex(4096);
            let attempted = Arc::new(Mutex::new(Vec::new()));
            let server = FailedWrite {
                socket: server,
                attempted: Arc::clone(&attempted),
            };
            let socket = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
            let mut peer = WebSocketStream::from_raw_socket(peer, role, None).await;
            if let Some(message) = incoming {
                peer.send(message).await.unwrap();
            }
            let (_stop, stopping) = watch::channel(false);
            let (publisher, stream) = StatusStream::new("boot".into(), pages, None);
            timeout(
                Duration::from_secs(1),
                stream_status(
                    socket,
                    stream,
                    false,
                    || Authorization::Allowed,
                    stopping,
                    idle,
                ),
            )
            .await
            .expect("failed status stream must retire");
            assert_eq!(attempted.lock().unwrap().first(), Some(&first_opcode));
            assert!(!publisher.is_open());
        }
    }

    #[tokio::test]
    async fn missing_http_upgrade_releases_the_status_subscription() {
        let mut request = hyper::Request::new(());
        let (publisher, stream) =
            StatusStream::new("boot".into(), vec![json!({"port":"radio"})], None);
        let (_stop, stopping) = watch::channel(false);
        run(
            upgrade::on(&mut request),
            stream,
            false,
            || panic!("no connection was upgraded"),
            stopping,
        )
        .await;
        assert!(!publisher.is_open());
    }

    #[tokio::test]
    async fn websocket_rechecks_encoded_meter_data_before_sending() {
        use std::cell::Cell;

        let (server, peer) = duplex(4096);
        let socket = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let mut peer = WebSocketStream::from_raw_socket(peer, Role::Client, None).await;
        let (publisher, stream) =
            StatusStream::new("boot".into(), vec![json!({"port":"radio"})], Some(15));
        let (_stop, stopping) = watch::channel(false);
        let published = Cell::new(false);
        let superseded = Cell::new(false);
        // Both the initial interval tick and the opening snapshot authorize.
        // Wait for both to avoid superseding the sample before encoding it.
        let initial_checks = Cell::new(0);
        let ready = tokio::sync::Notify::new();
        let recent = json!({"level":-20});
        let authorize = || {
            initial_checks.set(initial_checks.get() + 1);
            if initial_checks.get() == 2 {
                ready.notify_one();
            }
            if published.get() && !superseded.replace(true) {
                publisher.meters(&[reading("rx", recent.clone())]);
            }
            Authorization::Allowed
        };
        let read_and_send = async {
            let snapshot = peer.next().await.unwrap().unwrap();
            let value: Value = serde_json::from_str(snapshot.to_text().unwrap()).unwrap();
            assert_eq!(value["type"], "snapshot");

            ready.notified().await;
            publisher.meters(&[reading("rx", json!({"level":-40}))]);
            published.set(true);
            let meter = peer.next().await.unwrap().unwrap();
            let value: Value = serde_json::from_str(meter.to_text().unwrap()).unwrap();
            assert_eq!(value["data"], json!([recent]));
            peer.send(Message::Close(None)).await.unwrap();
        };
        timeout(Duration::from_secs(1), async {
            tokio::join!(
                stream_status(socket, stream, false, authorize, stopping, IDLE),
                read_and_send,
            );
        })
        .await
        .expect("both status-stream peers must complete");
        assert!(superseded.get());
    }

    #[test]
    fn meter_frame_at_capacity_leaves_the_next_observation_whole() {
        let sample = |data| reading("rx", json!({ "data": data }));
        let batch = MeterBatch {
            records: Arc::from([sample(String::new())]),
            serial: 1,
            offset: 0,
        };
        let overhead = batch
            .encode("boot", 1, 0)
            .unwrap()
            .0
            .into_text()
            .unwrap()
            .len();
        let data = "0".repeat(super::super::http::RESPONSE_BYTES - overhead);
        let first = sample(data);
        let batch = MeterBatch {
            records: Arc::from([first.clone(), sample("next".to_owned())]),
            serial: 1,
            offset: 0,
        };
        let (message, used) = batch.encode("boot", 1, 0).unwrap();
        assert_eq!(used, 1);
        let message = message.into_text().unwrap();
        assert_eq!(message.len(), super::super::http::RESPONSE_BYTES);
        let decoded: Value = serde_json::from_str(&message).unwrap();
        assert_eq!(decoded["data"][0], *first.value);

        let mut buffer = BoundedFrame::new(1);
        buffer.write_all(b"a").unwrap();
        buffer.flush().unwrap();
        assert_eq!(buffer.bytes, b"a");
    }

    #[test]
    fn websocket_compression_is_negotiated_only_for_supported_offers() {
        let mut headers = HeaderMap::new();
        assert!(compression::offer(&headers).is_none());
        headers.insert(header::SEC_WEBSOCKET_EXTENSIONS, HeaderValue::from_static(
            "permessage-deflate; server_max_window_bits=10, permessage-deflate; client_max_window_bits",
        ));
        assert_eq!(
            compression::offer(&headers),
            Some("permessage-deflate; server_no_context_takeover")
        );
        headers.insert(header::SEC_WEBSOCKET_EXTENSIONS, HeaderValue::from_static(
            "permessage-deflate; unknown, permessage-deflate; client_max_window_bits=8; client_max_window_bits",
        ));
        assert!(compression::offer(&headers).is_none());
        headers.insert(
            header::SEC_WEBSOCKET_EXTENSIONS,
            HeaderValue::from_static("x-status, permessage-deflate; server_max_window_bits=\"15\""),
        );
        assert_eq!(
            compression::offer(&headers),
            Some("permessage-deflate; server_no_context_takeover; server_max_window_bits=15")
        );
    }

    #[test]
    fn websocket_compression_produces_independently_decodable_frames() {
        use flate2::{Decompress, FlushDecompress};
        let input = "status meter JSON ".repeat(256);
        let mut compressor = compression::Encoder::new();
        for _ in 0..2 {
            // The sync trailer cannot fit in two bytes. Send the original text in this case.
            assert!(matches!(
                compressor.encode(Message::text("{}")),
                Message::Text(text) if text.as_bytes() == b"{}"
            ));
            let Message::Frame(frame) = compressor.encode(Message::text(input.clone())) else {
                panic!("expected a compressed text frame");
            };
            assert!(frame.header().rsv1);
            let mut bytes = frame.into_payload().to_vec();
            assert!(bytes.len() < input.len() / 2);
            bytes.extend_from_slice(&[0, 0, 255, 255]);
            let mut output = Vec::with_capacity(input.len() + 1);
            Decompress::new(false)
                .decompress_vec(&bytes, &mut output, FlushDecompress::Sync)
                .unwrap();
            assert_eq!(output, input.as_bytes());
        }
        assert!(matches!(
            compressor.encode(Message::Ping(b"ping".to_vec().into())),
            Message::Ping(_)
        ));
    }

    fn reading(key: &str, value: Value) -> StatusMeter {
        StatusMeter::new(key.into(), Arc::new(value))
    }

    #[test]
    fn websocket_upgrade_requires_the_status_protocol_and_a_valid_key() {
        let path = "/status/stream/";
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, Upgrade"),
        );
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(
            header::SEC_WEBSOCKET_VERSION,
            HeaderValue::from_static("13"),
        );
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static(PROTOCOL),
        );
        headers.insert(
            header::SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        let accepted = accept_key(path, &Method::GET, Version::HTTP_11, &headers)
            .unwrap()
            .unwrap();
        assert_eq!(accepted.accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert!(
            accept_key("/status/", &Method::GET, Version::HTTP_11, &headers)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            accept_key(path, &Method::GET, Version::HTTP_10, &headers),
            Err(StatusCode::BAD_REQUEST)
        ));
        for (name, value) in [
            (header::CONNECTION, "keep-alive"),
            (header::UPGRADE, "h2c"),
            (header::SEC_WEBSOCKET_VERSION, "12"),
            (header::SEC_WEBSOCKET_PROTOCOL, "other-protocol"),
            (header::SEC_WEBSOCKET_KEY, "dGhl"),
        ] {
            let mut invalid = headers.clone();
            invalid.insert(name, HeaderValue::from_static(value));
            assert!(matches!(
                accept_key(path, &Method::GET, Version::HTTP_11, &invalid),
                Err(StatusCode::BAD_REQUEST)
            ));
        }
    }

    #[tokio::test]
    async fn producer_loss_keeps_the_opening_cut_and_retires_the_subscription() {
        let snapshot = json!({"name": "radio"});
        let (publisher, mut stream) = StatusStream::new(
            "boot".into(),
            vec![snapshot.clone(), json!({"next": 2})],
            None,
        );
        assert!(stream.ready());
        publisher.meters(&[reading("rx", json!({"peak_dbfs": -12}))]);
        assert!(publisher.event(Arc::new(json!({"kind": "port.changed"}))));
        assert!(!publisher.event(Arc::new(json!({"seq": "42"}))));
        assert!(!publisher.is_open());
        assert!(!publisher.event(Arc::new(json!({"kind": "port.changed"}))));
        assert!(!stream.ready());

        let encode = |outgoing: Outgoing, seq| -> Value {
            let (message, _) = outgoing.encode("boot", seq).unwrap();
            serde_json::from_str(&message.into_text().unwrap()).unwrap()
        };
        assert_eq!(
            encode(stream.next(true).await, 1),
            json!({"type": "snapshot", "boot_id": "boot", "seq": "1", "data": snapshot})
        );
        assert_eq!(
            encode(stream.next(false).await, 2),
            json!({"type": "resync_required", "boot_id": "boot", "seq": "2", "reason": "producer_loss"})
        );

        let (publisher, mut stream) =
            StatusStream::new("boot".into(), vec![json!({"name": "radio"})], Some(15));
        drop(publisher);
        assert!(!stream.ready());
        assert!(matches!(
            timeout(Duration::from_secs(1), stream.next(false))
                .await
                .unwrap(),
            Outgoing::Closed
        ));
        assert!(Outgoing::Closed.encode("boot", 1).is_none());
    }

    #[tokio::test]
    async fn large_meter_samples_are_sent_whole_across_frames() {
        let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(15));
        let unit = "0".repeat(super::super::http::RESPONSE_BYTES / 2);
        let first = json!({"trace": unit});
        let second = json!({"trace": unit, "channel": "tx"});
        publisher.meters(&[reading("rx", first.clone()), reading("tx", second.clone())]);

        for (seq, expected) in [(1, first), (2, second)] {
            let outgoing = timeout(Duration::from_secs(1), stream.next(false))
                .await
                .unwrap();
            let (frame, count) = outgoing.encode("boot", seq).unwrap();
            assert_eq!(count, 1);
            let decoded: Value = serde_json::from_str(&frame.into_text().unwrap()).unwrap();
            assert_eq!(decoded["data"], json!([expected]));
            let Outgoing::Meters(batch, _) = outgoing else {
                panic!("expected a meter batch");
            };
            assert!(stream.admit_meter_chunk(&batch, count));
        }
    }

    #[tokio::test]
    async fn silent_meter_does_not_publish_for_a_timestamp_change() {
        let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(15));
        publisher.seed_meters([reading(
            "rx",
            json!({"peak_dbfs":null,"monotonic_ms":"1","quality":"valid","signal_state":"silence"}),
        )]);
        publisher.meters(&[reading(
            "rx",
            json!({"peak_dbfs":null,"monotonic_ms":"2","quality":"valid","signal_state":"silence"}),
        )]);
        assert!(
            timeout(Duration::from_millis(10), stream.next(false))
                .await
                .is_err()
        );
        publisher.meters(&[reading(
            "rx",
            json!({"peak_dbfs":-21,"monotonic_ms":"3","quality":"valid","signal_state":"audio"}),
        )]);
        let Outgoing::Meters(batch, _) = stream.next(false).await else {
            panic!("missing changed level");
        };
        assert!(stream.admit_meter_chunk(&batch, 1));
        publisher.meters(&[reading(
            "rx",
            json!({"peak_dbfs":-21,"monotonic_ms":"4","quality":"valid","signal_state":"audio"}),
        )]);
        assert!(
            timeout(Duration::from_millis(75), stream.next(false))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn unchanged_meter_renews_fresh_observation_before_expiry() {
        let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(15));
        let silence = |timestamp: &str| {
            reading(
                "rx",
                json!({
                    "peak_dbfs": null, "monotonic_ms": timestamp, "freshness_ms": 500,
                    "quality": "valid", "signal_state": "silence"
                }),
            )
        };
        publisher.seed_meters([silence("100")]);
        publisher.meters(&[silence("349")]);
        assert!(
            timeout(Duration::from_millis(10), stream.next(false))
                .await
                .is_err()
        );

        let current = silence("350");
        publisher.meters(std::slice::from_ref(&current));
        let Outgoing::Meters(batch, _) = timeout(Duration::from_millis(100), stream.next(false))
            .await
            .expect("unchanged meter needs a fresh observation")
        else {
            panic!("expected a meter update");
        };
        assert_eq!(batch.records[0].value, current.value);
        assert!(stream.admit_meter_chunk(&batch, 1));

        publisher.meters(&[current]);
        assert!(
            timeout(Duration::from_millis(75), stream.next(false))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn meter_only_subscription_sends_fresh_silence_after_the_source_returns() {
        use futures_util::FutureExt;

        let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(15));
        let silence = |ms: &str| {
            reading(
                "rx",
                json!({
                    "quality":"valid", "signal_state":"silence", "peak_dbfs":null,
                    "freshness_ms":500, "monotonic_ms":ms
                }),
            )
        };
        publisher.seed_meters([silence("100")]);
        publisher.meters(&[reading(
            "rx",
            json!({
                "quality":"valid", "signal_state":"audio", "peak_dbfs":-12,
                "freshness_ms":500, "monotonic_ms":"120"
            }),
        )]);
        let old = stream.next(false).await;
        let (_, count) = old.encode("boot", 2).expect("audible sample was encodable");
        let Outgoing::Meters(batch, _) = old else {
            panic!("expected the pending audible sample");
        };

        // Product retires the graph while this frame is encoded. A meter-only
        // reader receives no topology event for the removed source.
        publisher.invalidate_meters();
        publisher.meters(&[]);
        assert!(!stream.admit_meter_chunk(&batch, count));
        assert!(stream.next(false).now_or_never().is_none());

        // The source returns before the original silent sample's renewal deadline.
        let returned = silence("140");
        publisher.meters(std::slice::from_ref(&returned));
        let current = timeout(Duration::from_secs(1), stream.next(false))
            .await
            .expect("a returning silent source needs a fresh observation");
        let (frame, count) = current.encode("boot", 2).unwrap();
        let Outgoing::Meters(batch, _) = current else {
            panic!("expected the new silent sample");
        };
        assert!(stream.admit_meter_chunk(&batch, count));
        let frame: Value = serde_json::from_str(&frame.into_text().unwrap()).unwrap();
        assert_eq!(frame["data"], json!([returned.value.as_ref()]));
    }

    #[tokio::test]
    async fn empty_batch_retires_pending_measurements() {
        let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(15));
        publisher.meters(&[reading("old", json!({"signal":"old"}))]);
        let Outgoing::Meters(old, _) = stream.next(false).await else {
            panic!("expected a pending measurement");
        };
        publisher.meters(&[]);
        assert!(!stream.admit_meter_chunk(&old, 1));

        publisher.meters(&[reading("current", json!({"signal":"current"}))]);
        let Outgoing::Meters(current, superseded) = stream.next(false).await else {
            panic!("expected current measurement");
        };
        assert_eq!(current.records[0].value["signal"], "current");
        assert_eq!(superseded, 1);
        assert!(stream.admit_meter_chunk(&current, 1));
    }

    #[tokio::test]
    async fn state_and_invalidation_can_preempt_the_next_meter_chunk() {
        let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(15));
        publisher.meters(&[
            reading("a", json!({"signal":"a"})),
            reading("b", json!({"signal":"b"})),
        ]);
        let Outgoing::Meters(first, 0) = stream.next(false).await else {
            panic!("expected an initial meter chunk");
        };
        assert_eq!(first.offset, 0);
        assert!(stream.admit_meter_chunk(&first, 1));
        let Outgoing::Meters(second, 0) = stream.next(false).await else {
            panic!("remaining chunks share their initial measurement interval");
        };
        assert_eq!(second.offset, 1);
        assert!(publisher.event(Arc::new(json!({"kind":"graph.removed"}))));
        assert!(!stream.admit_meter_chunk(&second, 1));
        assert!(matches!(stream.next(false).await, Outgoing::Event(_)));
        publisher.invalidate_meters();
        assert!(!stream.admit_meter_chunk(&second, 1));
    }

    #[tokio::test]
    async fn newer_capture_supersedes_an_encoded_meter_chunk() {
        let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(15));
        publisher.meters(&[reading("rx", json!({"signal":"rx","peak_dbfs":-18.0}))]);
        let Outgoing::Meters(old, 0) = timeout(Duration::from_secs(1), stream.next(false))
            .await
            .unwrap()
        else {
            panic!("expected the first capture");
        };
        let (_, count) = old.encode("boot", 1, 0).unwrap();

        let latest = json!({"signal":"rx","peak_dbfs":-6.0});
        publisher.meters(&[reading("rx", latest.clone())]);
        assert!(!stream.admit_meter_chunk(&old, count));

        let Outgoing::Meters(current, 1) = timeout(Duration::from_secs(1), stream.next(false))
            .await
            .unwrap()
        else {
            panic!("expected the newer capture and one superseded update");
        };
        let (message, count) = current.encode("boot", 1, 1).unwrap();
        assert_eq!(count, 1);
        assert_eq!(
            serde_json::from_str::<Value>(&message.into_text().unwrap()).unwrap(),
            json!({"type":"meters","boot_id":"boot","seq":"1","superseded_meters":"1","data":[latest]})
        );
        assert!(stream.admit_meter_chunk(&current, count));
    }

    #[tokio::test]
    async fn pending_meter_chunk_stops_after_producer_loss_or_retirement() {
        for loss in [Some(StatusResyncReason::ProducerLoss), None] {
            let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), Some(15));
            publisher.meters(&[reading("rx", json!({"signal":"rx","peak_dbfs":-18.0}))]);
            let Outgoing::Meters(batch, 0) = timeout(Duration::from_secs(1), stream.next(false))
                .await
                .unwrap()
            else {
                panic!("expected a capture before the producer changes");
            };
            let (_, count) = batch.encode("boot", 1, 0).unwrap();
            if let Some(reason) = loss {
                publisher.resync(reason);
            } else {
                drop(publisher);
            }
            assert!(!stream.admit_meter_chunk(&batch, count));
            let next = timeout(Duration::from_secs(1), stream.next(false))
                .await
                .unwrap();
            assert!(matches!(
                (loss, next),
                (Some(_), Outgoing::Resync(StatusResyncReason::ProducerLoss))
                    | (None, Outgoing::Closed)
            ));
        }
    }

    async fn links() -> (Link, Link) {
        let (a, b) = tokio::net::UnixStream::pair().unwrap();
        let uid = rptadv_station_ipc::service_uid();
        let (a, b) = tokio::join!(Link::negotiate(a, uid), Link::connect(b, uid, None));
        (a.unwrap(), b.unwrap())
    }

    #[tokio::test]
    async fn remote_status_retires_on_bad_packet_or_lost_station() {
        for invalid in [
            json!({"unexpected": true}),
            json!({"frame":"x".repeat(DATA_BYTES+1)}),
        ] {
            let (mut station, peer) = links().await;
            let mut feed = Feed::remote(peer);
            station.send(&invalid).await.unwrap();
            assert!(feed.frame(1).await.is_none());
        }
        let (station, peer) = links().await;
        let mut feed = Feed::remote(peer);
        drop(station);
        assert!(feed.frame(1).await.is_none());
    }

    #[tokio::test]
    async fn remote_status_delivers_one_last_resync_or_closes_on_publisher_loss() {
        for resync in [true, false] {
            let (station, peer) = links().await;
            let (publisher, stream) =
                StatusStream::new("boot".into(), vec![json!({"cut":1})], None);
            let mut feed = Feed::remote(peer);
            let server = tokio::spawn(publish(stream, station));
            assert!(
                feed.frame(1)
                    .await
                    .unwrap()
                    .message
                    .to_text()
                    .unwrap()
                    .contains("snapshot")
            );
            if resync {
                publisher.resync(StatusResyncReason::StateOverflow);
                assert!(matches!(
                    feed.frame(2).await.unwrap().reason,
                    Some(StatusResyncReason::StateOverflow)
                ));
            }
            drop(publisher);
            server.await.unwrap().unwrap();
            assert!(feed.frame(3).await.is_none());
        }
    }

    #[tokio::test]
    async fn only_the_latest_encoded_measurement_crosses_the_station_socket() {
        let (mut station, mut peer) = links().await;
        let (publisher, stream) = StatusStream::new("boot".into(), vec![], Some(15));
        let mut feed = Feed::Local(stream);
        let mut seq = 2;
        publisher.meters(&[reading("rx", json!({"level":-40}))]);
        let stale = feed.frame(seq).await.unwrap();
        publisher.meters(&[reading("rx", json!({"level":-20}))]);
        assert!(
            feed.send_frame(stale, &mut station, &mut seq)
                .await
                .unwrap()
        );
        assert_eq!(seq, 2);
        let newest = feed.frame(seq).await.unwrap();
        assert!(
            feed.send_frame(newest, &mut station, &mut seq)
                .await
                .unwrap()
        );
        let packet: Packet = serde_json::from_slice(&peer.receive_bytes().await.unwrap()).unwrap();
        let data: Value = serde_json::from_str(&packet.frame).unwrap();
        assert_eq!(data["seq"], "2");
        assert_eq!(data["data"], json!([{"level":-20}]));
    }

    #[tokio::test]
    async fn subscriber_loss_releases_a_reader_waiting_for_output_capacity() {
        let (mut station, peer) = links().await;
        let feed = Feed::remote(peer);
        for _ in 0..2 {
            station
                .send(&Packet {
                    frame: "{}".into(),
                    reason: None,
                })
                .await
                .unwrap();
        }
        // On this single-threaded runtime the reader runs until its second
        // send has to wait for the first buffered frame to be consumed.
        tokio::task::yield_now().await;
        drop(feed);
        timeout(Duration::from_secs(1), station.interrupted())
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod ordered_batch_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn an_open_update_batch_preserves_each_ordered_event() {
        let (publisher, mut stream) = StatusStream::new("boot".into(), Vec::new(), None);
        for sequence in 1..=3 {
            assert!(publisher.event(Arc::new(json!({"sequence":sequence}))));
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            for sequence in 1..=3 {
                let Outgoing::Event(event) = stream.next(false).await else {
                    panic!("expected queued state event");
                };
                assert_eq!(event["sequence"], sequence);
            }
        })
        .await
        .unwrap();
        assert_eq!(stream.events_in_update, 0);
    }
}
