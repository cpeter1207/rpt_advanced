//! Finite media EOF comes from the producer and its real budget, not temporary emptiness.
use super::*;
use crate::link::ring::{InboundPolicy, InboundRing};

#[test]
fn finite_stream_budget_and_stall() {
    let (producer, ring) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let progress = Arc::new(SegmentProgress::default());
    let mut consumer = SegmentConsumer {
        ring,
        progress: Arc::clone(&progress),
        consumed: 0,
        read_failed: false,
    };
    assert!(!consumer.finished(false));
    assert_eq!(consumer.render_sample().unwrap(), None);
    progress.budget.store(1, Ordering::Release);
    progress.undrainable.store(true, Ordering::Release);
    assert!(consumer.render_sample().is_err());
    assert!(!consumer.finished(true));
    consumer.consumed = 1;
    assert!(consumer.finished(true));
    drop(producer);
    assert!(consumer.finished(false));
}

#[test]
fn finite_writer_publishes_only_real_duration_and_drains_source_rate_padding() {
    let (producer, ring) = InboundRing::open(22050, InboundPolicy::Media).unwrap();
    let progress = Arc::new(SegmentProgress::default());
    let mut writer = FiniteWriter::new(producer, Arc::clone(&progress), 22050).unwrap();
    let delay = writer.delay();
    writer.write(&[0.25; 441], &|| false).unwrap();
    writer.finish(&|| false).unwrap();
    let mut consumer = SegmentConsumer {
        ring,
        progress,
        consumed: 0,
        read_failed: false,
    };
    let mut count = 0;
    while !consumer.finished(false) {
        assert!(consumer.render_sample().unwrap().is_some());
        count += 1;
        assert!(count < 2000);
    }
    assert_eq!(count, delay + 960);
}

#[test]
fn cancelled_tail_preserves_real_duration_and_marks_the_unfinished_drain() {
    let (producer, _ring) = InboundRing::open(22050, InboundPolicy::Media).unwrap();
    let progress = Arc::new(SegmentProgress::default());
    let mut writer = FiniteWriter::new(producer, Arc::clone(&progress), 22050).unwrap();
    let delay = writer.delay();
    writer.write(&[0.25; 441], &|| false).unwrap();

    assert_eq!(writer.finish(&|| true), Err(MediaError::Cancelled));
    assert_eq!(progress.budget.load(Ordering::Acquire), delay + 960);
    assert!(progress.undrainable.load(Ordering::Acquire));
}

#[test]
fn finite_speech_tail_resumes_when_station_playout_frees_the_full_ring() {
    use std::{cell::Cell, sync::mpsc, time::Instant};

    let (producer, ring) = InboundRing::open(22_050, InboundPolicy::Media).unwrap();
    let progress = Arc::new(SegmentProgress::default());
    let mut writer = FiniteWriter::new(producer, Arc::clone(&progress), 22_050).unwrap();
    assert_eq!(writer.offer(&[0.25; 4096]), Ok(4096));
    let last = writer.offer(&[-0.375; 4096]).unwrap();
    assert!(last > 2048);
    assert_eq!(writer.offer(&[-0.375]), Ok(0));
    let expected = writer.delay() + ((4096 + last as u64) * 48_000).div_ceil(22_050);
    let mut consumer = SegmentConsumer {
        ring,
        progress,
        consumed: 0,
        read_failed: false,
    };

    // The second cancellation check witnesses the first tail offer returning no credit.
    // Hold the real consumer until that happens, then allow normal playout to resume.
    let (retry, waiting) = mpsc::channel();
    let finishing = thread::spawn(move || {
        let attempts = Cell::new(0);
        let deadline = Instant::now() + Duration::from_secs(10);
        writer.finish(&|| {
            let attempt = attempts.get();
            attempts.set(attempt + 1);
            if attempt == 1 {
                let _ = retry.send(());
            }
            Instant::now() >= deadline
        })
    });
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!consumer.finished(false));
    let mut samples = Vec::new();
    for _ in 0..4096 {
        samples.push(consumer.render_sample().unwrap().unwrap());
    }
    assert_eq!(finishing.join().unwrap(), Ok(()));
    while (samples.len() as u64) < expected {
        samples.push(consumer.render_sample().unwrap().unwrap());
    }

    assert!((samples[2048] - 0.25).abs() < 0.01);
    assert!((samples[samples.len() - 512] + 0.375).abs() < 0.01);
    assert!(consumer.finished(false));
    assert_eq!(consumer.render_sample().unwrap(), None);
}
