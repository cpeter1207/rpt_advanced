//! A WebRTC connection uses the existing generation-owned station ingress and egress.
use super::*;
use crate::link::{
    ring::InboundObserver,
    session::status::ReceiveStatus,
    source_clock::SourceClock,
    status_audio::{PeerMeasurements, StageReading},
};
use crate::management::live::WebRtcObservation;
use rpt_advanced_core::{
    config::resources::candidate::ResourceId, link::PeerSignals, runtime::links::NodeLinkControl,
};
use std::sync::{
    atomic::AtomicBool,
    mpsc::{self, Receiver, SyncSender, TrySendError},
};

/// Exact station endpoint. Drops revoke queued input and output for its old graph.
pub(crate) struct Endpoint {
    pub(crate) ingress: InboundProducer,
    pub(crate) egress: LinkAudioConsumer,
    pub(crate) clock: Arc<SourceClock>,
    pub(crate) isolation: Arc<rpt_advanced_core::link::MediaIsolation>,
    installed: Arc<AtomicBool>,
    admitted: Arc<AtomicBool>,
}
impl Endpoint {
    #[cfg(test)]
    pub(crate) fn for_playout_test(clock: Arc<SourceClock>, egress: LinkAudioConsumer) -> Self {
        let (ingress, _) = InboundRing::open(48_000, InboundPolicy::Peer).unwrap();
        Self {
            ingress,
            egress,
            clock,
            isolation: Arc::default(),
            installed: Arc::new(AtomicBool::new(true)),
            admitted: Arc::new(AtomicBool::new(true)),
        }
    }

    pub(crate) fn admitted(&self) -> bool {
        !self.ingress.signals().ended() && self.admitted.load(Ordering::Acquire)
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        self.ingress.signals().end();
    }
}

/// The exclusive media owner receives graph changes without blocking station control.
pub(crate) struct MediaRoutes {
    grant: PeerReply,
    next: Receiver<Endpoint>,
    current: Option<PeerReply>,
}
impl MediaRoutes {
    pub(crate) fn live(&self) -> bool {
        !self.grant.ended()
    }
    pub(crate) fn take(&mut self) -> Option<Endpoint> {
        let endpoint = self.next.try_recv().ok()?;
        if !self.live() {
            return None;
        }
        if let Some(old) = self
            .current
            .replace(endpoint.ingress.signals().reply_target())
        {
            old.retire();
        }
        endpoint.installed.store(true, Ordering::Release);
        Some(endpoint)
    }
}
impl Drop for MediaRoutes {
    fn drop(&mut self) {
        self.grant.close_webrtc_session();
    }
}

pub(super) struct Application {
    pub(super) port: ResourceId,
    session: ResourceId,
    pub(super) binding: ResourceId,
    keys: Option<Arc<ReceiveStatus>>,
    transceive: bool,
    owner: Arc<GenerationWork>,
    observation: Arc<Mutex<WebRtcObservation>>,
    observer: Option<InboundObserver>,
    clock: Arc<SourceClock>,
    reply: PeerReply,
    next: SyncSender<Endpoint>,
}
impl Application {
    pub(super) fn live(&self) -> bool {
        self.owner.is_current() && !self.reply.ended()
    }
    /// Return receive observations with the command generation retained at admission.
    pub(super) fn receive_status(&self) -> Option<(&ReceiveStatus, u64)> {
        self.keys.as_deref().map(|keys| (keys, self.owner.id()))
    }
    pub(super) fn status_observation(&self) -> Option<WebRtcObservation> {
        if !self.live() {
            return None;
        }
        let mut observed = self.observation.try_lock().ok()?.clone();
        if observed.graph_generation == 0 {
            return None;
        }
        if self.transceive
            && let Some(observer) = &self.observer
            && !observer.signals().ended()
        {
            let graph = observed.graph_generation;
            let absent = || StageReading {
                rate: 48_000,
                available: false,
                measurement: None,
            };
            observed.ingress = Some(Arc::new(PeerMeasurements {
                ingress_graph_generation: Some(graph),
                decoded: StageReading {
                    rate: 48_000,
                    available: true,
                    measurement: observed.decoded.filter(|m| m.graph_generation == graph),
                },
                mix_minus: absent(),
                codec_input: absent(),
                native_ingress: observer.native_ingress(),
                provider_output: observer.provider_output(),
            }));
        }
        Some(observed)
    }

