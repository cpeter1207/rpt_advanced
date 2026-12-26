//! Single publication boundary and read-only management routes for status.
pub(crate) mod edges;
mod model;
mod pages;
mod peer;
mod query;
mod webrtc;

use super::stage::status as presentation;
pub(super) use super::stage::status::{SNAPSHOT, STREAM, scoped as scoped_view};
use super::{Api, Fault, Id, Observed, Snapshot, fresh};
#[cfg(test)]
use model::Owner;
use model::{Capture, RecordKey, Stamp};
use pages::Pages;
pub(super) use query::profile;
use query::{Query, Selection};
use rpt_advanced_core::management::routes::{Route, Target};
use rptadv_peer_support::https::{
    AdmittedRequest, BrowserPrincipal, ReadBody, Response, ServiceId, StatusMeter, StatusPublisher,
    StatusRead, StatusResyncReason, StatusStream, same_status_observation,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PAGE_TTL: Duration = Duration::from_secs(20);
const CACHE_BYTES: usize = 32 * 1024 * 1024;
const FAST_RECORDS: usize = 4096;
const LINK_DIAGNOSTIC_INTERVAL_MS: u64 = 1_000;

struct Subscriber {
    selection: Selection,
    sink: StatusPublisher,
    account: Option<Id>,
}

#[derive(PartialEq, Eq)]
struct Reader {
    service: ServiceId,
    browser: Option<BrowserPrincipal>,
}

struct Continuation {
    id: Id,
    reader: Reader,
    expires: Instant,
    pages: Arc<Pages>,
}

struct FastRecord {
    port: Id,
    station_generation: u64,
    value: Option<Arc<Value>>,
}

#[derive(Default)]
struct Published {
    latest: Option<Arc<Capture>>,
    cursor: u64,
    subscribers: Vec<Subscriber>,
    cache: VecDeque<Continuation>,
    fast: BTreeMap<RecordKey, FastRecord>,
}

fn selected_meters<'a>(
    capture: &'a Capture,
    selection: &'a Selection,
) -> impl Iterator<Item = StatusMeter> + 'a {
    capture
        .records
        .iter()
        .filter_map(move |(key, value)| key.selected_meter(selection, value))
}

impl Published {
    fn capture(&self, selection: &Selection) -> Result<Arc<Capture>, Fault> {
        let capture = self.latest.as_ref().ok_or(Fault::Unavailable)?;
        if selection
            .ports
            .iter()
            .any(|id| !capture.visible_ports.contains(id))
        {
            return Err(Fault::Missing);
        }
        Ok(Arc::clone(capture))
    }

    fn subscribe(
        &mut self,
        selection: Selection,
        sink: StatusPublisher,
        account: Option<Id>,
    ) -> Result<Arc<Capture>, Fault> {
        let capture = self.capture(&selection)?;
        self.subscribers
            .retain(|subscriber| subscriber.sink.is_open());
        self.subscribers
            .try_reserve(1)
            .map_err(|_| Fault::Unavailable)?;
        sink.seed_meters(selected_meters(&capture, &selection));
        self.subscribers.push(Subscriber {
            selection,
            sink,
            account,
        });
        Ok(capture)
    }

    fn publish(&mut self, mut next: Capture, owners: &BTreeMap<Id, u64>) {
        if let Some(previous) = self.latest.as_ref()
            && previous.stamp.monotonic_ms / LINK_DIAGNOSTIC_INTERVAL_MS
                == next.stamp.monotonic_ms / LINK_DIAGNOSTIC_INTERVAL_MS
        {
            // Packet and jitter counters change almost every block. Preserve
            // their latest diagnostic sample without delaying key or link edges.
            for (key, record) in &mut next.records {
                if key.polled_fields().contains(&"media")
                    && let Some(media) = previous.records.get(key).and_then(|row| row.get("media"))
                    && let Some(current) = record.get("media")
                    && current != media
                {
                    Arc::make_mut(record)["media"] = media.clone();
                }
            }
        }
        self.fast.retain(|key, record| {
            let port = record.port;
            if owners.get(&port) != Some(&record.station_generation) {
                return false;
            }
            // The polling projection catches up to removal once its old row disappears.
            if record.value.is_none() && !next.records.contains_key(key) {
                return false;
            }
            match &record.value {
                Some(value) => {
                    let mut observed = Arc::clone(value);
                    if let Some(poll) = next.records.get(key) {
                        for field in key.polled_fields() {
                            if let Some(new) = poll.get(field)
                                && observed.get(field) != Some(new)
                            {
                                Arc::make_mut(&mut observed)[*field] = new.clone();
                            }
                        }
                    }
                    if next.source_stale(port, key) {
                        if value["quality"] == "valid" {
                            Arc::make_mut(&mut observed)["quality"] = json!("stale");
                        } else if value["quality"] == "unavailable"
                            && key.path == ["radio_signals", "physical_transmit"]
                        {
                            // Readback can be unavailable while the software values are fresh.
                            // Clear these only from the current cut so a new sample can restore them.
                            let observed = Arc::make_mut(&mut observed);
                            observed["rendered_ptt"] = Value::Null;
                            observed["serviced_ptt"] = Value::Null;
                        }
                    }
                    next.records.insert(key.clone(), observed);
                }
                None => {
                    next.records.remove(key);
                }
            }
            true
        });
        let attached = next
            .records
            .iter()
            .filter_map(|(key, value)| key.live_entity(value))
            .collect::<BTreeSet<_>>();
        next.records.retain(|key, _| {
            key.dependency
                .as_ref()
                .is_none_or(|entity| attached.contains(entity))
        });
        self.subscribers
            .retain(|subscriber| subscriber.sink.is_open());
        next.cursor = self.cursor;
        if let Some(previous) = self.latest.as_ref() {
            let removals = previous.records.iter().filter_map(|(key, old)| {
                (!key.is_meter() && !next.records.contains_key(key)).then_some((
                    key,
                    Some(old.as_ref()),
                    None,
                ))
            });
            let upserts = next.records.iter().filter_map(|(key, new)| {
                let old = previous.records.get(key).map(Arc::as_ref);
                (!key.is_meter() && old.is_none_or(|old| !same_status_observation(old, new)))
                    .then_some((key, old, Some(new.as_ref())))
            });
            // Drop the pending measurement lane before any topology event can retire its key.
            if removals.clone().next().is_some() {
                for subscriber in &self.subscribers {
                    subscriber.sink.invalidate_meters();
                }
            }
            for (key, old, new) in removals.chain(upserts) {
                next.cursor = next.cursor.saturating_add(1);
                let mut event = None;
                for subscriber in self
                    .subscribers
                    .iter()
                    .filter(|sub| key.selected(&sub.selection))
                {
                    let value = event.get_or_insert_with(|| {
                        Arc::new(key.event(next.cursor, &next.stamp, old, new))
                    });
                    subscriber.sink.event(Arc::clone(value));
                }
            }
        }
        let mut batches = BTreeMap::<&Selection, Vec<StatusMeter>>::new();
        for subscriber in self
            .subscribers
            .iter()
            .filter(|sub| sub.selection.topics.contains(&query::Topic::Meters))
        {
            let selection = &subscriber.selection;
            let meters = batches
                .entry(selection)
                .or_insert_with(|| selected_meters(&next, selection).collect());
            subscriber.sink.meters(meters);
        }
        self.cursor = next.cursor;
        self.latest = Some(Arc::new(next));
    }

