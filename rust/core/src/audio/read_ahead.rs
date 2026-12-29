//! Bounded producer reads for the sample-clocked station mixer.

use super::{PcmRead, PcmStreamReader};

const PERIOD: usize = crate::NATIVE_SAMPLE_RATE_HZ as usize / 50;

/// Prepared with its playback owner. A preemption may suspend one item and
/// start another in the same callback, so the unread prefix belongs to the item.
pub(super) struct ReadAhead {
    pcm: Box<[f32; PERIOD]>,
    pending: std::ops::Range<usize>,
    terminal: bool,
}

impl ReadAhead {
    pub(super) fn new() -> Self {
        Self {
            pcm: Box::new([0.0; PERIOD]),
            pending: 0..0,
            terminal: false,
        }
    }

    pub(super) fn clear(&mut self) {
        self.pending = 0..0;
        self.terminal = false;
    }

    /// Called with a nonempty destination. A short positive read is consumed
    /// before requesting the remaining callback span. Never spin on Pending.
    pub(super) fn read(
        &mut self,
        stream: &mut dyn PcmStreamReader,
        output: &mut [f32],
        remaining: usize,
    ) -> PcmRead {
        if self.pending.is_empty() {
            if remaining <= output.len() {
                return stream.render(output);
            }
            let limit = remaining.min(PERIOD);
            let read = stream.render(&mut self.pcm[..limit]);
            let count = match read {
                PcmRead::Samples(n) | PcmRead::FinalSamples(n) => n.min(limit),
                other => return other,
            };
            self.pending = 0..count;
            self.terminal = matches!(read, PcmRead::FinalSamples(_));
        }
        let count = output.len().min(self.pending.len());
        let start = self.pending.start;
        self.pending.start += count;
        output[..count].copy_from_slice(&self.pcm[start..self.pending.start]);
        // Release the generation on the final audible sample, never on prefetch.
        if self.terminal && self.pending.is_empty() {
            PcmRead::FinalSamples(count)
        } else {
            PcmRead::Samples(count)
        }
    }
}