    pub(super) fn observe_ingress(&mut self, observer: InboundObserver) {
        self.observer = Some(observer);
    }
    pub(super) fn prepare(
        &self,
        plan: &native::RadioPlan,
    ) -> Result<(AudioPeer<ProcessedPeer<InboundConsumer>>, Redirect), RuntimeError> {
        let PeerAudio {
            inbound: ingress,
            input,
            output,
            outbound: egress,
        } = PeerAudio::prepare(
            48_000,
            InboundPolicy::Peer,
            &self.reply,
            self.transceive.then_some(plan),
            self.transceive,
            48_000 / 5,
        )?;
        let signal = ingress.signals().reply_target();
        signal.bind_media_isolation(Arc::clone(&plan.media_isolation));
        let admitted = Arc::new(AtomicBool::new(false));
        let peer = AudioPeer::for_application(
            &signal,
            self.transceive,
            Arc::clone(&admitted),
            input,
            output,
            MAXIMUM_FRAMES,
        )
        .map_err(RuntimeError::Link)?;
        let installed = Arc::new(AtomicBool::new(false));
        let redirect = Redirect {
            binding: self.binding,
            observer: ingress.observer(),
            observation: Arc::clone(&self.observation),
            installed: Arc::clone(&installed),
            admitted: Arc::clone(&admitted),
            endpoint: Some(Endpoint {
                ingress,
                egress,
                clock: Arc::clone(&self.clock),
                isolation: Arc::clone(&plan.media_isolation),
                installed,
                admitted,
            }),
            next: self.next.clone(),
        };
        Ok((peer, redirect))
    }
}
impl Drop for Application {
    fn drop(&mut self) {
        self.reply.close_webrtc_session();
    }
}

/// A graph exchange becomes registered only when the receiving owner has it.
pub(super) struct Redirect {
    binding: ResourceId,
    observer: InboundObserver,
    observation: Arc<Mutex<WebRtcObservation>>,
    installed: Arc<AtomicBool>,
    admitted: Arc<AtomicBool>,
    endpoint: Option<Endpoint>,
    next: SyncSender<Endpoint>,
}
impl Redirect {
    pub(super) fn submit(&mut self) -> RedirectState {
        if self.observer.signals().ended() {
            return RedirectState::Closed;
        }
        if let Some(endpoint) = self.endpoint.take() {
            #[cfg(test)]
            tests::before_redirect_send();
            match self.next.try_send(endpoint) {
                Ok(()) => {}
                Err(TrySendError::Full(endpoint)) => {
                    self.endpoint = Some(endpoint);
                    return RedirectState::Waiting;
                }
                Err(TrySendError::Disconnected(_)) => return RedirectState::Closed,
            }
        }
        if self.installed.load(Ordering::Acquire) {
            RedirectState::Installed(Receipt {
                binding: self.binding,
                observer: self.observer.clone(),
                observation: Arc::clone(&self.observation),
                admitted: Arc::clone(&self.admitted),
            })
        } else {
            RedirectState::Waiting
        }
    }
}

pub(super) enum RedirectState {
    Waiting,
    Closed,
    Installed(Receipt),
}

pub(super) struct Receipt {
    binding: ResourceId,
    observer: InboundObserver,
    observation: Arc<Mutex<WebRtcObservation>>,
    admitted: Arc<AtomicBool>,
}
impl Receipt {
    pub(super) fn admit(
        self,
        links: &mut NodeLinkControl,
        generation: u64,
    ) -> Result<Option<(ResourceId, InboundObserver)>, RuntimeError> {
        #[cfg(test)]
        tests::before_receipt_admit();
        let route = self.observer.signals().reply_target();
        if !route.ended() {
            links
                .attach_ingress(PeerIdentity::webrtc(self.binding.uuid()), route.clone())
                .inspect_err(|_| route.close_webrtc_session())
                .map_err(RuntimeError::Link)?;
            {
                let mut view = self
                    .observation
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                view.graph_generation = generation;
                view.anchor = None;
                view.codec_input = None;
                view.decoded = None;
            }
            self.admitted.store(true, Ordering::Release);
            #[cfg(test)]
            tests::after_receipt_admit();
            return Ok(Some((self.binding, self.observer)));
        }
        Ok(None)
    }
}