    fn apply(
        &mut self,
        edges: Vec<edges::Edge>,
        owners: &BTreeMap<Id, u64>,
        clock: Option<rpt_advanced_core::runtime::RuntimeClock>,
        lost: bool,
    ) {
        if lost {
            self.lose_edges();
            return;
        }
        let Some(current) = self.latest.as_mut() else {
            return;
        };
        if edges.is_empty() {
            return;
        }
        let current = Arc::make_mut(current);
        for edge in edges {
            let port = edge.port;
            let station_generation = edge.generation;
            if owners.get(&port) != Some(&station_generation) {
                continue;
            }
            let sample = edge.at_ms;
            let stamp = stamp_at(clock, sample);
            let (key, kind, mut value, terminal) = edge.record();
            if let Some(value) = value.as_mut() {
                value["observed_at"] = json!(stamp.utc);
                value["monotonic_ms"] = json!(sample.to_string());
            }
            let value = value.map(Arc::new);
            if let Some(entity) = key.entity()
                && value
                    .as_ref()
                    .is_none_or(|value| key.live_entity(value).is_none())
            {
                // A stale slow publication cannot bring back this generation's measurement.
                let retired = current
                    .records
                    .keys()
                    .filter(|record| record.dependency.as_ref() == Some(&entity))
                    .cloned()
                    .collect::<Vec<_>>();
                for record in retired {
                    current.records.remove(&record);
                    if record.is_meter() {
                        continue;
                    }
                    current.cursor = current.cursor.saturating_add(1);
                    let mut event = None;
                    for subscriber in self
                        .subscribers
                        .iter()
                        .filter(|sub| record.selected(&sub.selection))
                    {
                        subscriber.sink.invalidate_meters();
                        let row = event.get_or_insert_with(|| {
                            Arc::new(record.event(current.cursor, &stamp, None, None))
                        });
                        subscriber.sink.event(Arc::clone(row));
                    }
                }
            }
            match value.as_ref() {
                Some(value) => {
                    current.records.insert(key.clone(), Arc::clone(value));
                }
                None => {
                    current.records.remove(&key);
                }
            }
            if terminal.is_some() {
                // Playback IDs are unique within their epoch and never need tombstones.
                self.fast.remove(&key);
            } else {
                self.fast.insert(
                    key.clone(),
                    FastRecord {
                        port,
                        station_generation,
                        value: value.clone(),
                    },
                );
            }
            current.cursor = current.cursor.saturating_add(1);
            let mut event = None;
            for subscriber in self
                .subscribers
                .iter()
                .filter(|sub| key.selected(&sub.selection))
            {
                if value.is_none() {
                    subscriber.sink.invalidate_meters();
                }
                let document = event.get_or_insert_with(|| {
                    Arc::new(key.edge(
                        current.cursor,
                        &stamp,
                        kind,
                        value.as_deref(),
                        terminal.as_ref(),
                    ))
                });
                subscriber.sink.event(Arc::clone(document));
            }
        }
        if let Some(clock) = clock {
            current.stamp = stamp_at(Some(clock), clock.now_ms);
        }
        self.cursor = current.cursor;
        if self.fast.len() > FAST_RECORDS {
            self.lose_edges();
        }
    }

    fn lose_edges(&mut self) {
        for subscriber in &self.subscribers {
            subscriber.sink.resync(StatusResyncReason::ProducerLoss);
        }
        self.fast.clear();
        self.latest = None;
        self.cursor = self.cursor.saturating_add(1);
    }

    fn prune(&mut self, now: Instant) {
        self.cache.retain(|entry| entry.expires > now);
    }

    fn continuation(
        &mut self,
        id: Id,
        reader: &Reader,
        selection: &Selection,
        now: Instant,
    ) -> Result<Option<Arc<Pages>>, Fault> {
        self.prune(now);
        match self.cache.iter().find(|entry| entry.id == id) {
            Some(entry) if &entry.reader == reader && entry.pages.selection() == selection => {
                Ok(Some(Arc::clone(&entry.pages)))
            }
            Some(_) => Err(Fault::Missing),
            None => Ok(None),
        }
    }

    fn retain_capture(&mut self, id: Id, reader: Reader, pages: Pages, now: Instant) {
        self.prune(now);
        while self
            .cache
            .iter()
            .map(|entry| entry.pages.bytes())
            .sum::<usize>()
            + pages.bytes()
            > CACHE_BYTES
        {
            self.cache.pop_front();
        }
        self.cache.push_back(Continuation {
            id,
            reader,
            expires: now + PAGE_TTL,
            pages: Arc::new(pages),
        });
    }
}

struct Previous {
    domain: Arc<super::live::Domain>,
    active_revision: Option<String>,
    saved: Arc<Snapshot>,
    owners: std::collections::BTreeMap<Id, u64>,
}

/// The controller coordinator reads immutable owner publications without polling hardware.
pub(super) struct StatusApi {
    published: Mutex<Published>,
    started: Instant,
    previous: Mutex<Option<Previous>>,
    last_tick: Mutex<Option<Instant>>,
}

impl StatusApi {
    pub(super) fn new() -> Self {
        Self {
            published: Mutex::default(),
            started: Instant::now(),
            previous: Mutex::default(),
            last_tick: Mutex::default(),
        }
    }

