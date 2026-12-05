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
                let slot = self.ports.entry(key).or_insert_with(|| Notice {
                    callsign: mailbox.callsign.clone(),
                    every,
                    next: now.saturating_add(every),
                    pending: None,
                });
                if slot.every != every || slot.callsign != mailbox.callsign {
                    *slot = Notice {
                        callsign: mailbox.callsign.clone(),
                        every,
                        next: now.saturating_add(every),
                        pending: None,
                    };
                }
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

    struct TestClip;
    impl PcmStreamReader for TestClip {
        fn render(&mut self, output: &mut [f32]) -> PcmRead {
            output[0] = 0.1;
            PcmRead::Samples(1)
        }
    }

    #[test]
    fn an_unread_count_change_retires_unplayed_audio_including_a_zero_count() {
        let clock = Arc::new(AtomicUsize::new(2));
        let mut clip = CurrentCount {
            source: Box::new(TestClip),
            clock: clock.clone(),
            count: 2,
            started: false,
        };
        clock.store(0, Ordering::Release);
        let mut output = [0.0];
        assert_eq!(clip.render(&mut output), PcmRead::Failed);
        assert_eq!(output, [0.0]);
        clock.store(2, Ordering::Release);
        assert_eq!(clip.render(&mut output), PcmRead::Samples(1));
        clock.store(3, Ordering::Release);
        assert_eq!(clip.render(&mut output), PcmRead::Samples(1));
    }
}
