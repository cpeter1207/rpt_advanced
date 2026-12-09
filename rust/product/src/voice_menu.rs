//! Keypad state for one generation-bound RF receiver or private telephone call.
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};
use zeroize::Zeroizing;

/// A cancellable private-media receipt. Successful completion is distinct from dropping the stream.
#[derive(Clone, Default)]
pub(crate) struct Receipt(Arc<AtomicU8>);
impl Receipt {
    pub(crate) fn cancel(&self) {
        let _ = self
            .0
            .compare_exchange(0, 2, Ordering::Release, Ordering::Relaxed);
    }
    pub(crate) fn complete(&self) {
        let _ = self
            .0
            .compare_exchange(0, 1, Ordering::Release, Ordering::Relaxed);
    }
    pub(crate) fn pending(&self) -> bool {
        self.0.load(Ordering::Acquire) == 0
    }
    pub(crate) fn played(&self) -> bool {
        self.0.load(Ordering::Acquire) == 1
    }
}

const MAX_SYMBOLS: usize = 63;

#[derive(Default)]
pub(super) struct Digits {
    symbols: Zeroizing<String>,
    deadline: Option<u64>,
    overflowed: bool,
}
impl Digits {
    pub(super) fn symbols(&self) -> &str {
        &self.symbols
    }

    pub(super) fn digit(&mut self, symbol: char, now: u64, inactivity: u64) {
        if self.overflowed || !rpt_advanced_core::link::valid_digit(symbol) {
            return;
        }
        if self.symbols.len() == MAX_SYMBOLS {
            self.reset();
            self.overflowed = true;
        } else {
            if self.symbols.capacity() == 0 {
                self.symbols.reserve_exact(MAX_SYMBOLS);
            }
            self.symbols.push(symbol);
        }
        self.deadline = Some(now.saturating_add(inactivity));
    }

    pub(super) fn finish(&mut self) -> Option<Zeroizing<String>> {
        self.deadline = None;
        let symbols = std::mem::take(&mut self.symbols);
        (!std::mem::take(&mut self.overflowed) && !symbols.is_empty()).then_some(symbols)
    }

    pub(super) fn expired(&self, now: u64) -> bool {
        self.deadline.is_some_and(|deadline| deadline <= now)
    }

    pub(super) fn reset(&mut self) {
        let _ = self.finish();
    }
}

/// The local transmit owner drives this cancellable stream without accepting any new input.
pub(super) struct Tracked {
    inner: Box<dyn rpt_advanced_core::audio::PcmStreamReader>,
    receipt: Receipt,
    has_audio: bool,
}
impl Tracked {
    pub(super) fn new(
        inner: Box<dyn rpt_advanced_core::audio::PcmStreamReader>,
        receipt: Receipt,
    ) -> Self {
        Self {
            inner,
            receipt,
            has_audio: false,
        }
    }
}
use rpt_advanced_core::audio::{MorseSwitch, PcmRead, PcmStreamReader};
impl PcmStreamReader for Tracked {
    fn start(&mut self) {
        self.inner.start();
    }
    fn render(&mut self, output: &mut [f32]) -> PcmRead {
        if !self.receipt.pending() {
            return PcmRead::Finished;
        }
        let result = self.inner.render(output);
        if !self.receipt.pending() {
            output.fill(0.0);
            return PcmRead::Finished;
        }
        self.has_audio |= matches!(result, PcmRead::Samples(1..) | PcmRead::FinalSamples(1..));
        if matches!(result, PcmRead::Finished | PcmRead::FinalSamples(_)) && self.has_audio {
            self.receipt.complete();
        }
        result
    }
    fn select_morse_fallback(&mut self) -> MorseSwitch {
        self.inner.select_morse_fallback()
    }
    fn cancel(&mut self) {
        self.receipt.cancel();
        self.inner.cancel();
    }
}
impl Drop for Tracked {
    fn drop(&mut self) {
        if self.receipt.pending() {
            self.receipt.cancel();
        }
    }
}