pub(crate) struct PortAdmission {
    pub(crate) port: ResourceId,
    pub(crate) session: ResourceId,
    pub(crate) transceive: bool,
    pub(crate) keys: Option<Arc<ReceiveStatus>>,
    pub(crate) closed: Arc<AtomicBool>,
    pub(crate) observation: Arc<Mutex<WebRtcObservation>>,
}

impl Host {
    pub(super) fn retire_applications(&mut self, clock: RuntimeClock) -> Result<(), RuntimeError> {
        let ports: std::collections::BTreeSet<_> = self
            .applications
            .iter()
            .filter(|app| !app.live())
            .map(|app| app.port)
            .collect();
        for id in ports {
            let local = id.to_string();
            if self.runtime.node(&local).is_none() || self.try_refresh(&local, clock)? {
                self.applications.retain(|app| app.port != id || app.live());
            }
        }
        Ok(())
    }

    /// Called by serialized control after the approved connection is transport-ready.
    pub(crate) fn attach_webrtc(
        &mut self,
        request: PortAdmission,
        owner: Arc<GenerationWork>,
        clock: RuntimeClock,
    ) -> Result<MediaRoutes, RuntimeError> {
        let PortAdmission {
            port,
            session,
            transceive,
            keys,
            closed,
            observation,
        } = request;
        let local = port.to_string();
        let current = self
            .runtime
            .node(&local)
            .and_then(|node| node.command_work())
            .ok_or(RuntimeError::MissingNode)?;
        if closed.load(Ordering::Acquire)
            || !owner.is_current()
            || !Arc::ptr_eq(&owner, &current)
            || self
                .applications
                .iter()
                .any(|app| app.session == session && app.live())
        {
            return Err(RuntimeError::Rejected);
        }
        let source_clock = site::with_live_station(&self.leases, &local, |_, status| {
            Arc::clone(&status.source_clock)
        })
        .ok_or(RuntimeError::Unavailable)?;
        self.applications
            .try_reserve(1)
            .map_err(|_| RuntimeError::Preparation)?;
        let binding = observation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .binding;
        let grant = PeerSignals::for_revocable_webrtc(binding.uuid(), closed).reply_target();
        let (next, receive) = mpsc::sync_channel(1);
        self.applications.push(Application {
            port,
            session,
            binding,
            transceive,
            keys,
            owner,
            observation,
            observer: None,
            clock: source_clock,
            reply: grant.clone(),
            next,
        });
        let routes = MediaRoutes {
            grant,
            next: receive,
            current: None,
        };
        self.refresh(&local, clock)?;
        self.applications
            .retain(|app| app.session != session || app.reply == routes.grant);
        Ok(routes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpt_advanced_core::{access::AccessPolicy, command::DtmfCommandMap};

    fn routes(binding: ResourceId) -> (MediaRoutes, SyncSender<Endpoint>) {
        let grant =
            PeerSignals::for_revocable_webrtc(binding.uuid(), Arc::default()).reply_target();
        let (next, receive) = mpsc::sync_channel(1);
        (
            MediaRoutes {
                grant,
                next: receive,
                current: None,
            },
            next,
        )
    }

    fn redirect(binding: ResourceId, grant: &PeerReply, next: &SyncSender<Endpoint>) -> Redirect {
        let PeerAudio {
            inbound: ingress,
            outbound: egress,
            ..
        } = PeerAudio::prepare(48_000, InboundPolicy::Peer, grant, None, false, 9_600).unwrap();
        let installed = Arc::new(AtomicBool::new(false));
        let admitted = Arc::new(AtomicBool::new(false));
        Redirect {
            binding,
            observer: ingress.observer(),
            observation: Arc::new(Mutex::new(WebRtcObservation {
                binding,
                connection_generation: 1,
                transceive: false,
                graph_generation: 0,
                anchor: None,
                codec_input: None,
                decoded: None,
                ingress: None,
                sender_rate: None,
                receiver_quality: Vec::new(),
            })),
            installed: Arc::clone(&installed),
            admitted: Arc::clone(&admitted),
            endpoint: Some(Endpoint {
                ingress,
                egress,
                clock: Arc::new(SourceClock::new(Instant::now())),
                isolation: Arc::default(),
                installed,
                admitted,
            }),
            next: next.clone(),
        }
    }

    #[test]
    fn full_webrtc_handoff_retries_and_retires_only_the_replaced_graph() {
        let binding = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".parse().unwrap();
        let (mut routes, next) = routes(binding);
        let mut first = redirect(binding, &routes.grant, &next);
        let mut replacement = redirect(binding, &routes.grant, &next);

        assert!(matches!(first.submit(), RedirectState::Waiting));
        assert!(matches!(replacement.submit(), RedirectState::Waiting));
        let previous = routes.take().expect("queued graph reaches its media owner");
        assert!(matches!(first.submit(), RedirectState::Installed(_)));
        assert!(!previous.ingress.signals().ended());

        assert!(matches!(replacement.submit(), RedirectState::Waiting));
        let current = routes
            .take()
            .expect("replacement retries after the slot opens");
        assert!(matches!(replacement.submit(), RedirectState::Installed(_)));
        assert!(previous.ingress.signals().ended());
        assert!(!current.ingress.signals().ended());
        assert!(routes.live());
        assert!(routes.take().is_none());
    }

    std::thread_local! {
        static BEFORE_REDIRECT_SEND: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::Cell::new(None) };
        static BEFORE_RECEIPT_ADMIT: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::Cell::new(None) };
        static AFTER_RECEIPT_ADMIT: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::Cell::new(None) };
    }

    pub(super) fn before_redirect_send() {
        if let Some(close) = BEFORE_REDIRECT_SEND.take() {
            close();
        }
    }

    pub(super) fn before_receipt_admit() {
        if let Some(close) = BEFORE_RECEIPT_ADMIT.take() {
            close();
        }
    }

    pub(super) fn after_receipt_admit() {
        if let Some(close) = AFTER_RECEIPT_ADMIT.take() {
            close();
        }
    }

    #[test]
    fn closing_during_webrtc_receipt_admission_does_not_publish_live_ingress() {
        use crate::{
            fixture::station::LOCAL,
            host::tests::{clock, host},
        };
        use std::collections::BTreeMap;

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let port = LOCAL.parse().unwrap();
        let session = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let binding = "00000000-0000-4000-8000-000000000002".parse().unwrap();

        for published in [false, true] {
            let mut host = host();
            let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
            let owners = BTreeMap::from([(port, owner.id())]);
            let observation = Arc::new(Mutex::new(WebRtcObservation {
                binding,
                connection_generation: 1,
                transceive: false,
                graph_generation: 0,
                anchor: None,
                codec_input: None,
                decoded: None,
                ingress: None,
                sender_rate: None,
                receiver_quality: Vec::new(),
            }));
            let mut routes = host
                .attach_webrtc(
                    PortAdmission {
                        port,
                        session,
                        transceive: false,
                        keys: None,
                        closed: Arc::default(),
                        observation: Arc::clone(&observation),
                    },
                    owner,
                    clock(),
                )
                .unwrap();
            let endpoint = routes.take().expect("transport received the pending graph");
            assert!(!endpoint.admitted());

            // The real transport closes around the control receipt. Both cases must
            // keep the ended ingress out of live station status.
            let close = Box::new(move || drop(routes));
            if published {
                AFTER_RECEIPT_ADMIT.set(Some(close));
            } else {
                BEFORE_RECEIPT_ADMIT.set(Some(close));
            }
            host.pump(clock()).unwrap();

            assert_eq!(observation.lock().unwrap().graph_generation != 0, published);
            assert!(endpoint.ingress.signals().ended());
            assert!(!endpoint.admitted());
            let status = host.live_domain(&owners, clock()).unwrap();
            assert!(status.ports[&port].peers.is_empty());

            drop(endpoint);
            assert!(host.fixture_stop(clock().now_ms + 1));
        }
    }

    #[test]
    fn disconnect_during_webrtc_redirect_send_retires_the_pending_endpoint() {
        let binding = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".parse().unwrap();
        let (routes, next) = routes(binding);
        let mut pending = redirect(binding, &routes.grant, &next);
        let reply = pending.observer.signals().reply_target();
        assert!(!reply.ended());

        // Close and release the real media receiver after the sender checked the
        // shared grant but before it tried to hand off this endpoint.
        BEFORE_REDIRECT_SEND.set(Some(Box::new(move || drop(routes))));
        assert!(matches!(pending.submit(), RedirectState::Closed));
        assert!(reply.ended());
        assert!(pending.endpoint.is_none());
    }

    #[test]
    fn closed_webrtc_session_discards_queued_graph_and_pending_admission() {
        let binding = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".parse().unwrap();
        let (mut routes, next) = routes(binding);
        let mut first = redirect(binding, &routes.grant, &next);
        assert!(matches!(first.submit(), RedirectState::Waiting));
        let endpoint = routes
            .take()
            .expect("media owner acknowledged the first graph");
        let RedirectState::Installed(receipt) = first.submit() else {
            panic!("first graph awaits admission after installation");
        };
        let mut replacement = redirect(binding, &routes.grant, &next);
        assert!(matches!(replacement.submit(), RedirectState::Waiting));

        routes.grant.close_webrtc_session();
        assert!(!routes.live());
        assert!(routes.take().is_none());
        assert!(matches!(replacement.submit(), RedirectState::Closed));
        assert!(!replacement.installed.load(Ordering::Acquire));
        let mut links = NodeLinkControl::new(
            crate::fixture::station::LOCAL,
            AccessPolicy::new("", "").unwrap(),
            DtmfCommandMap::standard(),
            None,
        )
        .unwrap();
        assert!(receipt.admit(&mut links, 1).unwrap().is_none());
        assert!(!endpoint.admitted());
    }

    #[test]
    fn replacing_a_closed_webrtc_application_returns_the_unacknowledged_route() {
        use crate::{
            fixture::station::LOCAL,
            host::tests::{clock, host},
        };
        use std::time::Duration;

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut host = host();
        let clock = clock();
        let port = LOCAL.parse().unwrap();
        let session = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let binding = "00000000-0000-4000-8000-000000000002".parse().unwrap();
        let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
        let request = |connection_generation| PortAdmission {
            port,
            session,
            transceive: false,
            keys: None,
            closed: Arc::default(),
            observation: Arc::new(Mutex::new(WebRtcObservation {
                binding,
                connection_generation,
                transceive: false,
                graph_generation: 0,
                anchor: None,
                codec_input: None,
                decoded: None,
                ingress: None,
                sender_rate: None,
                receiver_quality: Vec::new(),
            })),
        };
        let mut first = host
            .attach_webrtc(request(1), Arc::clone(&owner), clock)
            .unwrap();
        let first_endpoint = first.take().expect("first graph offered to its transport");
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            host.pump(clock).unwrap();
            if host.runtime.status(clock.now_ms)[0].1.retiring.is_none() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "first graph still owns a predecessor"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(first_endpoint.admitted());
        drop(first);
        assert!(!first_endpoint.admitted());

        // Do not pump the closed predecessor separately. The restart replaces it
        // while the new actor is still waiting for Host to return its endpoint.
        let mut second = host.attach_webrtc(request(2), owner, clock).unwrap();
        assert_eq!(host.applications.len(), 1);
        let second_endpoint = second
            .take()
            .expect("replacement graph offered to its transport");
        assert!(!second_endpoint.admitted());
        host.pump(clock).unwrap();
        assert!(second_endpoint.admitted());
        assert!(host.fixture_stop(clock.now_ms + 1));
    }
}