    /// Only the projection worker admits new streams. Fetch one bounded roster
    /// outside the publication lock so a slow broker cannot hold up station events.
    pub(super) fn recheck_browsers(&self, load: impl FnOnce() -> Result<BTreeSet<Id>, Fault>) {
        {
            let mut hub = self.published.lock().expect("status observations");
            hub.subscribers.retain(|sub| sub.sink.is_open());
            if !hub.subscribers.iter().any(|sub| sub.account.is_some()) {
                return;
            }
        }
        // A missing account or unavailable roster ends delegated streams. Dropping
        // their publishers wakes both local and relayed readers, even when idle.
        let permitted = load().unwrap_or_default();
        self.published
            .lock()
            .expect("status observations")
            .subscribers
            .retain(|sub| sub.account.is_none_or(|id| permitted.contains(&id)));
    }

    pub(super) fn tick(&self, source: impl FnOnce() -> Option<(Observed, Arc<Snapshot>)>) {
        let now = Instant::now();
        let mut last_tick = self.last_tick.lock().expect("status cadence");
        if last_tick.is_some_and(|last| now.duration_since(last) < Duration::from_millis(50)) {
            return;
        }
        *last_tick = Some(now);
        drop(last_tick);
        if let Some((observed, saved)) = source() {
            self.publish(observed, saved);
        }
    }

    fn publish(&self, observed: Observed, saved: Arc<Snapshot>) {
        let (lost, edges) = observed
            .status_edges
            .as_ref()
            .map(|queue| queue.drain())
            .unwrap_or_default();
        let no_owners = BTreeMap::new();
        let owners = if observed.status_ready {
            &observed.owners
        } else {
            &no_owners
        };
        let clock = observed.clock;
        let monotonic_ms = clock.map_or_else(
            || u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            |clock| clock.now_ms,
        );
        let mut previous = self.previous.lock().expect("status publisher");
        let unchanged = previous.as_ref().is_some_and(|prev| {
            Arc::ptr_eq(&prev.domain, &observed.domain)
                && prev.active_revision == observed.active_revision
                && Arc::ptr_eq(&prev.saved, &saved)
                && &prev.owners == owners
        });
        let next = (!lost && !unchanged).then(|| {
            let stamp = stamp_at(clock, monotonic_ms);
            Capture::project(&observed, &saved, stamp)
        });
        let mut publication = self.published.lock().expect("status observations");
        if let Some(next) = next {
            publication.publish(next, owners);
        }
        publication.apply(edges, owners, clock, lost);
        if publication.latest.is_none() {
            // A lost edge requires a new cut even if every polling source stays idle.
            *previous = None;
        } else if !unchanged {
            *previous = Some(Previous {
                domain: observed.domain,
                active_revision: observed.active_revision,
                saved,
                owners: owners.clone(),
            });
        }
    }

    pub(super) fn handle(
        &self,
        request: &AdmittedRequest,
        route: &Route,
        api: &Api,
        boot: Id,
    ) -> Result<Output, Fault> {
        let stream = route.target == Target::StatusStream;
        // The HTTPS listener admits a WebSocket handshake only on the stream path.
        let query = Query::parse(request.target.query(), stream)?;
        // The normalized selector plus any emitted cursor must fit the listener target bound.
        if api.mount.len() + SNAPSHOT.len() + query.selection.selector.len() + 64 > 2048 {
            return Err(Fault::TooLarge);
        }
        if stream {
            self.stream(request, api, boot, query)
        } else {
            self.snapshot(request, api, boot, query)
        }
    }

    fn stream(
        &self,
        request: &AdmittedRequest,
        api: &Api,
        boot: Id,
        query: Query,
    ) -> Result<Output, Fault> {
        if !request.is_status_upgrade() {
            if !query.selection.ports.is_empty() {
                self.published
                    .lock()
                    .expect("status observations")
                    .capture(&query.selection)?;
            }
            return api
                .project(
                    "",
                    ReadBody::Status(StatusRead::Upgrade(query.selection.selector)),
                )
                .map(Output::Http);
        }
        let (sink, mut stream) = StatusStream::new(boot.to_string(), Vec::new(), query.meter_hz);
        // Bind to the account resolved at admission, never to a reusable login name.
        let account = request
            .browser_principal()
            .and_then(|_| super::access::actor_account(request.actor.as_str()));
        let capture = self
            .published
            .lock()
            .expect("status observations")
            .subscribe(query.selection.clone(), sink, account)?;
        let pages = Pages::new(capture, query.selection, fresh()?)?;
        let documents = (0..pages.len())
            .map(|index| {
                pages
                    .page(boot, index)
                    .map(|page| presentation::document(&api.mount, page, true))
            })
            .collect::<Result<Vec<_>, _>>()?;
        stream.set_snapshot_pages(documents);
        Ok(Output::Stream(stream))
    }

    fn snapshot(
        &self,
        request: &AdmittedRequest,
        api: &Api,
        boot: Id,
        query: Query,
    ) -> Result<Output, Fault> {
        let reader = Reader {
            service: request.actor.clone(),
            browser: request.browser_principal().cloned(),
        };
        let now = Instant::now();
        let read = if let Some((id, index)) = query.page {
            let pages = self
                .published
                .lock()
                .expect("status observations")
                .continuation(id, &reader, &query.selection, now)?;
            match pages {
                Some(pages) => StatusRead::Page(Box::new(pages.page(boot, index)?)),
                None => StatusRead::Expired(query.selection.selector),
            }
        } else {
            let capture = self
                .published
                .lock()
                .expect("status observations")
                .capture(&query.selection)?;
            let id = fresh()?;
            let pages = Pages::new(capture, query.selection, id)?;
            let page = pages.page(boot, 0)?;
            if pages.len() > 1 {
                self.published
                    .lock()
                    .expect("status observations")
                    .retain_capture(id, reader, pages, Instant::now());
            }
            StatusRead::Page(Box::new(page))
        };
        api.project("", ReadBody::Status(read)).map(Output::Http)
    }
}

pub(super) enum Output {
    Http(Response<Vec<u8>>),
    Stream(StatusStream),
}

