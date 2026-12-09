//! Receive-only progress retained by one originating frontend request and its SIP call.
use crate::abi;
use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

// The Product allows the remaining 150 ms after poll entry, including conversion and playback.
const PRIVATE_RESIDENCE_NS: u64 = 50_000_000;
const MAX_FRAMES: usize = 9600; // 200 ms at the largest negotiated rate (48 kHz).

struct Block {
    available: u64,
    pcm: Box<[f32]>,
    used: usize,
}

#[derive(Default)]
pub(crate) struct Progress {
    ringing: AtomicBool,
    original: AtomicBool,
    ended: AtomicBool,
    status: AtomicU32,
    rate: AtomicU32,
    frames: Mutex<VecDeque<Block>>,
}

impl Progress {
    pub(crate) fn observe(&self, ringing: bool, terminal: bool, status: u32) {
        if ringing {
            self.ringing.store(true, Ordering::Release);
        }
        if status != 0 {
            self.status.store(status, Ordering::Release);
        }
        if terminal {
            self.ended.store(true, Ordering::Release);
        }
    }

    pub(crate) fn sink(&self, rate: u32, now: u64) -> abi::rptadv_peer_source_sink_v1 {
        self.rate.store(rate, Ordering::Release);
        abi::rptadv_peer_source_sink_v1 {
            struct_size: size_of::<abi::rptadv_peer_source_sink_v1>() as u32,
            abi_version: 1,
            context: std::ptr::from_ref(self).cast_mut().cast(),
            host_clock_epoch: 1,
            reference_now_ns: now,
            audio_timed: Some(capture),
            gap: Some(gap),
            digit: Some(digit),
            source_discontinuity: Some(cut),
            ..unsafe { std::mem::zeroed() }
        }
    }

    fn admit(&self, born: u64, samples: &[f32], now: impl FnOnce() -> u64) {
        // The only caller supplies the nonempty extent checked by capture.
        if self.ended.load(Ordering::Acquire) {
            return;
        }
        let now = now();
        if now == 0 || born > now || samples.len() > MAX_FRAMES {
            return;
        }
        self.original.store(true, Ordering::Release);
        let mut queue = match self.frames.try_lock() {
            Ok(q) => q,
            Err(_) => return,
        };
        let allowed = self.rate.load(Ordering::Acquire) as usize / 5;
        let mut held: usize = queue.iter().map(|b| b.pcm.len() - b.used).sum();
        while let Some(old) = queue.front() {
            if now.saturating_sub(old.available) <= PRIVATE_RESIDENCE_NS
                && held + samples.len() <= allowed
            {
                break;
            }
            held -= old.pcm.len() - old.used;
            queue.pop_front();
        }
        if samples.len() <= allowed {
            queue.push_back(Block {
                available: now,
                pcm: samples.into(),
                used: 0,
            });
        }
    }

    /// Only raw writes to the validated, separate caller-provided PCM output.
    pub(crate) unsafe fn copy(&self, pcm: *mut f32, capacity: usize) -> (u32, u32, usize, u32) {
        // A terminal event can arrive before or during the provisional copy.
        let completed = || {
            self.ended
                .load(Ordering::Acquire)
                .then(|| (0, self.status.load(Ordering::Acquire), 0, 0))
        };
        let status = self.status.load(Ordering::Acquire);
        if let Some(terminal) = completed() {
            return terminal;
        }
        let ring = u32::from(
            self.ringing.load(Ordering::Acquire) && !self.original.load(Ordering::Acquire),
        );
        let mut copied = 0;
        if capacity != 0
            && let Ok(mut q) = self.frames.try_lock()
        {
            let now = crate::frontend::monotonic_ns();
            while copied < capacity {
                let Some(block) = q.front_mut() else { break };
                if now
                    .checked_sub(block.available)
                    .is_some_and(|age| age <= PRIVATE_RESIDENCE_NS)
                {
                    let count = (block.pcm.len() - block.used).min(capacity - copied);
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            block.pcm.as_ptr().add(block.used),
                            pcm.add(copied),
                            count,
                        )
                    };
                    copied += count;
                    block.used += count;
                    if block.used < block.pcm.len() {
                        break;
                    }
                }
                q.pop_front();
            }
        }
        completed().unwrap_or_else(|| {
            (
                ring,
                status,
                copied,
                if copied == 0 {
                    0
                } else {
                    self.rate.load(Ordering::Acquire)
                },
            )
        })
    }
}