pub(super) struct Clip(pub(super) std::vec::IntoIter<f32>);
impl PcmStreamReader for Clip {
    fn render(&mut self, output: &mut [f32]) -> PcmRead {
        let count = output.len().min(self.0.len());
        if count == 0 {
            return PcmRead::Finished;
        }
        for (sample, value) in output.iter_mut().zip(self.0.by_ref().take(count)) {
            *sample = value;
        }
        if self.0.len() == 0 {
            PcmRead::FinalSamples(count)
        } else {
            PcmRead::Samples(count)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_digits_are_bounded_and_retired_exactly_once() {
        let mut digits = Digits::default();
        digits.digit('0', 5, 100);
        digits.digit('1', 10, 100);
        digits.digit('Z', 11, 100);
        assert_eq!(digits.symbols(), "01");
        assert!(!digits.expired(109));
        assert!(digits.expired(110));
        assert_eq!(digits.finish().as_deref().map(String::as_str), Some("01"));
        assert!(digits.finish().is_none());

        for _ in 0..MAX_SYMBOLS + 1 {
            digits.digit('7', 10, 100);
        }
        digits.digit('8', 11, 100);
        assert!(digits.expired(110));
        assert!(digits.finish().is_none());
        digits.digit('1', 10, 100);
        assert_eq!(digits.finish().as_deref().map(String::as_str), Some("1"));
    }

    #[test]
    fn recording_completion_requires_the_final_pcm_frame() {
        let receipt = Receipt::default();
        let clip = Clip(vec![0.25, 0.5].into_iter());
        let mut stream = Tracked::new(Box::new(clip), receipt.clone());
        let mut output = [0.0];

        assert_eq!(stream.render(&mut output), PcmRead::Samples(1));
        assert_eq!(output, [0.25]);
        assert!(receipt.pending());
        assert_eq!(stream.select_morse_fallback(), MorseSwitch::Unavailable);
        assert_eq!(stream.render(&mut output), PcmRead::FinalSamples(1));
        assert_eq!(output, [0.5]);
        assert!(receipt.played());
        stream.cancel();
        assert!(receipt.played());
        assert_eq!(stream.render(&mut output), PcmRead::Finished);

        let empty_receipt = Receipt::default();
        let mut drained = Tracked::new(
            Box::new(Clip(Vec::new().into_iter())),
            empty_receipt.clone(),
        );
        assert_eq!(drained.render(&mut output), PcmRead::Finished);
        assert!(empty_receipt.pending());
        drop(drained);
        assert!(!empty_receipt.pending() && !empty_receipt.played());
    }

    #[test]
    fn cancellation_during_render_discards_the_pcm_just_produced() {
        struct Interrupted(Receipt);

        impl PcmStreamReader for Interrupted {
            fn render(&mut self, output: &mut [f32]) -> PcmRead {
                output.fill(0.5);
                self.0.cancel();
                PcmRead::FinalSamples(output.len())
            }
        }

        let receipt = Receipt::default();
        let source = Box::new(Interrupted(receipt.clone()));
        let mut stream = Tracked::new(source, receipt.clone());
        let mut output = [1.0; 4];
        assert_eq!(stream.render(&mut output), PcmRead::Finished);
        assert_eq!(output, [0.0; 4]);
        assert!(!receipt.pending());
        assert!(!receipt.played());
    }

    #[test]
    fn exact_media_cancellation_can_never_mark_played_later() {
        let receipt = Receipt::default();
        let playback = receipt.clone();
        assert!(receipt.pending());
        receipt.cancel();
        playback.complete();
        assert!(!playback.played());
        assert!(!receipt.pending());
        let complete = Receipt::default();
        complete.complete();
        complete.cancel();
        assert!(
            complete.played(),
            "later keypad activity cannot undo a completed playback"
        );
    }
}
