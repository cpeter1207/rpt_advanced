//! Periodic voicemail notices reuse the station's local telemetry queue.
use super::{Job, Receipt, Tracked, VoiceStore, unix_ms};
use rpt_advanced_core::{
    audio::{MorseSwitch, PcmRead, PcmStreamReader},
    config::resources::{
        candidate::{ResourceId, ResourceScope},
        generation::RuntimeConfiguration,
    },
    runtime::{Runtime, RuntimeClock},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

type Count = Arc<AtomicUsize>;
type Watchers = BTreeMap<ResourceId, Count>;

#[derive(Default)]
pub(super) struct Notices {
    revision: Option<u64>,
    watches: Watchers,
    receiving: Option<mpsc::Receiver<Watchers>>,
    refresh_after: u64,
    ports: BTreeMap<(ResourceId, ResourceId), Notice>,
}

struct Notice {
    callsign: String,
    every: u64,
    next: u64,
    pending: Option<Receipt>,
}

impl Drop for Notice {
    fn drop(&mut self) {
        if let Some(receipt) = &self.pending {
            receipt.cancel();
        }
    }
}

struct CurrentCount {
    source: Box<dyn PcmStreamReader>,
    clock: Count,
    count: usize,
    started: bool,
}
impl PcmStreamReader for CurrentCount {
    fn start(&mut self) {
        self.source.start();
    }

    fn render(&mut self, output: &mut [f32]) -> PcmRead {
        if !self.started && self.clock.load(Ordering::Acquire) != self.count {
            return PcmRead::Failed;
        }
        let result = self.source.render(output);
        self.started |= matches!(result, PcmRead::Samples(1..) | PcmRead::FinalSamples(1..));
        result
    }

    fn select_morse_fallback(&mut self) -> MorseSwitch {
        self.source.select_morse_fallback()
    }

    fn cancel(&mut self) {
        self.source.cancel();
    }
}

impl Notices {
    fn refresh_schedule(&mut self, configuration: &RuntimeConfiguration, now: u64) {
        let mut keys = BTreeSet::new();
        let site = ResourceScope::Site(configuration.registry.site_id());
        let Some(site) = configuration.scopes.get(&site) else {
            self.ports.clear();
            return;
        };
        for (scope, port_settings) in &configuration.scopes {
            let ResourceScope::Port(port) = *scope else {
                continue;
            };
            let every = port_settings.policy.unread_interval_ms;
            if !port_settings.metadata.enabled || every == 0 {
                continue;
            }
            for mailbox in site.mailboxes.effective.values().filter(|mailbox| {
                mailbox.owner_account.is_some()
                    && mailbox
                        .announcement_ports
                        .as_ref()
                        .is_none_or(|ports| ports.contains(&port))
            }) {
                let key = (port, mailbox.binding.id);
                keys.insert(key);
                let notice = || Notice {
                    callsign: mailbox.callsign.clone(),
                    every,
                    next: now.saturating_add(every),
                    pending: None,
                };
                self.ports
                    .entry(key)
                    .and_modify(|slot| {
                        if slot.every != every || slot.callsign != mailbox.callsign {
                            *slot = notice();
                        }
                    })
                    .or_insert_with(notice);
            }
        }
        self.ports.retain(|key, _| keys.contains(key));
    }

    pub(super) fn pump<A: Send, C: Send>(
        &mut self,
        runtime: &mut Runtime<A, C>,
        store: &Arc<VoiceStore>,
        worker: &mpsc::Sender<Job>,
        clock: RuntimeClock,
    ) {
        let now = clock.now_ms;
        if self.revision != Some(runtime.revision()) {
            self.revision = Some(runtime.revision());
            self.refresh_after = now;
            if let Some(configuration) = runtime.modular_configuration() {
                self.refresh_schedule(configuration, now);
            } else {
                self.ports.clear();
            }
        }
        if let Some(receiving) = &self.receiving {
            match receiving.try_recv() {
                Ok(watches) => {
                    self.watches = watches;
                    self.receiving = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.receiving = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.receiving.is_none() && now >= self.refresh_after && !self.ports.is_empty() {
            // This refresh advances configured message expiry without involving audio.
            self.refresh_after = now.saturating_add(1_000);
            let mailboxes: BTreeSet<_> = self.ports.keys().map(|(_, mailbox)| *mailbox).collect();
            let (output, input) = mpsc::sync_channel(1);
            let store = store.clone();
            if worker
                .send(Box::new(move || {
                    let now = unix_ms();
                    let watches = mailboxes
                        .into_iter()
                        .filter_map(|mailbox| {
                            store
                                .observe_unread(mailbox, now)
                                .ok()
                                .map(|watch| (mailbox, watch))
                        })
                        .collect();
                    let _ = output.send(watches);
                }))
                .is_ok()
            {
                self.receiving = Some(input);
            }
        }
        for ((port, mailbox), notice) in &mut self.ports {
            if let Some(receipt) = &notice.pending {
                if self
                    .watches
                    .get(mailbox)
                    .is_some_and(|watch| watch.load(Ordering::Acquire) == 0)
                {
                    receipt.cancel();
                }
                if receipt.pending() {
                    continue;
                }
                if receipt.played() {
                    notice.next = now.saturating_add(notice.every);
                }
                notice.pending = None;
            }
            if now < notice.next {
                continue;
            }
            let Some(watch) = self.watches.get(mailbox) else {
                continue;
            };
            let count = watch.load(Ordering::Acquire);
            if count == 0 {
                continue;
            }
            let local = port.to_string();
            if let Ok((source, display)) =
                runtime.prepare_voice_unread(&local, &notice.callsign, count)
            {
                let receipt = Receipt::default();
                let clip = Box::new(CurrentCount {
                    source,
                    clock: watch.clone(),
                    count,
                    started: false,
                });
                let clip = Box::new(Tracked::new(clip, receipt.clone()));
                if runtime.queue_rf_voice(&local, clip, Some(&display)).is_ok() {
                    notice.pending = Some(receipt);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixture::station::{self, LOCAL, SECOND_LOCAL, SITE},
        host::{
            Host,
            tests::{clock, services},
        },
        media::text::tests::{SpeechFixture, preparer},
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;
    use std::time::Instant;

    const OWNER: &str = "d9b08a5d-d8e7-4dc7-a429-fc1cb9081180";

    struct TestClip(mpsc::Sender<&'static str>);
    impl PcmStreamReader for TestClip {
        fn start(&mut self) {
            self.0.send("start").unwrap();
        }
        fn render(&mut self, output: &mut [f32]) -> PcmRead {
            output[0] = 0.1;
            PcmRead::Samples(1)
        }
        fn select_morse_fallback(&mut self) -> MorseSwitch {
            self.0.send("fallback").unwrap();
            MorseSwitch::Selected
        }
        fn cancel(&mut self) {
            self.0.send("cancel").unwrap();
        }
    }

    #[test]
    fn an_unread_count_change_retires_unplayed_audio_including_a_zero_count() {
        let clock = Arc::new(AtomicUsize::new(2));
        let (events, observed) = mpsc::channel();
        let mut clip = CurrentCount {
            source: Box::new(TestClip(events)),
            clock: clock.clone(),
            count: 2,
            started: false,
        };
        clip.start();
        clock.store(0, Ordering::Release);
        let mut output = [0.0];
        assert_eq!(clip.render(&mut output), PcmRead::Failed);
        assert_eq!(output, [0.0]);
        clock.store(2, Ordering::Release);
        assert_eq!(clip.render(&mut output), PcmRead::Samples(1));
        clock.store(3, Ordering::Release);
        assert_eq!(clip.render(&mut output), PcmRead::Samples(1));
        assert_eq!(clip.select_morse_fallback(), MorseSwitch::Selected);
        clip.cancel();
        assert_eq!(
            observed.try_iter().collect::<Vec<_>>(),
            ["start", "fallback", "cancel"]
        );
    }

    #[test]
    fn configured_notice_owners_and_port_overrides_retire_old_pending_work() {
        let configuration = |interval, second_enabled| {
            station::prepare(
                &[
                    (LOCAL, "primary", json!({})),
                    (SECOND_LOCAL, "second", json!({"enabled":second_enabled})),
                ],
                &[
                    (
                        SITE,
                        ResourceKind::Command,
                        "",
                        json!({"voice_menu":{"timing":{"unread_interval_ms":7_000}}}),
                    ),
                    (
                        SECOND_LOCAL,
                        ResourceKind::Command,
                        "",
                        json!({"voice_menu":{"timing":{"unread_interval_ms":interval}}}),
                    ),
                    (
                        SITE,
                        ResourceKind::Mailbox,
                        "100",
                        json!({"owner_account":OWNER,"first_name":"All","callsign":"N0TEST"}),
                    ),
                    (
                        SITE,
                        ResourceKind::Mailbox,
                        "200",
                        json!({"owner_account":"d9b08a5d-d8e7-4dc7-a429-fc1cb9081181","first_name":"Designated","callsign":"N1TEST","announcement_ports":[SECOND_LOCAL]}),
                    ),
                    (
                        SITE,
                        ResourceKind::Mailbox,
                        "300",
                        json!({"first_name":"Legacy","callsign":"N2TEST"}),
                    ),
                ],
            )
        };
        let initial = configuration(8_000, true);
        let site = ResourceScope::Site(SITE.parse().unwrap());
        let inboxes = &initial.runtime().scopes[&site].mailboxes.effective;
        let all = inboxes["100"].binding.id;
        let designated = inboxes["200"].binding.id;
        let local = LOCAL.parse().unwrap();
        let second = SECOND_LOCAL.parse().unwrap();
        let mut notices = Notices::default();
        notices.refresh_schedule(initial.runtime(), 10);
        assert_eq!(notices.ports.len(), 3);
        assert_eq!(notices.ports[&(local, all)].next, 7_010);
        assert_eq!(notices.ports[&(second, all)].next, 8_010);
        let restricted = (second, designated);
        assert_eq!(notices.ports[&restricted].callsign, "N1TEST");
        let receipt = Receipt::default();
        notices.ports.get_mut(&restricted).unwrap().pending = Some(receipt.clone());

        notices.refresh_schedule(initial.runtime(), 20);
        assert!(receipt.pending());
        assert_eq!(notices.ports[&restricted].next, 8_010);
        notices.refresh_schedule(configuration(9_000, true).runtime(), 30);
        assert!(!receipt.pending());
        assert_eq!(notices.ports[&restricted].next, 9_030);
        notices.refresh_schedule(configuration(0, true).runtime(), 40);
        assert_eq!(notices.ports.len(), 1);
        notices.refresh_schedule(configuration(9_000, false).runtime(), 50);
        assert_eq!(notices.ports.len(), 1);
        assert_eq!(notices.ports[&(local, all)].next, 7_010);
        let mut unfinished = Arc::clone(initial.runtime());
        drop(initial);
        let unfinished = Arc::get_mut(&mut unfinished).unwrap();
        unfinished.scopes.remove(&site);
        notices.refresh_schedule(unfinished, 60);
        assert!(notices.ports.is_empty());
    }

    fn mailbox_configuration(callsign: &str) -> crate::management::PreparedConfiguration {
        station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[
                (
                    LOCAL,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (
                    LOCAL,
                    ResourceKind::TelemetrySettings,
                    "",
                    json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
                ),
                (
                    SITE,
                    ResourceKind::Mailbox,
                    "100",
                    json!({"owner_account":OWNER,"first_name":"Radio","callsign":callsign}),
                ),
            ],
        )
    }

    #[test]
    fn renamed_mailbox_retries_its_unread_notice_after_status_queue_capacity_returns() {
        use rpt_advanced_core::controller::TelemetryPhase;

        struct ShortNotice;
        impl PcmStreamReader for ShortNotice {
            fn render(&mut self, output: &mut [f32]) -> PcmRead {
                output[0] = 0.25;
                PcmRead::FinalSamples(1)
            }
        }

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let directory = std::env::temp_dir().join(format!(
            "rpt-unread-rename-{}",
            rptadv_peer_support::working_files::transaction::new_identity().unwrap()
        ));
        let store = Arc::new(VoiceStore::open(directory.clone(), Default::default()).unwrap());
        let port = LOCAL.parse().unwrap();
        let configuration = mailbox_configuration("N0TEST");
        let settings = &configuration.runtime().scopes[&ResourceScope::Port(port)];
        let key = (port, settings.mailboxes.effective["100"].binding.id);
        let every = settings.policy.unread_interval_ms;
        store
            .deposit(key.1, key.1, 48_000, &[0.1; 960], unix_ms())
            .unwrap();
        let mut at = clock();
        let mut host = Host::fixture_start(
            configuration,
            preparer(Arc::<SpeechFixture>::default()),
            services(),
            Instant::now(),
            at,
        )
        .unwrap();
        let (jobs, work) = mpsc::channel::<Job>();
        let mut notices = Notices::default();
        notices.pump(&mut host.runtime, &store, &jobs, at);
        work.try_recv().unwrap()();
        let original_due = notices.ports[&key].next;

        at.now_ms += every / 2;
        host.fixture_reload(mailbox_configuration("N1TEST"), at)
            .unwrap();
        notices.pump(&mut host.runtime, &store, &jobs, at);
        let renamed_due = at.now_ms + every;
        assert_eq!(notices.ports[&key].next, renamed_due);
        assert_eq!(notices.ports[&key].callsign, "N1TEST");
        at.now_ms = original_due;
        notices.pump(&mut host.runtime, &store, &jobs, at);
        assert_eq!(notices.watches[&key.1].load(Ordering::Acquire), 1);
        assert!(notices.ports[&key].pending.is_none());

        // Drive the fixture's normal transmit owner one block at a time. The
        // station cannot drain these four announcements between admissions.
        let lease = host.leases[0].1.clone();
        assert!(lease.lock().unwrap().quiesce());
        let mut owners = lease.lock().unwrap().owners.take().unwrap();
        for _ in 0..4 {
            host.runtime
                .queue_rf_voice(LOCAL, Box::new(ShortNotice), Some("Earlier notice"))
                .unwrap();
        }
        at.now_ms = renamed_due;
        notices.pump(&mut host.runtime, &store, &jobs, at);
        assert!(notices.ports[&key].pending.is_none());
        assert_eq!(notices.ports[&key].next, renamed_due);

        let mut render = || {
            owners
                .1
                .acquire()
                .unwrap()
                .state()
                .controller
                .process_audio(false, false, &[], &mut [0.0; 12_480]);
        };
        for _ in 0..4 {
            render();
        }
        let (events, lost, _) = host
            .runtime
            .node(LOCAL)
            .unwrap()
            .drain_telemetry_observations();
        assert!(!lost);
        assert_eq!(
            events
                .iter()
                .filter(|event| event.phase == TelemetryPhase::Started
                    && event.display_text() == Some("Earlier notice"))
                .count(),
            4
        );
        notices.pump(&mut host.runtime, &store, &jobs, at);
        assert!(notices.ports[&key].pending.as_ref().unwrap().pending());
        notices.pump(&mut host.runtime, &store, &jobs, at);
        render();
        let (events, lost, _) = host
            .runtime
            .node(LOCAL)
            .unwrap()
            .drain_telemetry_observations();
        assert!(!lost);
        assert_eq!(
            events
                .iter()
                .filter(|event| event.phase == TelemetryPhase::Queued)
                .count(),
            1
        );
        lease.lock().unwrap().owners = Some(owners);
        assert!(host.fixture_stop(at.now_ms));
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn unread_store_watches_drive_the_station_notice_and_cancel_read_items() {
        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let directory = std::env::temp_dir().join(format!(
            "rpt-unread-review-{}",
            rptadv_peer_support::working_files::transaction::new_identity().unwrap()
        ));
        let store = Arc::new(VoiceStore::open(directory.clone(), Default::default()).unwrap());
        let configuration = mailbox_configuration("N0TEST");
        let port = LOCAL.parse().unwrap();
        let scope = ResourceScope::Port(port);
        let mailbox = configuration.runtime().scopes[&scope].mailboxes.effective["100"]
            .binding
            .id;
        let every = configuration.runtime().scopes[&scope]
            .policy
            .unread_interval_ms;
        let message = store
            .deposit(mailbox, mailbox, 48_000, &[0.1; 960], unix_ms())
            .unwrap();
        let mut now = clock();
        let mut host = Host::fixture_start(
            configuration,
            preparer(Arc::<SpeechFixture>::default()),
            services(),
            Instant::now(),
            now,
        )
        .unwrap();
        let (jobs, work) = mpsc::channel::<Job>();
        let mut notices = Notices::default();
        notices.pump(&mut host.runtime, &store, &jobs, now);
        let refresh = work.try_recv().unwrap();
        let key = (port, mailbox);
        now.now_ms += every;
        notices.pump(&mut host.runtime, &store, &jobs, now);
        assert!(notices.watches.is_empty());
        assert!(notices.ports[&key].pending.is_none());
        let pending = Receipt::default();
        notices.ports.get_mut(&key).unwrap().pending = Some(pending.clone());
        notices.pump(&mut host.runtime, &store, &jobs, now);
        assert!(pending.pending());
        pending.cancel();
        refresh();
        let reservation = crate::media::NativeMediaPreparer::first_notice_reservation_bytes();
        crate::fixture::fail_allocation(reservation, || {
            notices.pump(&mut host.runtime, &store, &jobs, now);
        });
        assert_eq!(notices.watches[&mailbox].load(Ordering::Acquire), 1);
        assert_eq!(notices.ports[&key].next, now.now_ms);
        assert!(notices.ports[&key].pending.is_none());

        notices.pump(&mut host.runtime, &store, &jobs, now);
        assert_eq!(notices.watches[&mailbox].load(Ordering::Acquire), 1);
        let playback = notices.ports[&key]
            .pending
            .clone()
            .expect("unread notice queued");
        playback.complete();
        notices.pump(&mut host.runtime, &store, &jobs, now);
        assert_eq!(notices.ports[&key].next, now.now_ms + every);
        assert!(notices.ports[&key].pending.is_none());

        drop(work.try_recv().unwrap());
        now.now_ms += every;
        notices.pump(&mut host.runtime, &store, &jobs, now);
        let playback = notices.ports[&key]
            .pending
            .clone()
            .expect("next notice queued");
        store.mark_played(mailbox, message.id, unix_ms()).unwrap();
        notices.pump(&mut host.runtime, &store, &jobs, now);
        assert!(!playback.pending());
        assert!(notices.ports[&key].pending.is_none());
        assert_eq!(notices.watches[&mailbox].load(Ordering::Acquire), 0);
        drop(work);
        now.now_ms += 1_000;
        notices.pump(&mut host.runtime, &store, &jobs, now);
        assert!(notices.ports[&key].pending.is_none());
        assert!(host.fixture_stop(now.now_ms));
        std::fs::remove_dir_all(directory).unwrap();
    }
}