unsafe extern "C" fn capture(
    ctx: *mut c_void,
    _: u64,
    pcm: *const f32,
    count: usize,
    concealed: u32,
    birth: *const abi::rptadv_source_birth_v1,
) -> usize {
    if concealed == 0 && !birth.is_null() && count != 0 {
        // This sink is used only by the selected serial Media owner during read_checked.
        let owner = unsafe { &*ctx.cast::<Progress>() };
        owner.admit(
            unsafe { (*birth).born_ns },
            unsafe { std::slice::from_raw_parts(pcm, count) },
            crate::frontend::monotonic_ns,
        );
    }
    count
}
unsafe extern "C" fn digit(_: *mut c_void, _: u32) -> i32 {
    0
}
unsafe extern "C" fn gap(_: *mut c_void, _: u64, count: u32) -> u32 {
    count
}
unsafe extern "C" fn cut(_: *mut c_void) -> i32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_original_ages_from_decoded_availability() {
        let progress = Progress::default();
        let now = crate::frontend::monotonic_ns();
        let sink = progress.sink(8000, now);
        let born = now
            .checked_sub(300_000_000)
            .expect("300 ms configured jitter");
        let birth = abi::rptadv_source_birth_v1 {
            struct_size: size_of::<abi::rptadv_source_birth_v1>() as u32,
            abi_version: 1,
            host_clock_epoch: 1,
            born_ns: born,
        };
        let samples = [0.4, 0.2];
        unsafe { capture(sink.context, 0, samples.as_ptr(), samples.len(), 0, &birth) };
        let mut out = [0.0];
        assert_eq!(
            unsafe { progress.copy(out.as_mut_ptr(), 1) },
            (0, 0, 1, 8000)
        );
        assert_eq!(out, [0.4]);
        progress
            .frames
            .lock()
            .unwrap()
            .front_mut()
            .unwrap()
            .available = now - PRIVATE_RESIDENCE_NS - 1;
        assert_eq!(unsafe { progress.copy(out.as_mut_ptr(), 1) }, (0, 0, 0, 0));
    }

    #[test]
    fn only_original_sip_frames_replace_ring_and_terminal_cuts_stored_pcm() {
        let progress = Progress::default();
        let now = crate::frontend::monotonic_ns();
        let sink = progress.sink(8000, now);
        let birth = abi::rptadv_source_birth_v1 {
            struct_size: size_of::<abi::rptadv_source_birth_v1>() as u32,
            abi_version: 1,
            host_clock_epoch: 1,
            born_ns: now,
        };
        let mut output = [1.0; 4];
        let pcm = [0.0, 0.0, 0.5, -0.5];
        let take = |out: &mut [f32]| unsafe { progress.copy(out.as_mut_ptr(), out.len()) };
        assert_eq!(take(&mut output), (0, 0, 0, 0));
        progress.observe(true, false, 0);
        unsafe { capture(sink.context, 10, pcm.as_ptr(), pcm.len(), 1, &birth) };
        assert_eq!(take(&mut output), (1, 0, 0, 0));
        unsafe { capture(sink.context, 14, pcm.as_ptr(), pcm.len(), 0, &birth) };
        assert_eq!(take(&mut output[..2]), (0, 0, 2, 8000));
        assert_eq!(&output[..2], &[0.0, 0.0]);
        progress.observe(false, true, 486);
        assert_eq!(take(&mut output), (0, 486, 0, 0));
        progress.observe(false, true, 0);
        assert_eq!(take(&mut output), (0, 486, 0, 0));
    }

    #[test]
    fn provisional_media_respects_bounded_fifo_and_never_waits_for_the_consumer() {
        let progress = Progress::default();
        let now = crate::frontend::monotonic_ns();
        let sink = progress.sink(8000, now);
        let birth = abi::rptadv_source_birth_v1 {
            struct_size: size_of::<abi::rptadv_source_birth_v1>() as u32,
            abi_version: 1,
            host_clock_epoch: 1,
            born_ns: now,
        };
        let pcm = [0.25; 800];
        let record = sink.audio_timed.unwrap();
        progress.observe(true, false, 180);
        assert_eq!(
            unsafe { record(sink.context, 0, pcm.as_ptr(), 800, 0, std::ptr::null()) },
            800
        );
        assert_eq!(
            unsafe { record(sink.context, 0, pcm.as_ptr(), 0, 0, &birth) },
            0
        );
        assert_eq!(
            unsafe { sink.digit.unwrap()(sink.context, u32::from(b'5')) },
            0
        );
        assert_eq!(unsafe { sink.gap.unwrap()(sink.context, 0, 800) }, 800);
        assert_eq!(
            unsafe { sink.source_discontinuity.unwrap()(sink.context) },
            0
        );
        assert_eq!(
            unsafe { progress.copy(std::ptr::null_mut(), 0) },
            (1, 180, 0, 0)
        );

        progress.admit(u64::MAX, &pcm, || now);
        progress.admit(now, &[0.25; MAX_FRAMES + 1], || now);
        progress.admit(now, &pcm, || 0);
        assert!(progress.frames.lock().unwrap().is_empty());
        {
            let held = progress.frames.lock().unwrap();
            progress.admit(now, &pcm, || now);
            let mut out = [0.0];
            assert_eq!(unsafe { progress.copy(out.as_mut_ptr(), 1) }.2, 0);
            assert!(held.is_empty());
        }

        // A partial consumer read frees that space for the next original block.
        // The available frame budget is exactly full, so the older suffix stays first.
        progress.admit(now, &pcm, || now);
        let mut prefix = [0.0; 2];
        assert_eq!(
            unsafe { progress.copy(prefix.as_mut_ptr(), prefix.len()) },
            (0, 180, 2, 8000)
        );
        assert_eq!(prefix, [0.25; 2]);
        progress.admit(now, &[0.5; 802], || now);
        let mut combined = [0.0; 1600];
        assert_eq!(
            unsafe { progress.copy(combined.as_mut_ptr(), combined.len()) },
            (0, 180, 1600, 8000)
        );
        assert_eq!(&combined[..798], &[0.25; 798]);
        assert_eq!(&combined[798..], &[0.5; 802]);

        progress.admit(now, &[1.0; 1600], || now);
        progress.admit(now, &pcm, || now);
        let mut out = [0.0; 2];
        assert_eq!(
            unsafe { progress.copy(out.as_mut_ptr(), 2) },
            (0, 180, 2, 8000)
        );
        assert_eq!(out, [0.25; 2]);
        {
            let mut queue = progress.frames.lock().unwrap();
            assert_eq!(queue.len(), 1);
            let older = queue.front_mut().unwrap();
            older.available = now - PRIVATE_RESIDENCE_NS - 1;
        }
        progress.admit(now, &[0.5; 2], || now);
        assert_eq!(
            unsafe { progress.copy(out.as_mut_ptr(), 2) },
            (0, 180, 2, 8000)
        );
        assert_eq!(out, [0.5; 2]);
        progress.admit(now, &[1.0; 1601], || now);
        progress.observe(false, true, 486);
        progress.admit(now, &pcm, || {
            panic!("terminal media must not sample the clock")
        });
        assert!(progress.frames.lock().unwrap().is_empty());
        assert_eq!(
            unsafe { progress.copy(out.as_mut_ptr(), 2) },
            (0, 486, 0, 0)
        );
    }
}
