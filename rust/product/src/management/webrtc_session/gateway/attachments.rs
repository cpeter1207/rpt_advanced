//! Station graph ownership for remote browser sessions.
use super::{
    Command, Decision, Direction, Fault, Grants, Link, Observed, Reply, Route, WireKey, media::Pump,
};
use super::{Grant, now_ns};
use crate::{
    host::webrtc::{Endpoint, MediaRoutes, PortAdmission},
    lifecycle::Engine,
    link::session::status::ReceiveStatus,
    management::{fresh, live::WebRtcObservation},
};
use rpt_advanced_core::{link::RegenerationOrigin, runtime::RuntimeError};
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

mod observation;
pub(super) use observation::Report;

// Even a stalled control lane cannot extend browser permissions. Each
// descriptor gets a short rolling window capped by the station decision.
const WINDOW: Duration = Duration::from_secs(10);
fn expiry(until: Instant) -> u64 {
    let now = now_ns();
    let left = until.saturating_duration_since(Instant::now()).min(WINDOW);
    now.saturating_add(left.as_nanos() as u64)
}

#[derive(Default)]
pub(super) struct Attachments(HashMap<Uuid, Attachment>);

/// Local-only owners of already accepted finite tails. No link or grant table.
pub(super) struct ParentTails(Vec<(Attachment, String, Instant)>);

impl ParentTails {
    pub(super) fn retain_current(&mut self, live: &Observed) -> bool {
        let now = Instant::now();
        self.0.retain(|(owner, revision, until)| {
            owner.transport_draining()
                && now < *until
                && live.status_ready
                && live.active_revision.as_ref() == Some(revision)
                && live.owners.get(&owner.route.key.port.into())
                    == Some(&owner.route.station_generation)
        });
        !self.0.is_empty()
    }
}

impl Attachments {
    pub(super) fn detach_parent_tails(&mut self, grants: &Grants, live: &Observed) -> ParentTails {
        let mut tails = Vec::new();
        for (id, owner) in self.0.drain() {
            if !grants.permits(&owner.route, live, Instant::now()) {
                continue;
            }
            let decision = &grants.0[&id];
            let Some(installed) = &owner.installed else {
                continue;
            };
            let until = installed.grant.expires.min(expiry(decision.until));
            if installed.pump.seal_parent_eof(until) {
                tails.push((owner, decision.revision.clone(), decision.until));
            }
        }
        ParentTails(tails)
    }

    pub(super) fn retire(&mut self, session: Uuid) {
        self.0.remove(&session);
    }

    pub(super) async fn sync<'a>(
        &mut self,
        link: &mut Link,
        station: &Weak<Engine>,
        routes: impl IntoIterator<Item = &'a Route> + Clone,
        grants: &Grants,
        live: &Observed,
    ) -> Result<(), Fault> {
        let mut seen = HashMap::new();
        for route in routes.clone() {
            let id = route.key.session;
            let expected = self
                .0
                .get(&id)
                .filter(|owner| owner.route.key == route.key)
                .and_then(|owner| owner.installed.as_ref())
                .map(|i| i.grant.endpoint);
            let decision = (expected == route.endpoint
                && grants.permits(route, live, Instant::now()))
            .then(|| &grants.0[&id]);
            if seen.insert(id, decision).is_some() {
                self.0.clear();
                return Err(Fault::Unavailable);
            }
        }
        // First revoke every stale local graph, even if the next IPC call stalls.
        self.0.retain(|id, owner| match seen.get(id) {
            Some(decision) => decision.is_some_and(|d| d.route.key == owner.route.key),
            None => {
                owner.transport_draining() && grants.permits(&owner.route, live, Instant::now())
            }
        });
        for route in routes {
            if self
                .0
                .get(&route.key.session)
                .is_some_and(Attachment::transport_draining)
            {
                // A verified close seals this endpoint; inventory cannot renew or reinstall it.
                continue;
            }
            if self
                .update(link, station, seen[&route.key.session])
                .await
                .is_err()
            {
                self.retire(route.key.session);
                match link.exchange(&Command::Reject { key: route.key }).await? {
                    Reply::Ok | Reply::Fault(Fault::Gone) => {}
                    _ => return Err(Fault::Unavailable),
                }
            }
        }
        Ok(())
    }

    async fn update(
        &mut self,
        link: &mut Link,
        station: &Weak<Engine>,
        decision: Option<&Decision>,
    ) -> Result<(), Fault> {
        let decision = decision
            .filter(|d| Instant::now() < d.until)
            .ok_or(Fault::Forbidden)?;
        match self.0.entry(decision.route.key.session) {
            Entry::Vacant(slot) => {
                slot.insert(Attachment::begin(station, decision)?);
                Ok(())
            }
            Entry::Occupied(slot) => slot.into_mut().advance(link, decision.until).await,
        }
    }
}