fn stamp_at(clock: Option<rpt_advanced_core::runtime::RuntimeClock>, monotonic_ms: u64) -> Stamp {
    let wall_ms = if let Some(clock) = clock {
        i128::from(clock.wall_seconds) * 1000
            + i128::from(clock.wall_subsecond_ms)
            + i128::from(monotonic_ms)
            - i128::from(clock.now_ms)
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|now| i128::try_from(now.as_millis()).ok())
            .unwrap_or(-1)
    };
    let utc = i64::try_from(wall_ms.div_euclid(1000))
        .ok()
        .and_then(|seconds| {
            super::resources::utc_timestamp(seconds, wall_ms.rem_euclid(1000) as u16)
        });
    Stamp { utc, monotonic_ms }
}
#[cfg(test)]
impl<R: super::Runtime> super::Coordinator<R> {
    pub(crate) fn fixture_hold_status_publication(
        &self,
        check: impl FnOnce(&dyn Fn(AdmittedRequest)),
    ) {
        let _publication = self.status.published.lock().unwrap();
        check(&|request| self.serve(request));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::status::edges::{Edge, Payload, RadioSignal};

    const PORT: &str = "361c602c-7664-4600-990d-6bd6cae4b32c";

    fn capture(port: Id) -> Capture {
        Capture::fixture(
            port,
            Stamp {
                utc: Some("2026-11-25T18:00:00.000Z".into()),
                monotonic_ms: 100,
            },
        )
    }

    fn scope(port: Id) -> Selection {
        Query::parse(Some(&format!("port={port}")), false)
            .unwrap()
            .selection
    }

    #[test]
    fn live_subscriptions_grow_and_closed_subscriptions_are_retired() {
        let port = PORT.parse().unwrap();
        let mut hub = Published::default();
        hub.publish(capture(port), &BTreeMap::new());
        let readers = (0..32)
            .map(|_| {
                let (sink, stream) = StatusStream::new(PORT.to_owned(), Vec::new(), None);
                assert_eq!(hub.subscribe(scope(port), sink, None).unwrap().cursor, 0);
                stream
            })
            .collect::<Vec<_>>();
        assert_eq!(hub.subscribers.len(), readers.len());
        drop(readers);
        hub.publish(capture(port), &BTreeMap::new());
        assert!(hub.subscribers.is_empty());
    }

    #[test]
    fn browser_checks_share_one_unlocked_roster_and_leave_native_streams_alone() {
        let api = StatusApi::new();
        let port = PORT.parse().unwrap();
        let active = fresh().unwrap();
        let removed = fresh().unwrap();
        let mut hub = api.published.lock().unwrap();
        hub.publish(capture(port), &BTreeMap::new());
        let streams = [None, Some(active), Some(removed), Some(active)].map(|account| {
            let (sink, stream) = StatusStream::new(PORT.to_owned(), Vec::new(), None);
            hub.subscribe(scope(port), sink, account).unwrap();
            stream
        });
        drop(hub);
        let accounts = || {
            api.published
                .lock()
                .unwrap()
                .subscribers
                .iter()
                .map(|subscriber| subscriber.account)
                .collect::<Vec<_>>()
        };
        api.recheck_browsers(|| {
            assert!(api.published.try_lock().is_ok());
            Ok([active].into())
        });
        assert_eq!(accounts(), [None, Some(active), Some(active)]);
        api.recheck_browsers(|| Err(Fault::Unavailable));
        assert_eq!(accounts(), [None]);
        api.recheck_browsers(|| panic!("native streams need no account lookups"));
        drop(streams);
    }

    #[test]
    fn audio_meter_batches_follow_the_selected_radio_ports() {
        let first = PORT.parse().unwrap();
        let second = "4a270762-c776-453c-8fca-96bb8dc220e9".parse().unwrap();
        let mut current = capture(first);
        for port in [first, second] {
            let meter = RecordKey::new(
                Owner::Port(port),
                Some(query::Topic::Meters),
                &["meters", "local_rx"],
                "meter",
                "local_rx".into(),
                Some(1),
            );
            current
                .records
                .insert(meter, Arc::new(json!({"peak_dbfs":-4})));
        }
        let resources = RecordKey::new(
            Owner::Site,
            Some(query::Topic::Resources),
            &["resources"],
            "resources",
            "site".into(),
            None,
        );
        current
            .records
            .insert(resources, Arc::new(json!({"cpu_percent":2})));

        let mut selection = scope(first);
        assert_eq!(selected_meters(&current, &selection).count(), 0);
        selection.topics.insert(query::Topic::Meters);
        assert_eq!(selected_meters(&current, &selection).count(), 1);
        selection.ports.insert(second);
        assert_eq!(selected_meters(&current, &selection).count(), 2);
        selection.ports.clear();
        selection.site = true;
        selection.topics.insert(query::Topic::Resources);
        assert_eq!(selected_meters(&current, &selection).count(), 0);
    }

    #[test]
    fn published_site_resources_and_radio_graph_updates_keep_their_event_types() {
        let port = PORT.parse().unwrap();
        let stamp = capture(port).stamp;
        for (owner, topic, class, id, value, kind) in [
            (
                Owner::Site,
                None,
                "site",
                "site",
                json!({"ready":true}),
                "site.changed",
            ),
            (
                Owner::Site,
                Some(query::Topic::Resources),
                "resources",
                "resources",
                json!({"cpu_percent":2}),
                "resources.sampled",
            ),
            (
                Owner::Port(port),
                Some(query::Topic::Meters),
                "graph",
                "local_rx",
                json!({"graph_generation":"17"}),
                "audio.graph_changed",
            ),
        ] {
            let key = RecordKey::new(owner, topic, &[class, id], class, id.to_owned(), None);
            let event = key.event(1, &stamp, None, Some(&value));
            let scope = match owner {
                Owner::Site => json!({"site":true}),
                Owner::Port(id) => json!({"port_id":id.to_string()}),
            };
            assert_eq!(event["scope"], scope);
            assert_eq!(event["kind"], kind);
            assert_eq!(event["operation"], "upsert");
            assert_eq!(event["data"], value);
        }
    }

    #[test]
    fn port_removal_and_diagnostics_preserve_the_owning_generation() {
        let port: Id = PORT.parse().unwrap();
        let stamp = capture(port).stamp;
        let record = |topic, path: &[&str], class| {
            RecordKey::new(
                Owner::Port(port),
                topic,
                path,
                class,
                port.to_string(),
                Some(7),
            )
        };

        let key = record(
            Some(query::Topic::Diagnostics),
            &["diagnostics", "summary"],
            "diagnostics",
        );
        let summary = json!({"calendar": null, "last_dial": null, "last_disconnect": null});
        let changed = key.event(1, &stamp, None, Some(&summary));
        assert_eq!(changed["kind"], "diagnostics.changed");
        assert_eq!(changed["operation"], "upsert");
        assert_eq!(changed["data"], summary);

        let identity = record(None, &["identity"], "port");
        let old = json!({"id": PORT, "key": "1000", "generation": "7", "state": "active"});
        let removed = identity.event(2, &stamp, Some(&old), None);
        assert_eq!(removed["kind"], "port.removed");
        assert_eq!(removed["operation"], "remove");
        assert_eq!(removed["data"], json!({"id": PORT, "reason": "retired"}));
        for event in [changed, removed] {
            assert_eq!(event["scope"], json!({"port_id": PORT}));
            assert_eq!(event["subject"]["id"], PORT);
            assert_eq!(event["subject"]["generation"], "7");
        }
    }

    #[test]
    fn terminal_playback_removes_the_active_record_without_losing_its_public_cause() {
        let port: Id = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let mut hub = Published::default();
        hub.publish(capture(port), &owners);
        let edge = |kind, value, terminal| Edge {
            port,
            generation: 7,
            at_ms: 101,
            payload: Payload::Telemetry {
                id: "14".into(),
                playback_generation: 7,
                kind,
                value,
                terminal,
            },
        };
        hub.apply(
            vec![edge(
                "telemetry.queued",
                Some(json!({"phase":"queued"})),
                None,
            )],
            &owners,
            None,
            false,
        );
        assert_eq!(hub.fast.len(), 1);
        let retired = edge(
            "telemetry.cancelled",
            None,
            Some(json!({"id":"14","category":"courtesy","reason":"source_rekeyed"})),
        );
        let (key, kind, value, terminal) = edge(
            "telemetry.cancelled",
            None,
            Some(json!({"id":"14","category":"courtesy","reason":"source_rekeyed"})),
        )
        .record();
        let event = key.edge(
            2,
            &stamp_at(None, 102),
            kind,
            value.as_ref(),
            terminal.as_ref(),
        );
        assert_eq!(event["operation"], "remove");
        assert_eq!(event["data"]["reason"], "source_rekeyed");
        hub.apply(vec![retired], &owners, None, false);
        assert!(hub.fast.is_empty());
        assert!(hub.capture(&scope(port)).unwrap().records.is_empty());
    }

    #[test]
    fn registration_holds_an_immutable_cut_and_an_unkey_pulse_advances_twice() {
        let port: Id = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let mut hub = Published::default();
        hub.publish(capture(port), &owners);
        let (sink, _stream) = StatusStream::new(PORT.to_owned(), Vec::new(), None);
        let cut = hub.subscribe(scope(port), sink, None).unwrap();
        hub.apply(
            vec![
                Edge {
                    port,
                    generation: 7,
                    at_ms: 101,
                    payload: Payload::Radio(RadioSignal::Receive {
                        qualified: true,
                        duration_ms: None,
                    }),
                },
                Edge {
                    port,
                    generation: 7,
                    at_ms: 102,
                    payload: Payload::Radio(RadioSignal::Receive {
                        qualified: false,
                        duration_ms: Some(1),
                    }),
                },
                Edge {
                    port,
                    generation: 6,
                    at_ms: 103,
                    payload: Payload::Radio(RadioSignal::Receive {
                        qualified: true,
                        duration_ms: None,
                    }),
                },
            ],
            &owners,
            None,
            false,
        );
        assert_eq!(cut.cursor, 0);
        assert!(cut.records.is_empty());
        let next = hub.capture(&scope(port)).unwrap();
        assert_eq!(next.cursor, 2);
        let reading = next.records.values().next().unwrap();
        assert_eq!(reading["qualified"], false);
        assert_eq!(reading["duration_ms"], "1");
        assert_eq!(reading["monotonic_ms"], "102");
        hub.publish(capture(port), &BTreeMap::from([(port, 8)]));
        assert!(hub.capture(&scope(port)).unwrap().records.is_empty());
    }

    #[test]
    fn physical_transmit_software_feedback_expires_and_recovers_without_an_edge() {
        let port: Id = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let selection = scope(port);
        let sample = |at_ms, fresh| {
            let mut next = capture(port).with_fixture_transmit_feedback(port, fresh);
            next.stamp.monotonic_ms = at_ms;
            next
        };

        for (readback, quality, expired_quality, expired_software) in [
            (None, "unavailable", "unavailable", None),
            (Some(false), "valid", "stale", Some(true)),
        ] {
            let mut hub = Published::default();
            hub.publish(sample(100, true), &owners);
            hub.apply(
                vec![Edge {
                    port,
                    generation: 7,
                    at_ms: 101,
                    payload: Payload::Radio(RadioSignal::PhysicalTransmit {
                        rendered: Some(true),
                        serviced: Some(true),
                        observed: readback,
                    }),
                }],
                &owners,
                None,
                false,
            );

            for (next, expected_quality, software, cursor) in [
                (sample(200, true), quality, Some(true), 1),
                (sample(602, false), expired_quality, expired_software, 2),
                (sample(700, true), quality, Some(true), 3),
            ] {
                hub.publish(next, &owners);
                let latest = hub.capture(&selection).unwrap();
                let row = latest.records.values().next().unwrap();
                assert_eq!(row["quality"], expected_quality);
                assert_eq!(row["rendered_ptt"], json!(software));
                assert_eq!(row["serviced_ptt"], json!(software));
                assert_eq!(row["physical_ptt"], json!(readback));
                assert_eq!(row["monotonic_ms"], "101");
                assert_eq!(latest.cursor, cursor);
            }
        }
    }

    #[test]
    fn unkey_status_carries_authoritative_duration_and_suppression() {
        let port: Id = PORT.parse().unwrap();
        for (kerchunk, expected) in [(true, Some("kerchunk")), (false, None)] {
            let (key, kind, value, terminal) = Edge {
                port,
                generation: 7,
                at_ms: 101,
                payload: Payload::Radio(RadioSignal::ReceiveRelease(
                    rpt_advanced_core::controller::LocalReceiveRelease {
                        duration_samples: 63,
                        kerchunk,
                    },
                )),
            }
            .record();
            assert_eq!(kind, "radio.rx.unkeyed");
            assert_eq!(key.path, ["radio_signals", "last_release"]);
            assert!(terminal.is_none());
            let value = value.unwrap();
            assert_eq!(value["duration_ms"], "1");
            assert_eq!(value["duration_samples"], "63");
            assert_eq!(value["suppression_reason"].as_str(), expected);
        }
    }

    #[test]
    fn peer_diagnostics_keep_cadence_without_replacing_fast_key_state() {
        let port: Id = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let peer = "allstarlink:9182";
        let mut hub = Published::default();
        hub.publish(capture(port), &owners);
        hub.apply(
            vec![Edge {
                port,
                generation: 7,
                at_ms: 101,
                payload: Payload::Peer {
                    id: peer.to_owned(),
                    connection: 3,
                    kind: "link.connected",
                    value: Some(
                        json!({"state":"connected","transmit_keyed":true,"media":{"lost":"2"}}),
                    ),
                },
            }],
            &owners,
            None,
            false,
        );
        let mut polled = capture(port);
        polled.records.insert(
            RecordKey::new(
                Owner::Port(port),
                Some(query::Topic::Links),
                &["links", peer],
                "link",
                peer.to_owned(),
                Some(3),
            ),
            Arc::new(json!({"state":"connected","transmit_keyed":null,"media":{"lost":"4"}})),
        );
        polled.stamp.monotonic_ms = 500;
        hub.publish(polled.clone(), &owners);
        let latest = hub.capture(&scope(port)).unwrap();
        let value = latest.records.values().next().unwrap();
        assert_eq!(value["transmit_keyed"], true);
        assert_eq!(value["media"]["lost"], "2");
        assert_eq!(latest.cursor, 1);

        polled.stamp.monotonic_ms = 1_000;
        hub.publish(polled, &owners);
        let latest = hub.capture(&scope(port)).unwrap();
        let value = latest.records.values().next().unwrap();
        assert_eq!(value["transmit_keyed"], true);
        assert_eq!(value["media"]["lost"], "4");
        assert_eq!(latest.cursor, 2);

        let mut unchanged = hub.latest.as_deref().unwrap().clone();
        unchanged.stamp.monotonic_ms = 1_050;
        hub.publish(unchanged, &owners);
        let latest = hub.capture(&scope(port)).unwrap();
        let value = latest.records.values().next().unwrap();
        assert_eq!(value["transmit_keyed"], true);
        assert_eq!(value["media"]["lost"], "4");
        assert_eq!(latest.cursor, 2);

        // A second peer is observed by polling alone. A missing media sample does
        // not revive stale diagnostics during the interval between actual samples.
        let other = "allstarlink:9183";
        let key = RecordKey::new(
            Owner::Port(port),
            Some(query::Topic::Links),
            &["links", other],
            "link",
            other.to_owned(),
            Some(4),
        );
        let mut polled = capture(port);
        polled.stamp.monotonic_ms = 1_100;
        polled.records.insert(
            key.clone(),
            Arc::new(json!({"state":"connected","media":{"lost":"3"}})),
        );
        hub.publish(polled.clone(), &owners);
        assert_eq!(
            hub.capture(&scope(port)).unwrap().records[&key]["media"]["lost"],
            "3"
        );

        polled.stamp.monotonic_ms = 1_200;
        polled
            .records
            .insert(key.clone(), Arc::new(json!({"state":"connected"})));
        hub.publish(polled, &owners);
        let latest = hub.capture(&scope(port)).unwrap();
        assert_eq!(latest.records[&key]["state"], "connected");
        assert!(latest.records[&key].get("media").is_none());
    }

    #[test]
    fn dependent_graphs_and_meters_cannot_return_after_a_peer_retires() {
        let port: Id = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let public_peer = "allstarlink:9182";
        let chain = format!("link:{public_peer}:ingress");
        let owner = Owner::Port(port);
        let mut capture = capture(port);
        capture.records.insert(
            RecordKey::new(
                owner,
                Some(query::Topic::Links),
                &["links", public_peer],
                "link",
                public_peer.to_owned(),
                Some(3),
            ),
            Arc::new(json!({"state":"connected"})),
        );
        capture.records.insert(
            RecordKey::new(
                owner,
                Some(query::Topic::Meters),
                &["graphs", &chain],
                "graph",
                chain.clone(),
                Some(64),
            )
            .depends_on("link", public_peer, 3),
            Arc::new(json!({"chain_id":chain,"graph_generation":"64"})),
        );
        let meter = RecordKey::new(
            owner,
            Some(query::Topic::Meters),
            &["meters", "sample"],
            "meter",
            "sample".to_owned(),
            Some(64),
        )
        .depends_on("link", public_peer, 3);
        capture
            .records
            .insert(meter.clone(), Arc::new(json!({"peak_dbfs":-4})));
        let mut hub = Published::default();
        hub.publish(capture.clone(), &owners);
        let mut selection = scope(port);
        selection.topics.insert(query::Topic::Meters);
        let (sink, _stream) = StatusStream::new(PORT.to_owned(), Vec::new(), Some(10));
        let subscribed = hub.subscribe(selection.clone(), sink, None).unwrap();
        assert_eq!(subscribed.records.len(), 3);
        let mut pending = capture.clone();
        pending
            .records
            .insert(meter, Arc::new(json!({"peak_dbfs":-2})));
        hub.publish(pending, &owners);
        hub.apply(
            vec![Edge {
                port,
                generation: 7,
                at_ms: 101,
                payload: Payload::Peer {
                    id: public_peer.to_owned(),
                    connection: 3,
                    kind: "link.disconnected",
                    value: None,
                },
            }],
            &owners,
            None,
            false,
        );
        let retired = hub.capture(&selection).unwrap();
        assert!(retired.records.is_empty());
        assert_eq!(retired.cursor, subscribed.cursor + 2);
        // The latest polling view has yet to see the retirement.
        hub.publish(capture, &owners);
        let polled = hub.capture(&selection).unwrap();
        assert!(polled.records.is_empty());
        assert_eq!(polled.cursor, retired.cursor);
    }

    #[test]
    fn device_fault_clears_radio_source_indications_until_the_next_observation() {
        let port: Id = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let mut hub = Published::default();
        hub.publish(capture(port), &owners);
        let apply = |hub: &mut Published, at_ms, signal| {
            hub.apply(
                vec![Edge {
                    port,
                    generation: 7,
                    at_ms,
                    payload: Payload::Radio(signal),
                }],
                &owners,
                None,
                false,
            );
        };
        let source = |active| RadioSignal::Source {
            raw: active,
            carrier: active,
            vad_mode: 1,
            voice: active,
        };
        let selection = scope(port);

        apply(&mut hub, 101, source(true));
        let keyed = hub.capture(&selection).unwrap();
        assert_eq!(
            keyed.records.values().next().unwrap()["qualified_carrier"],
            true
        );

        apply(&mut hub, 102, RadioSignal::Fault);
        let failed = hub.capture(&selection).unwrap();
        assert_eq!(failed.cursor, keyed.cursor + 1);
        let reading = failed.records.values().next().unwrap();
        assert_eq!(reading["quality"], "fault");
        assert_eq!(reading["monotonic_ms"], "102");
        for field in [
            "physical_cos",
            "raw_keyed",
            "qualified_carrier",
            "ctcss",
            "dcs",
            "vad",
        ] {
            assert_eq!(reading.get(field), Some(&Value::Null), "{field}");
        }

        apply(&mut hub, 103, source(false));
        let recovered = hub.capture(&selection).unwrap();
        assert_eq!(recovered.cursor, failed.cursor + 1);
        let reading = recovered.records.values().next().unwrap();
        assert_eq!(reading["quality"], "valid");
        assert_eq!(reading["raw_keyed"], false);
        assert_eq!(reading["qualified_carrier"], false);
        assert_eq!(reading["vad"], json!({"mode":"continuous","speech":false}));
    }

    #[test]
    fn unavailable_receiver_admission_replaces_the_last_carrier_observation() {
        let port: Id = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let mut hub = Published::default();
        let selection = scope(port);
        hub.publish(capture(port), &owners);
        let mut cursor = hub.capture(&selection).unwrap().cursor;

        for (generation, at_ms, signal, quality, qualified) in [
            (
                7,
                101,
                RadioSignal::Receive {
                    qualified: true,
                    duration_ms: None,
                },
                "valid",
                Some(true),
            ),
            (7, 102, RadioSignal::ReceiveUnknown, "unavailable", None),
            (
                6,
                103,
                RadioSignal::Receive {
                    qualified: true,
                    duration_ms: None,
                },
                "unavailable",
                None,
            ),
            (
                7,
                104,
                RadioSignal::Receive {
                    qualified: false,
                    duration_ms: None,
                },
                "valid",
                Some(false),
            ),
        ] {
            hub.apply(
                vec![Edge {
                    port,
                    generation,
                    at_ms,
                    payload: Payload::Radio(signal),
                }],
                &owners,
                None,
                false,
            );
            let selected = hub.capture(&selection).unwrap();
            cursor += u64::from(generation == 7);
            assert_eq!(selected.cursor, cursor);
            assert_eq!(selected.records.len(), 1);
            let row = selected.records.values().next().unwrap();
            assert_eq!(row["quality"], quality);
            assert_eq!(row["qualified"], json!(qualified));
            assert_eq!(row["duration_ms"], Value::Null);
            assert_eq!(
                row["monotonic_ms"],
                if generation == 7 { at_ms } else { 102 }.to_string()
            );
        }
    }

    #[test]
    fn edge_loss_invalidates_fast_rows_and_never_rewinds_the_cursor() {
        let port: Id = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let mut hub = Published::default();
        hub.publish(capture(port), &owners);
        hub.apply(
            vec![Edge {
                port,
                generation: 7,
                at_ms: 101,
                payload: Payload::Radio(RadioSignal::Receive {
                    qualified: true,
                    duration_ms: None,
                }),
            }],
            &owners,
            None,
            false,
        );
        let old = hub.capture(&scope(port)).unwrap();
        let queue = edges::EdgeQueue::default();
        let receive_edge = |at_ms: u64| Edge {
            port,
            generation: 7,
            at_ms,
            payload: Payload::Radio(RadioSignal::Receive {
                qualified: at_ms.is_multiple_of(2),
                duration_ms: None,
            }),
        };
        // Carrier chatter from the active station overruns the producer queue.
        for at_ms in 102..2150 {
            queue.push(receive_edge(at_ms));
        }
        let (lost, pending) = queue.drain();
        assert!(lost && !pending.is_empty());
        hub.apply(pending, &owners, None, lost);
        assert!(matches!(hub.capture(&scope(port)), Err(Fault::Unavailable)));

        // A later good handoff cannot restore a partial cut before the next poll.
        queue.push(receive_edge(2150));
        let (lost, pending) = queue.drain();
        assert!(!lost);
        assert_eq!(pending.len(), 1);
        hub.apply(pending, &owners, None, lost);
        assert!(matches!(hub.capture(&scope(port)), Err(Fault::Unavailable)));
        hub.publish(capture(port), &owners);
        let recovered = hub.capture(&scope(port)).unwrap();
        assert!(recovered.cursor > old.cursor);
        assert!(recovered.records.is_empty());
    }

    #[test]
    fn retired_link_generations_force_a_fresh_cut_when_fast_history_is_full() {
        let port = PORT.parse().unwrap();
        let owners = BTreeMap::from([(port, 7)]);
        let mut hub = Published::default();
        hub.publish(capture(port), &owners);
        let retire = |connection| Edge {
            port,
            generation: 7,
            at_ms: 100 + connection,
            payload: Payload::Peer {
                id: "allstarlink:9182".into(),
                connection,
                kind: "link.disconnected",
                value: None,
            },
        };
        // Repeated sessions may retire before the polling source changes.
        for connection in 1..=FAST_RECORDS as u64 {
            hub.apply(vec![retire(connection)], &owners, None, false);
        }
        let last = hub.capture(&scope(port)).unwrap().cursor;
        hub.apply(vec![retire(FAST_RECORDS as u64 + 1)], &owners, None, false);
        assert!(matches!(hub.capture(&scope(port)), Err(Fault::Unavailable)));
        hub.publish(capture(port), &owners);
        let recovered = hub.capture(&scope(port)).unwrap();
        assert!(recovered.cursor > last);
        assert!(recovered.records.is_empty());
    }

    #[test]
    fn all_ports_share_one_compact_selection_across_a_paged_capture() {
        let selectors = "site=true&all_ports=true&topics=radio";
        let selection = Query::parse(Some(selectors), false).unwrap().selection;
        assert_eq!(selection.selector, selectors);
        assert_eq!(
            Query::parse(Some(selectors), true).unwrap().selection,
            selection
        );

        let first: Id = PORT.parse().unwrap();
        let mut captured = capture(first);
        let samples = "x".repeat(128 * 1024);
        for serial in 0..48 {
            let name = format!("361c602c-7664-4600-990d-{serial:012}");
            let id = name.parse().unwrap();
            captured.visible_ports.push(id);
            captured.records.insert(
                RecordKey::new(
                    Owner::Port(id),
                    Some(query::Topic::Radio),
                    &["radio"],
                    "radio",
                    name,
                    None,
                ),
                Arc::new(json!({"test":samples})),
            );
        }
        let pages = Pages::new(Arc::new(captured), selection, first).unwrap();
        assert!(pages.len() > 1);
        let api = Api::new("/api/v1").unwrap();
        let mut ports = 0;
        for index in 0..pages.len() {
            let page = presentation::document(&api.mount, pages.page(first, index).unwrap(), false);
            assert_eq!(page["snapshot_id"], PORT);
            assert_eq!(page["selection"]["all_ports"], true);
            assert_eq!(page["selection"]["ports"], json!([]));
            assert_eq!(
                page["_links"]["rpt:status-stream"]["href"],
                format!("/api/v1/status/stream/?{selectors}")
            );
            if let Some(next) = page["_links"]["next"]["href"].as_str() {
                assert!(next.len() < 2048);
                let query = next.split_once('?').unwrap().1;
                assert_eq!(
                    Query::parse(Some(query), false).unwrap().selection,
                    *pages.selection()
                );
            }
            ports += page["status"]["ports"].as_object().unwrap().len();
        }
        assert_eq!(ports, 48);
    }

    #[test]
    fn paging_keeps_one_large_ports_original_rows_and_expires() {
        let port: Id = PORT.parse().unwrap();
        let mut captured = capture(port);
        // One radio port exceeds the transport response budget.
        let message = "x".repeat(256 * 1024);
        for node in 10..35 {
            let name = node.to_string();
            let key = RecordKey::new(
                Owner::Port(port),
                Some(query::Topic::Links),
                &["links", &name],
                "link",
                name.clone(),
                Some(5),
            );
            captured
                .records
                .insert(key, Arc::new(json!({"node":name,"test":message})));
        }
        let mut hub = Published::default();
        let owners = BTreeMap::from([(port, 5)]);
        hub.publish(captured, &owners);
        let pages = Pages::new(hub.capture(&scope(port)).unwrap(), scope(port), port).unwrap();
        assert!(pages.len() > 1);
        let api = Api::new("/api/v1").unwrap();
        let start = Instant::now();
        let reader = || Reader {
            service: ServiceId::new("cli").unwrap(),
            browser: None,
        };
        hub.retain_capture(port, reader(), pages, start);
        hub.publish(capture(port), &owners);
        let other = Reader {
            service: ServiceId::new("nginx").unwrap(),
            browser: None,
        };
        assert!(matches!(
            hub.continuation(port, &other, &scope(port), start),
            Err(Fault::Missing)
        ));
        let mut wrong_selection = scope(port);
        wrong_selection.site = true;
        assert!(matches!(
            hub.continuation(port, &reader(), &wrong_selection, start),
            Err(Fault::Missing)
        ));
        let saved = hub
            .continuation(port, &reader(), &scope(port), start)
            .unwrap()
            .unwrap();
        let mut rows = 0;
        for index in 0..saved.len() {
            let page = presentation::document(&api.mount, saved.page(port, index).unwrap(), false);
            assert!(serde_json::to_vec(&page).unwrap().len() <= 4 * 1024 * 1024);
            assert_eq!(page["snapshot_id"], PORT);
            assert_eq!(page["state_cursor"], "0");
            let links = &page["status"]["ports"][PORT]["links"];
            rows += links.as_object().unwrap().len();
            assert_eq!(page["complete"], index + 1 == saved.len());
        }
        assert_eq!(rows, 25);
        assert!(
            hub.continuation(port, &reader(), &scope(port), start + PAGE_TTL)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn default_site_snapshot_retires_only_the_oldest_paged_continuation() {
        let port: Id = PORT.parse().unwrap();
        let mut captured = capture(port);
        let payload = Arc::new(json!({"text": "x".repeat(pages::PAGE_BYTES / 2)}));
        for name in ["first", "second"] {
            let key = RecordKey::new(
                Owner::Site,
                Some(query::Topic::Diagnostics),
                &["diagnostics", name],
                "diagnostic",
                name.to_owned(),
                None,
            );
            captured.records.insert(key, Arc::clone(&payload));
        }
        let captured = Arc::new(captured);
        let selection = Query::parse(None, false).unwrap().selection;
        assert_eq!(selection.selector, "site=true");
        let id = |index| {
            format!("361c602c-7664-4600-990d-{index:012}")
                .parse()
                .unwrap()
        };
        let reader = || Reader {
            service: ServiceId::new("cli").unwrap(),
            browser: None,
        };
        let mut hub = Published::default();
        let now = Instant::now();
        let first = Pages::new(Arc::clone(&captured), selection.clone(), id(0)).unwrap();
        assert_eq!(first.len(), 2);
        let retained = CACHE_BYTES / first.bytes();
        assert!(retained > 1);
        hub.retain_capture(id(0), reader(), first, now);
        for index in 1..=retained {
            let pages = Pages::new(Arc::clone(&captured), selection.clone(), id(index)).unwrap();
            assert_eq!(pages.len(), 2);
            hub.retain_capture(id(index), reader(), pages, now);
        }
        assert!(
            hub.continuation(id(0), &reader(), &selection, now)
                .unwrap()
                .is_none()
        );
        assert!(
            hub.continuation(id(1), &reader(), &selection, now)
                .unwrap()
                .is_some()
        );
        let newest = hub
            .continuation(id(retained), &reader(), &selection, now)
            .unwrap()
            .unwrap();
        let api = Api::new("/api/v1").unwrap();
        let page = presentation::document(&api.mount, newest.page(port, 0).unwrap(), false);
        assert_eq!(
            page["_links"]["next"]["href"],
            format!(
                "/api/v1/status/snapshot/?site=true&cursor={}&page=1",
                id(retained)
            )
        );
        let stream = presentation::document(&api.mount, newest.page(port, 1).unwrap(), true);
        assert_eq!(
            stream["_links"]["self"]["href"],
            "/api/v1/status/snapshot/?site=true"
        );
        assert!(stream["_links"].get("next").is_none());
    }
}
