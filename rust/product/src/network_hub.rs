//! Native audio clock for ports with a Network Hub interface.

use crate::{Error, abi};
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// One 20 ms block of native mono PCM at 48 kHz.
pub(crate) const FRAME_SAMPLES: usize = 960;
const FRAME_PERIOD: Duration = Duration::from_millis(20);

struct CallbackContext(*mut c_void);

// SAFETY: NetworkHub::start requires contexts valid for exclusive callback use on its thread.
unsafe impl Send for CallbackContext {}

impl CallbackContext {
    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

/// Software audio adapter for a station with no radio device.
pub(crate) struct NetworkHub {
    stopping: Arc<AtomicBool>,
    clock: Option<JoinHandle<()>>,
}

impl NetworkHub {
    /// Start clocking both native audio callbacks on one serialized adapter thread.
    ///
    /// # Safety
    /// The callback functions and their contexts must be valid on the adapter thread
    /// until this owner is dropped. Only this adapter may invoke the callbacks using
    /// these contexts while it is running.
    pub(crate) unsafe fn start(
        receive: abi::rptadv_radio_receive_v3,
        receive_context: *mut c_void,
        transmit: abi::rptadv_radio_transmit_v3,
        transmit_context: *mut c_void,
    ) -> Result<Self, Error> {
        let receive = receive.ok_or(Error::Admission)?;
        let transmit = transmit.ok_or(Error::Admission)?;
        let receive_context = CallbackContext(receive_context);
        let transmit_context = CallbackContext(transmit_context);
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let clock = thread::Builder::new()
            .name("rptadv-network-hub".into())
            .spawn(move || {
                let mut pcm = [0.0; FRAME_SAMPLES];
                let mut rx = abi::UrpNativeReceiveMetadataV2 {
                    v1: abi::UrpNativeReceiveMetadata {
                        struct_size: size_of::<abi::UrpNativeReceiveMetadataV2>() as u32,
                        abi_version: abi::URP_NATIVE_RECEIVE_METADATA_V2_ABI_VERSION,
                        generation_id: 1,
                        first_sample_index: 0,
                        frame_count: FRAME_SAMPLES as u32,
                        raw_receiver_keyed: 0,
                        receiver_keyed: 0,
                        vad_mode: 0,
                        rf_burst_id: 0,
                        vad_voice_sample_index: u64::MAX,
                        vad_preroll_frames: 0,
                        vad_voice_active: 0,
                        vad_score: 0.0,
                        status: 0,
                    },
                    carrier_active: 0,
                    subaudible_active: 0,
                    ctcss_decode_index: -1,
                    dcs_valid: 0,
                };
                let mut next = Instant::now() + FRAME_PERIOD;
                while !stop.load(Ordering::Acquire) {
                    let remaining = next.saturating_duration_since(Instant::now());
                    if !remaining.is_zero() {
                        thread::park_timeout(remaining);
                        continue;
                    }
                    pcm.fill(0.0);
                    // SAFETY: this thread exclusively borrows live contexts and full frame storage.
                    unsafe {
                        receive(
                            receive_context.as_ptr(),
                            &rx.v1,
                            pcm.as_mut_ptr(),
                            rx.v1.frame_count,
                        );
                    }
                    pcm.fill(0.0);
                    let (mut ptt, mut ctcss) = (0, 0);
                    // SAFETY: writable PCM and signal requests remain live throughout the callback.
                    unsafe {
                        transmit(
                            transmit_context.as_ptr(),
                            pcm.as_mut_ptr(),
                            rx.v1.frame_count,
                            &mut ptt,
                            &mut ctcss,
                        );
                    }
                    rx.v1.first_sample_index += u64::from(rx.v1.frame_count);
                    next += FRAME_PERIOD;
                    // Resume at normal cadence after a late callback instead of rendering a burst.
                    let now = Instant::now();
                    if next <= now {
                        next = now + FRAME_PERIOD;
                    }
                }
            })
            .map_err(|_| Error::Thread)?;
        Ok(Self {
            stopping,
            clock: Some(clock),
        })
    }

    /// Request retirement and report when both callbacks have returned.
    pub(crate) fn poll_stop(&self) -> bool {
        let clock = self.clock.as_ref().expect("owned audio clock");
        self.request_stop(clock);
        clock.is_finished()
    }