enum Admission {
    Joining(tokio::task::JoinHandle<Result<MediaRoutes, RuntimeError>>),
    Ready(MediaRoutes),
}

struct Attachment {
    route: Route,
    closed: Arc<AtomicBool>,
    keys: Option<Arc<ReceiveStatus>>,
    observation: Arc<Mutex<WebRtcObservation>>,
    admission: Admission,
    pending: Option<Endpoint>,
    installed: Option<Installed>,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        // A host operation that already started may complete after a close.
        // This is the same revocation cell used by the station graph itself.
        self.closed.store(true, Ordering::Release);
        if let Admission::Joining(task) = &self.admission {
            task.abort();
        }
    }
}

impl Attachment {
    fn transport_draining(&self) -> bool {
        self.installed
            .as_ref()
            .is_some_and(|installed| installed.pump.transport_draining())
    }

    fn begin(station: &Weak<Engine>, decision: &Decision) -> Result<Self, Fault> {
        let engine = station.upgrade().ok_or(Fault::Unavailable)?;
        let clock = engine.clock();
        let Route {
            key,
            binding,
            direction,
            station_generation,
            ..
        } = decision.route;
        let transceive = direction == Direction::Transceive;
        let closed = Arc::new(AtomicBool::new(false));
        let keys = transceive.then(|| Arc::new(ReceiveStatus::unkeyed()));
        let observation = Arc::new(Mutex::new(WebRtcObservation {
            binding: binding.into(),
            connection_generation: key.ice_generation,
            transceive,
            graph_generation: 0,
            anchor: None,
            codec_input: None,
            decoded: None,
            ingress: None,
            sender_rate: None,
            receiver_quality: Vec::new(),
        }));
        let request = PortAdmission {
            port: key.port.into(),
            session: key.session.into(),
            transceive,
            keys: keys.clone(),
            closed: closed.clone(),
            observation: observation.clone(),
        };
        let revision = decision.revision.clone();
        let until = decision.until;
        let task = tokio::task::spawn_blocking(move || {
            engine.run(move |host| {
                if request.closed.load(Ordering::Acquire)
                    || Instant::now() >= until
                    || !host.modular_revision_matches(&revision)
                {
                    return Err(RuntimeError::Rejected);
                }
                let owner = host
                    .runtime
                    .node(&key.port.to_string())
                    .and_then(|node| node.command_work())
                    .filter(|owner| owner.id() == station_generation)
                    .ok_or(RuntimeError::Rejected)?;
                host.attach_webrtc(request, owner, clock)
            })
        });
        Ok(Self {
            route: decision.route,
            closed,
            keys,
            observation,
            admission: Admission::Joining(task),
            pending: None,
            installed: None,
        })
    }

    // The station publishes the graph generation before admitting its
    // endpoint. A concurrent observation must never stall the control lane.
    fn generation(&self, endpoint: &Endpoint) -> Result<Option<u64>, Fault> {
        if endpoint.ingress.signals().ended() {
            return Err(Fault::Gone);
        }
        if !endpoint.admitted() {
            return Ok(None);
        }
        Ok(self.observation.try_lock().ok().map(|v| v.graph_generation))
    }

    async fn advance(&mut self, link: &mut Link, until: Instant) -> Result<(), Fault> {
        if let Admission::Joining(task) = &mut self.admission
            && task.is_finished()
        {
            let routes = task
                .await
                .map_err(|_| Fault::Unavailable)?
                .map_err(|_| Fault::Gone)?;
            self.admission = Admission::Ready(routes);
        }
        let Admission::Ready(routes) = &mut self.admission else {
            return Ok(());
        };
        if !routes.live() {
            return Err(Fault::Gone);
        }
        if let Some(next) = routes.take() {
            if let Some(old) = &self.installed {
                old.pump.park();
            }
            self.pending = Some(next);
        }
        if let Some(endpoint) = &self.pending {
            let Some(generation) = self.generation(endpoint)? else {
                return Ok(());
            };
            let endpoint = self.pending.take().expect("pending endpoint");
            let epoch = endpoint
                .ingress
                .signals()
                .reply_target()
                .regeneration_origin();
            let muted = self.keys.is_none() || endpoint.ingress.signals().receive_epoch() & 1 != 0;
            let grant = Grant {
                station: link.station,
                worker: link.worker,
                endpoint: fresh()?.uuid(),
                generation,
                downlink: 0,
                uplink: 0,
                rate: 48_000,
                expires: expiry(until),
            };
            let origin_ms = now_ns().saturating_sub(endpoint.clock.now_ns()) / 1_000_000;
            let (pair, release) = link
                .install(self.route.key, &grant, muted, self.keys.is_some())
                .await?;
            // The worker has now retired the old descriptor. Earlier EOF
            // would incorrectly report a transport failure on graph change.
            self.installed.take();
            let pump = Pump::start_ordered(endpoint, pair, &grant, self.keys.clone(), release)?;
            self.installed = Some(Installed {
                origin_ms,
                pump,
                grant,
                muted,
                epoch,
            });
        }
        if let Some(installed) = &mut self.installed {
            installed.refresh(link, self.route.key, until).await?;
        }
        Ok(())
    }
}

