//! Last-unkey courtesy selection with source-specific rekey cancellation.
use super::{
    PreparedMedia, TelemetryPhase,
    observation::{PlaybackTicket, Trace},
};

/// Control-prepared local, generic-link, and exact-peer courtesy media.
#[derive(Default)]
pub struct CourtesySettings {
    /// Local-receiver courtesy.
    pub receiver: Option<PreparedMedia>,
    /// Generic linked-source courtesy.
    pub link: Option<PreparedMedia>,
    /// Advisory identity wins, then direct identity, then the generic link media.
    pub peers: Vec<(String, PreparedMedia)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    RadioOrLink([u8; 64]),
    Phone(u64),
    WebRtc(uuid::Uuid),
}

#[derive(Clone, Copy)]
struct Pending {
    source: Source,
    media: usize,
    due: u64,
    ticket: PlaybackTicket,
}

pub(super) struct CourtesyPlanner {
    pub media: Vec<PreparedMedia>,
    peers: Vec<(String, Option<usize>)>,
    receiver: Option<usize>,
    link: Option<usize>,
    phone: Option<usize>,
    webrtc: Option<usize>,
    pending: Option<Pending>,
}

impl CourtesyPlanner {
    pub fn new(settings: CourtesySettings) -> Self {
        let mut media = Vec::new();
        let receiver = settings.receiver.filter(|m| m.1).map(|m| {
            media.push(m);
            media.len() - 1
        });
        let link = settings.link.filter(|m| m.1).map(|m| {
            media.push(m);
            media.len() - 1
        });
        let peers = settings
            .peers
            .into_iter()
            .filter(|(_, m)| m.1)
            .map(|(name, m)| {
                media.push(m);
                (name, Some(media.len() - 1))
            })
            .collect();
        Self {
            media,
            peers,
            receiver,
            link,
            phone: None,
            webrtc: None,
            pending: None,
        }
    }
    fn identity(source: &str) -> Option<Source> {
        if source.len() >= 64 {
            return None;
        }
        let mut key = [0; 64];
        key.get_mut(..source.len())?
            .copy_from_slice(source.as_bytes());
        Some(Source::RadioOrLink(key))
    }
    pub fn cancel(&mut self, source: &str, now: u64, trace: &mut Trace) {
        let Some(key) = Self::identity(source) else {
            return;
        };
        if self.pending.is_some_and(|item| item.source == key) {
            self.cancel_waiting(now, trace, "source_rekeyed");
        }
    }
    /// Replace any waiting courtesy with the latest unkey, including an unconfigured tone.
    pub fn schedule(
        &mut self,
        source: &str,
        selected: &str,
        now: u64,
        due: u64,
        trace: &mut Trace,
    ) {
        let Some(key) = Self::identity(source) else {
            return;
        };
        let chosen = if source.is_empty() {
            self.receiver
        } else {
            [selected, source]
                .iter()
                .find_map(|name| {
                    self.peers
                        .iter()
                        .find(|(peer, _)| peer == name)
                        .map(|(_, index)| *index)
                })
                .unwrap_or(self.link)
        };
        self.cancel_waiting(now, trace, "superseded");
        self.pending = chosen.map(|media| Pending {
            source: key,
            media,
            due,
            ticket: trace.queue(now, "courtesy", "local", Some(due)),
        });
    }
    pub fn set_silent_peer(&mut self, peer: String) {
        self.peers.push((peer, None));
    }

    pub fn set_default(&mut self, media: PreparedMedia, receiver: bool, link: bool, phone: bool) {
        let index = Some(self.media.len());
        self.media.push(media);
        if receiver {
            self.receiver = index;
        }
        if link {
            self.link = index;
        }
        if phone {
            self.phone = index;
        }
    }

    pub fn set_phone(&mut self, media: PreparedMedia) {
        self.phone = Some(self.media.len());
        self.media.push(media);
    }
    pub fn set_webrtc(&mut self, media: PreparedMedia) {
        self.webrtc = Some(self.media.len());
        self.media.push(media);
    }
    pub fn phone_edge(&mut self, ingress: u64, keyed: bool, now: u64, due: u64, trace: &mut Trace) {
        if let Some(media) = self.phone {
            self.peer_edge(Source::Phone(ingress), media, !keyed, now, due, trace);
        }
    }
    pub fn webrtc_edge(
        &mut self,
        session: uuid::Uuid,
        released: bool,
        now: u64,
        due: u64,
        trace: &mut Trace,
    ) {
        if let Some(media) = self.webrtc {
            self.peer_edge(Source::WebRtc(session), media, released, now, due, trace);
        }
    }
    fn peer_edge(
        &mut self,
        source: Source,
        media: usize,
        released: bool,
        now: u64,
        due: u64,
        trace: &mut Trace,
    ) {
        if released {
            self.cancel_waiting(now, trace, "superseded");
            let ticket = trace.queue(now, "courtesy", "local", Some(due));
            self.pending = Some(Pending {
                source,
                media,
                due,
                ticket,
            });
        } else if self.pending.is_some_and(|item| item.source == source) {
            self.cancel_waiting(now, trace, "source_rekeyed");
        }
    }
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn ready(&self, now: u64) -> bool {
        self.pending.is_some_and(|p| now >= p.due)
    }
    pub fn pop(&mut self) -> Option<usize> {
        let pending = self.pending.take()?;
        self.media[pending.media].9 = Some(pending.ticket);
        Some(pending.media)
    }
    pub fn cancel_waiting(&mut self, now: u64, trace: &mut Trace, cause: &'static str) {
        if let Some(pending) = self.pending.take() {
            trace.record(pending.ticket, now, TelemetryPhase::Cancelled, Some(cause));
        }
    }
}