    fn request_stop(&self, clock: &JoinHandle<()>) {
        self.stopping.store(true, Ordering::Release);
        clock.thread().unpark();
    }
}

impl Drop for NetworkHub {
    fn drop(&mut self) {
        let clock = self.clock.take().expect("owned audio clock");
        self.request_stop(&clock);
        let _ = clock.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Sender};

    #[derive(Debug)]
    enum Event {
        Receive {
            at: Instant,
            first: u64,
            silent_unkeyed: bool,
        },
        Transmit {
            at: Instant,
            clean: bool,
        },
    }

    struct Probe {
        events: Sender<Event>,
        overrun: AtomicBool,
    }

    unsafe extern "C" fn receive(
        context: *mut c_void,
        metadata: *const abi::UrpNativeReceiveMetadata,
        buffer: *mut f32,
        count: u32,
    ) -> i32 {
        // SAFETY: the test keeps its probe alive until the adapter stops, and the callback borrows one span.
        let (probe, meta, pcm) = unsafe {
            (
                &*context.cast::<Probe>(),
                &*metadata,
                std::slice::from_raw_parts_mut(buffer, count as usize),
            )
        };
        let _ = probe.events.send(Event::Receive {
            at: Instant::now(),
            first: meta.first_sample_index,
            silent_unkeyed: count == 960
                && meta.frame_count == count
                && meta.struct_size == size_of::<abi::UrpNativeReceiveMetadataV2>() as u32
                && meta.abi_version == abi::URP_NATIVE_RECEIVE_METADATA_V2_ABI_VERSION
                && meta.generation_id != 0
                && meta.raw_receiver_keyed == 0
                && meta.receiver_keyed == 0
                && meta.vad_mode == 0
                && meta.vad_voice_active == 0
                && meta.vad_voice_sample_index == u64::MAX
                && meta.status == 0
                && pcm.iter().all(|&sample| sample == 0.0),
        });
        pcm.fill(-0.5);
        0
    }

    unsafe extern "C" fn transmit(
        context: *mut c_void,
        buffer: *mut f32,
        count: u32,
        ptt: *mut u32,
        ctcss: *mut u32,
    ) -> i32 {
        // SAFETY: the test owns the probe, and the adapter lends PCM and signal storage for this call.
        let (probe, pcm, ptt, ctcss) = unsafe {
            (
                &*context.cast::<Probe>(),
                std::slice::from_raw_parts_mut(buffer, count as usize),
                &mut *ptt,
                &mut *ctcss,
            )
        };
        let clean = count == 960 && *ptt == 0 && *ctcss == 0;
        pcm.fill(0.5);
        *ptt = 1;
        *ctcss = 1;
        if probe.overrun.swap(false, Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(60));
        }
        let _ = probe.events.send(Event::Transmit {
            at: Instant::now(),
            clean,
        });
        0
    }

    #[test]
    fn network_hub_clocks_silence_discards_output_and_stops_callbacks() {
        let (events, observation) = mpsc::channel();
        let probe = Probe {
            events,
            overrun: AtomicBool::new(true),
        };
        let context = std::ptr::from_ref(&probe).cast_mut().cast();
        // SAFETY: the synchronized test probe lives until the hub has been dropped.
        let hub = unsafe { NetworkHub::start(Some(receive), context, Some(transmit), context) }
            .expect("start Network Hub clock");
        let next = || observation.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut first_transmit = None;
        for expected in [0, 960, 1920] {
            let Event::Receive {
                at,
                first,
                silent_unkeyed,
            } = next()
            else {
                panic!("receive must precede transmit on each tick");
            };
            assert_eq!(first, expected);
            assert!(silent_unkeyed);
            if expected == 960 {
                let prior = first_transmit.unwrap();
                assert!(at - prior >= Duration::from_millis(15));
            }
            let Event::Transmit { at, clean } = next() else {
                panic!("each receive span must be followed by a transmit span");
            };
            assert!(clean);
            if expected == 0 {
                first_transmit = Some(at);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !hub.poll_stop() {
            assert!(Instant::now() < deadline, "audio callbacks must retire");
            thread::yield_now();
        }
        drop(hub);
        while observation.try_recv().is_ok() {}
        assert!(observation.recv_timeout(Duration::from_millis(50)).is_err());
    }
}