struct Installed {
    origin_ms: u64,
    pump: Pump,
    grant: Grant,
    muted: bool,
    epoch: Option<RegenerationOrigin>,
}

impl Installed {
    async fn refresh(
        &mut self,
        link: &mut Link,
        key: WireKey,
        until: Instant,
    ) -> Result<(), Fault> {
        if !self.pump.active() {
            return Err(Fault::Gone);
        }
        let epoch = self.pump.mute_epoch();
        let muted = self.pump.muted();
        let endpoint = self.grant.endpoint;
        // A full mute/unmute between snapshots must reset worker-side
        // packet assembly even though the final level is unchanged.
        if !muted && !self.muted && self.epoch != epoch {
            link.exchange(&Command::Mute {
                key,
                endpoint,
                muted: true,
            })
            .await?
            .ok()?;
            self.muted = true;
        }
        if muted != self.muted {
            link.exchange(&Command::Mute {
                key,
                endpoint,
                muted,
            })
            .await?
            .ok()?;
            self.muted = muted;
        }
        self.epoch = epoch;
        let expires = expiry(until);
        if expires.saturating_sub(self.grant.expires) > 5_000_000_000 {
            let grant = Grant {
                expires,
                ..self.grant.clone()
            };
            link.exchange(&Command::Extend {
                key,
                grant: grant.clone(),
            })
            .await?
            .ok()?;
            self.pump.renew(&grant)?;
            self.grant = grant;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::Control;
    use super::*;
    use crate::{
        fixture::station::{self, LOCAL},
        lifecycle::tests::{fixture_engine, fixture_stop},
        management::webrtc_session::fixture_browser_principals,
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::{Value, json};

    async fn peer(live: &Observed) -> (Link, tokio::task::JoinHandle<Vec<Value>>) {
        responding(live, json!({"ok":true})).await
    }
    async fn responding(
        live: &Observed,
        reply: Value,
    ) -> (Link, tokio::task::JoinHandle<Vec<Value>>) {
        let station = Uuid::from_u128(1);
        let worker = Uuid::from_u128(2);
        let uid = rptadv_station_ipc::service_uid();
        let (a, b) = tokio::net::UnixStream::pair().unwrap();
        let task = tokio::spawn(async move {
            let mut ch = Control::negotiate(b, uid).await.unwrap();
            ch.receive().await.unwrap();
            ch.send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
                .await
                .unwrap();
            let mut packets = Vec::new();
            let mut peers = Vec::new();
            let mut release_children = Vec::new();
            while let Ok(packet) = ch.receive().await {
                if let Some(body) = packet.get("install") {
                    let g = &body["grant"];
                    let grant = Grant {
                        station,
                        worker,
                        endpoint: serde_json::from_value(g["endpoint"].clone()).unwrap(),
                        generation: g["generation"].as_u64().unwrap(),
                        downlink: 0,
                        uplink: 0,
                        rate: 48_000,
                        expires: g["expires"].as_u64().unwrap(),
                    };
                    let socket = ch.as_ref();
                    if body["release"] == true {
                        let sideband = super::super::sdk()
                            .unwrap()
                            .require_release_sideband()
                            .unwrap();
                        release_children.push(
                            socket
                                .async_io(tokio::io::Interest::READABLE, || {
                                    sideband.take(std::os::fd::AsFd::as_fd(socket))
                                })
                                .await
                                .unwrap(),
                        );
                    }
                    peers.push(
                        socket
                            .async_io(tokio::io::Interest::READABLE, || {
                                super::super::sdk()
                                    .unwrap()
                                    .accept_offer(std::os::fd::AsFd::as_fd(socket), &grant.pcm())
                            })
                            .await
                            .unwrap(),
                    );
                }
                packets.push(packet);
                ch.send(&reply).await.unwrap();
            }
            packets
        });
        (Link::open(a, uid, None, station, live).await.unwrap(), task)
    }

    pub(in crate::management::webrtc_session::gateway) fn installed_tail_fixture(
        pump: Pump,
        grant: Grant,
        keys: Arc<ReceiveStatus>,
        live: &Observed,
    ) -> (Attachments, Grants, Arc<AtomicBool>, Route) {
        let mut route = route();
        route.station_generation = live.owners[&route.key.port.into()];
        let grants = authorize(&route, live);
        let (attachments, closed, route) = installed_route(pump, grant, keys, route);
        (attachments, grants, closed, route)
    }

    fn installed_route(
        pump: Pump,
        grant: Grant,
        keys: Arc<ReceiveStatus>,
        mut route: Route,
    ) -> (Attachments, Arc<AtomicBool>, Route) {
        let id = route.key.session;
        route.endpoint = Some(grant.endpoint);
        let closed = Arc::new(AtomicBool::new(false));
        let observation = WebRtcObservation {
            binding: route.binding.into(),
            connection_generation: route.key.ice_generation,
            transceive: true,
            graph_generation: grant.generation,
            anchor: None,
            codec_input: None,
            decoded: None,
            ingress: None,
            sender_rate: None,
            receiver_quality: Vec::new(),
        };
        let attachments = Attachments(
            [(
                id,
                Attachment {
                    route,
                    closed: closed.clone(),
                    keys: Some(keys),
                    observation: Arc::new(Mutex::new(observation)),
                    admission: Admission::Joining(tokio::spawn(std::future::pending())),
                    pending: None,
                    installed: Some(Installed {
                        origin_ms: 0,
                        pump,
                        grant,
                        muted: false,
                        epoch: None,
                    }),
                },
            )]
            .into(),
        );
        (attachments, closed, route)
    }

    pub(in crate::management::webrtc_session::gateway) fn check_tail_retirement(
        make: impl Fn() -> (Pump, Grant, Arc<ReceiveStatus>),
    ) {
        let route = route();
        let live = Observed {
            status_ready: true,
            active_revision: Some("original".into()),
            owners: [(route.key.port.into(), route.station_generation)].into(),
            ..Observed::default()
        };
        let mut grants = authorize(&route, &live);
        let build = || {
            let (pump, grant, keys) = make();
            installed_route(pump, grant, keys, route)
        };
        for cause in ["deadline", "readiness", "revision", "generation"] {
            let (mut attachments, closed, _) = build();
            let mut tails = attachments.detach_parent_tails(&grants, &live);
            assert!(tails.retain_current(&live));
            let mut next = live.clone();
            match cause {
                "deadline" => tails.0[0].2 = Instant::now(),
                "readiness" => next.status_ready = false,
                "revision" => next.active_revision = Some("changed".into()),
                "generation" => next.owners.clear(),
                _ => unreachable!(),
            }
            assert!(!tails.retain_current(&next), "{cause}");
            assert!(closed.load(Ordering::Acquire));
        }
        for cause in ["joining", "parked", "revoked"] {
            let (mut attachments, closed, _) = build();
            let slot = attachments.0.get_mut(&route.key.session).unwrap();
            match cause {
                "joining" => slot.installed = None,
                "parked" => slot.installed.as_ref().unwrap().pump.park(),
                "revoked" => grants.close(route.key),
                _ => unreachable!(),
            }
            let tails = attachments.detach_parent_tails(&grants, &live);
            assert!(tails.0.is_empty(), "{cause}");
            assert!(closed.load(Ordering::Acquire));
        }
    }

    pub(in crate::management::webrtc_session::gateway) async fn reconcile_confirmed_drain(
        pump: Pump,
        grant: Grant,
        keys: Arc<ReceiveStatus>,
    ) -> Attachments {
        let route = route();
        let live = Observed {
            status_ready: true,
            active_revision: Some("drain-test".into()),
            owners: [(route.key.port.into(), route.station_generation)].into(),
            ..Observed::default()
        };
        let (mut attachments, grants, closed, route) =
            installed_tail_fixture(pump, grant, keys, &live);
        let (mut link, peer) = peer(&live).await;
        for inventory in [&[][..], &[route][..], &[][..]] {
            attachments
                .sync(&mut link, &Weak::new(), inventory, &grants, &live)
                .await
                .unwrap();
            assert!(
                !closed.load(Ordering::Acquire),
                "authenticated EOF with pending PCM must retain the active graph"
            );
        }
        drop(link);
        assert!(
            peer.await.unwrap().is_empty(),
            "a draining owner cannot be renewed"
        );
        attachments
    }

    fn route() -> Route {
        Route {
            key: WireKey {
                port: LOCAL.parse().unwrap(),
                session: Uuid::from_u128(4),
                ice_generation: 1,
            },
            binding: Uuid::from_u128(5),
            direction: Direction::Transceive,
            station_generation: 1,
            endpoint: None,
        }
    }

    fn authorize(route: &Route, live: &Observed) -> Grants {
        let mut grants = Grants::default();
        grants
            .admit(
                route,
                Uuid::from_u128(8),
                &fixture_browser_principals()[0],
                live,
                Instant::now(),
            )
            .unwrap();
        grants
    }

    #[tokio::test]
    async fn unknown_and_preinstalled_routes_cannot_start_an_admission() {
        let route = route();
        let live = Observed {
            status_ready: true,
            active_revision: Some("test".into()),
            owners: [(route.key.port.into(), 1)].into(),
            ..Observed::default()
        };
        let (mut link, task) = peer(&live).await;
        let mut attachments = Attachments::default();
        let missing = Weak::new();
        let grants = authorize(&route, &live);
        assert!(
            attachments
                .sync(&mut link, &missing, &[route, route], &grants, &live)
                .await
                .is_err()
        );
        for (candidate, permission) in [
            (route, &Grants::default()),
            (
                Route {
                    endpoint: Some(Uuid::from_u128(9)),
                    ..route
                },
                &grants,
            ),
            (route, &grants),
        ] {
            attachments
                .sync(&mut link, &missing, &[candidate], permission, &live)
                .await
                .unwrap();
            assert!(attachments.0.is_empty());
        }
        drop(link);
        assert_eq!(
            task.await.unwrap(),
            vec![json!({"reject":{"key":route.key}}); 3]
        );
        for (fault, expected) in [("gone", true), ("invalid", false)] {
            let (mut link, task) = responding(&live, json!({"fault":fault})).await;
            assert_eq!(
                attachments
                    .sync(&mut link, &missing, &[route], &grants, &live)
                    .await
                    .is_ok(),
                expected
            );
            drop(link);
            assert_eq!(
                task.await.unwrap(),
                vec![json!({"reject":{"key":route.key}})]
            );
        }
    }

    struct StopFixture(usize);
    impl Drop for StopFixture {
        fn drop(&mut self) {
            let status = fixture_stop();
            crate::fixture::RADIO_READY.store(self.0, Ordering::Release);
            if !std::thread::panicking() {
                assert_eq!(status, 0);
            }
        }
    }
    pub(in crate::management::webrtc_session::gateway) fn with_station<F: Future>(
        run: impl FnOnce(Arc<Engine>) -> F,
    ) -> F::Output {
        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _stop = StopFixture(crate::fixture::RADIO_READY.swap(1, Ordering::AcqRel));
        let configuration = station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[(
                LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            )],
        );
        let engine = unsafe {
            fixture_engine(
                configuration,
                crate::fixture::host_descriptor(),
                crate::fixture::control_descriptor(),
            )
        }
        .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(engine))
    }

    #[test]
    fn queued_admission_rechecks_closed_revision_expiry_and_generation_without_holding_ipc() {
        use std::sync::mpsc::sync_channel;
        with_station(|engine| async move {
            let live = engine.modular_observed();
            let station = Arc::downgrade(&engine);
            let (mut link, task) = peer(&live).await;
            let mut route = route();
            route.station_generation = live.owners[&route.key.port.into()];
            let (entered, held) = sync_channel(1);
            let (resume, release) = sync_channel(1);
            let blocked = std::thread::spawn(move || {
                engine.run(move |_| {
                    entered.send(()).unwrap();
                    release
                        .recv_timeout(Duration::from_secs(10))
                        .map_err(|_| RuntimeError::Rejected)
                })
            });
            held.recv_timeout(Duration::from_secs(5)).unwrap();
            // A fresh ICE generation can replace a queued admission. Neither
            // cancelled operation may claim the station on its way out.
            let mut grants = authorize(&route, &live);
            let mut attachments = Attachments::default();
            attachments
                .sync(&mut link, &station, &[route], &grants, &live)
                .await
                .unwrap();
            let previous = attachments.0[&route.key.session].closed.clone();
            let next = WireKey {
                ice_generation: 2,
                ..route.key
            };
            grants
                .reauthorize(route.key, next, Uuid::from_u128(8), &live, Instant::now())
                .unwrap();
            attachments
                .sync(
                    &mut link,
                    &station,
                    &[Route { key: next, ..route }],
                    &grants,
                    &live,
                )
                .await
                .unwrap();
            assert!(previous.load(Ordering::Acquire));
            assert_eq!(attachments.0[&next.session].route.key, next);
            drop(attachments);
            let mut admissions = Vec::new();
            for change in ["closed", "revision", "expiry", "generation"] {
                let mut grants = authorize(&route, &live);
                let d = grants.0.get_mut(&route.key.session).unwrap();
                match change {
                    "revision" => d.revision = "replaced".to_owned(),
                    "expiry" => d.until = Instant::now(),
                    "generation" => d.route.station_generation += 1,
                    _ => {}
                }
                let mut owner = Attachment::begin(&station, d).unwrap();
                if change == "closed" {
                    owner.closed.store(true, Ordering::Release)
                }
                owner.advance(&mut link, d.until).await.unwrap();
                assert!(owner.installed.is_none());
                admissions.push(owner);
            }
            resume.send(()).unwrap();
            blocked.join().unwrap().unwrap();
            for mut owner in admissions {
                let Admission::Joining(join) = &mut owner.admission else {
                    panic!()
                };
                assert!(matches!(join.await.unwrap(), Err(RuntimeError::Rejected)));
            }
            drop(link);
            assert!(task.await.unwrap().is_empty());
        });
    }

    #[test]
    fn retired_graph_and_lost_worker_cannot_recreate_an_endpoint() {
        with_station(|engine| async move {
            let live = engine.modular_observed();
            let station = Arc::downgrade(&engine);
            let (mut link, task) = peer(&live).await;
            let mut route = route();
            route.station_generation = live.owners[&route.key.port.into()];
            let grants = authorize(&route, &live);
            let d = &grants.0[&route.key.session];
            let mut owner = Attachment::begin(&station, d).unwrap();
            let Admission::Joining(join) = &mut owner.admission else {
                panic!()
            };
            let mut routes = join.await.unwrap().unwrap();
            let endpoint = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(ep) = routes.take() {
                        break ep;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            owner.admission = Admission::Ready(routes);
            owner.advance(&mut link, d.until).await.unwrap();
            assert!(owner.installed.is_none());
            let (_, egress) = rpt_advanced_core::audio::LinkAudioQueue::new(48_000, 32)
                .unwrap()
                .into_endpoints();
            let retired = Endpoint::for_playout_test(endpoint.clock.clone(), egress);
            retired.ingress.signals().end();
            assert!(matches!(owner.generation(&retired), Err(Fault::Gone)));
            tokio::time::timeout(Duration::from_secs(3), async {
                while !endpoint.admitted() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            {
                let _reading = owner.observation.lock().unwrap();
                assert!(owner.generation(&endpoint).unwrap().is_none());
            }
            owner.pending = Some(endpoint);
            owner.advance(&mut link, d.until).await.unwrap();
            drop(link);
            assert_eq!(task.await.unwrap().len(), 1);
            let (mut link, task) = peer(&live).await;
            tokio::time::timeout(Duration::from_secs(3), async {
                while owner.installed.as_ref().unwrap().pump.active() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(matches!(
                owner.advance(&mut link, d.until).await,
                Err(Fault::Gone)
            ));
            owner.closed.store(true, Ordering::Release);
            assert!(matches!(
                owner.advance(&mut link, d.until).await,
                Err(Fault::Gone)
            ));
            drop(link);
            assert!(task.await.unwrap().is_empty());
        });
    }

    #[test]
    fn adding_a_listener_redirects_the_existing_graph_without_reusing_its_grant() {
        with_station(|engine| async move {
            let station = Arc::downgrade(&engine);
            let live = engine.modular_observed();
            let (mut link, task) = peer(&live).await;
            let mut first = route();
            first.station_generation = live.owners[&first.key.port.into()];
            let second = Route {
                key: WireKey {
                    session: Uuid::from_u128(9),
                    ..first.key
                },
                binding: Uuid::from_u128(10),
                direction: Direction::ReceiveOnly,
                ..first
            };
            let mut grants = authorize(&first, &live);
            grants.0.extend(authorize(&second, &live).0);
            let mut attachments = Attachments::default();
            let mut routes = [first, second];
            let id = first.key.session;
            let mut generation = 0;
            for count in 1..=2 {
                tokio::time::timeout(Duration::from_secs(4), async {
                    loop {
                        attachments
                            .sync(&mut link, &station, &routes[..count], &grants, &live)
                            .await
                            .unwrap();
                        for route in &mut routes[..count] {
                            let owner = &attachments.0[&route.key.session];
                            if let Some(i) = &owner.installed {
                                route.endpoint = Some(i.grant.endpoint);
                            }
                        }
                        if routes[count - 1].endpoint.is_some()
                            && attachments.0[&id]
                                .installed
                                .as_ref()
                                .is_some_and(|i| i.grant.generation > generation && i.pump.active())
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap();
                generation = attachments.0[&id]
                    .installed
                    .as_ref()
                    .unwrap()
                    .grant
                    .generation;
            }
            verify_telemetry(&attachments, routes[1], &engine);
            let listener = attachments.0[&second.key.session].closed.clone();
            routes[0].endpoint = None;
            attachments
                .sync(&mut link, &station, &routes[..1], &grants, &live)
                .await
                .unwrap();
            assert!(attachments.0.is_empty());
            assert!(listener.load(Ordering::Acquire));
            drop(link);
            let packets = task.await.unwrap();
            let installs = packets
                .iter()
                .filter_map(|packet| packet.get("install"))
                .collect::<Vec<_>>();
            let redirects = installs
                .iter()
                .filter(|install| install["key"] == json!(first.key))
                .collect::<Vec<_>>();
            assert_eq!(redirects.len(), 2);
            assert_ne!(
                redirects[0]["grant"]["endpoint"],
                redirects[1]["grant"]["endpoint"]
            );
            assert!(
                installs
                    .iter()
                    .any(|r| r["key"] == json!(second.key) && r["muted"] == true)
            );
            assert_eq!(
                packets.last().unwrap(),
                &json!({"reject":{"key":first.key}})
            );
        });
    }

    fn verify_telemetry(attachments: &Attachments, route: Route, engine: &Arc<Engine>) {
        let owner = &attachments.0[&route.key.session];
        let installed = owner.installed.as_ref().unwrap();
        let generation = installed.grant.generation;
        let view = owner.observation.clone();
        let meter = json!({
            "graph_generation":generation,"source_generation":1,"end_sample":4000,
            "measurement_epoch":4,"valid_samples":2400,"clipped_samples":0,
            "monotonic_ms":installed.origin_ms+3,"dropped_snapshots":0,
            "quality":"valid","signal_state":"present","peak_dbfs":-7.0
        });
        let quality = json!({
            "binding":route.binding,"epoch":"3","clock_epoch":"3","source_generation":"1",
            "start":"1000","end":"4000","rate_hz":48000,
            "measurement":{"kind":"snr","db":20.125}
        });
        let full = json!({
            "key":route.key,"binding":route.binding,"direction":route.direction,
            "station_generation":route.station_generation,"endpoint":route.endpoint,
            "observation":{
              "graph_generation":generation,
              "anchor":{"binding":route.binding,"ssrc":12,"epoch":"3","source_generation":"1","source_sample":"1000","rtp_timestamp":"4294967000"},
              "codec_input":meter,"decoded":meter,
              "sender_rate":{"ssrc":12,"rtp_ticks":"48000","sender_elapsed_ns":"1000000000","receiver_elapsed_ns":"1000030000"},
              "receiver_quality":[quality]
            }
        });
        let decode = |row: &Value| {
            super::super::decode(&serde_json::to_vec(&json!({"routes":[row]})).unwrap())
        };
        let send = |row: &Value| {
            let Reply::Routes(rows) = decode(row).unwrap() else {
                panic!()
            };
            attachments.observe(rows);
        };
        for path in [
            "endpoint",
            "binding",
            "generation",
            "ice",
            "station",
            "session",
        ] {
            let mut stale = full.clone();
            match path {
                "generation" => stale["observation"]["graph_generation"] = json!(generation + 1),
                "ice" => stale["key"]["ice_generation"] = json!(2),
                "station" => stale["station_generation"] = json!(route.station_generation + 1),
                "session" => stale["key"]["session"] = json!(Uuid::from_u128(500)),
                field => stale[field] = json!(Uuid::from_u128(500)),
            }
            send(&stale);
            assert!(view.lock().unwrap().anchor.is_none());
        }
        let mut invalid = full.clone();
        invalid["observation"]["ingress"] = json!({});
        assert!(decode(&invalid).is_err());
        let mut invalid = full.clone();
        invalid["invalid"] = json!({});
        assert!(decode(&invalid).is_err());
        send(&full);
        if route.direction == Direction::ReceiveOnly {
            installed.pump.park();
            let mut late = full;
            late["observation"]["anchor"] = Value::Null;
            send(&late);
            let observed = view.lock().unwrap();
            assert_eq!(observed.anchor.as_ref().unwrap().ssrc, 12);
            assert!(observed.receiver_quality.is_empty());
            assert!(observed.decoded.is_none() && observed.sender_rate.is_none());
            return;
        }
        let clock = engine.clock();
        let port = route.key.port.into();
        let binding = route.binding.into();
        engine
            .run(move |host| {
                let status = host.live_domain(&[(port, route.station_generation)].into(), clock)?;
                let actual = &status.ports[&port].webrtc[&binding];
                assert_eq!(actual.anchor.as_ref().unwrap().ssrc, 12);
                assert_eq!(actual.codec_input.unwrap().monotonic_ms, 3);
                assert_eq!(actual.sender_rate.unwrap().rtp_ticks.0, 48000);
                assert_eq!(actual.receiver_quality.len(), 1);
                let ingress = actual.ingress.as_ref().unwrap();
                assert_eq!(ingress.decoded.measurement.unwrap().peak_dbfs, Some(-7.0));
                assert!(ingress.native_ingress.is_some());
                Ok(())
            })
            .unwrap();
        let mut fault = full.clone();
        fault["observation"]["receiver_quality"][0]["rate_hz"] = json!(8000);
        send(&fault);
        assert!(view.lock().unwrap().receiver_quality.is_empty());
        let mut wrong = full;
        wrong["observation"]["anchor"]["binding"] = json!(Uuid::from_u128(899));
        wrong["observation"]["codec_input"]["graph_generation"] = json!(generation + 1);
        wrong["observation"]["receiver_quality"][0]["source_generation"] = json!("2");
        send(&wrong);
        let actual = view.lock().unwrap();
        assert!(actual.anchor.is_none());
        assert!(actual.codec_input.is_none());
        assert!(actual.receiver_quality.is_empty());
    }

    #[test]
    fn graph_receipt_precedes_install_and_close_retires_both_directions() {
        with_station(|engine| async move {
            let live = engine.modular_observed();
            let station = Arc::downgrade(&engine);
            let mut route = route();
            route.station_generation = live.owners[&route.key.port.into()];
            let id = route.key.session;
            let mut grants = authorize(&route, &live);
            let (mut link, task) = peer(&live).await;
            let mut attachments = Attachments::default();
            grants.0.get_mut(&id).unwrap().until = Instant::now() + Duration::from_secs(4);
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    attachments
                        .sync(&mut link, &station, &[route], &grants, &live)
                        .await
                        .unwrap();
                    if let Some(installed) = &attachments.0[&id].installed {
                        assert!(installed.pump.active());
                        assert_ne!(installed.grant.generation, 0);
                        route.endpoint = Some(installed.grant.endpoint);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let gate = attachments.0[&id].closed.clone();
            grants
                .reauthorize(
                    route.key,
                    route.key,
                    Uuid::from_u128(8),
                    &live,
                    Instant::now(),
                )
                .unwrap();
            attachments
                .sync(&mut link, &station, &[route], &grants, &live)
                .await
                .unwrap();
            assert!(!gate.load(Ordering::Acquire));
            verify_telemetry(&attachments, route, &engine);
            let toggle = || {
                engine.run(|host| {
                        use crate::host::tests::commands::at;
                        use rpt_advanced_core::command_language::prepare_runtime_action;
                        let action=prepare_runtime_action(&json!({"action":"rx_mute_toggle","target":"peers","link_type":"webrtc"})).unwrap();
                        host.runtime.management_action(LOCAL.parse().unwrap(),"operator",&action,at(10)).unwrap();
                        Ok(())
                    }).unwrap();
            };
            // A mute interval entirely between two polls still forces
            // the remote decoder to discard the previous talk burst.
            for changes in [1, 1, 2] {
                for _ in 0..changes {
                    toggle()
                }
                attachments
                    .sync(&mut link, &station, &[route], &grants, &live)
                    .await
                    .unwrap();
            }
            grants.close(route.key);
            attachments
                .sync(&mut link, &station, &[route], &grants, &live)
                .await
                .unwrap();
            assert!(gate.load(Ordering::Acquire));
            assert!(attachments.0.is_empty());
            drop(link);
            let packets = task.await.unwrap();
            assert_eq!(packets[0]["install"]["muted"], false);
            assert_eq!(
                packets[1]["extend"]["grant"]["endpoint"],
                json!(route.endpoint)
            );
            for (packet, muted) in packets[2..6].iter().zip([true, false, true, false]) {
                assert_eq!(
                    *packet,
                    json!({"mute":{"key":route.key,"endpoint":route.endpoint,"muted":muted}})
                );
            }
            assert_eq!(packets[6], json!({"reject":{"key":route.key}}));
            assert_eq!(packets.len(), 7);
        });
    }
}
