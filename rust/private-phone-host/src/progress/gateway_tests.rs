use super::*;
use crate::gateway_pcm::{
    now_ns,
    tests::{pair, turn},
};

fn traced() -> Progress {
    Progress {
        trace: Some(Trace::default()),
        ..Progress::default()
    }
}

#[test]
fn forwarded_progress_retains_the_original_window_with_or_without_tracing() {
    let (mut local, mut input, mut remote, mut output) = pair();
    let origin = now_ns();
    let deadline = origin + PRIVATE_RESIDENCE_NS;
    assert!(output.publish(origin, 0, deadline, &[0.0]));
    assert!(output.publish(origin, 1, deadline, &[0.25]));
    turn(&mut local, &mut remote);
    let plain = Progress::default();
    let witnessed = traced();
    let quiet = input.receive(origin).unwrap().unwrap();
    witnessed.forwarded(origin - 1, &quiet);
    witnessed.forwarded(deadline, &quiet);
    assert!(witnessed.frames.lock().unwrap().is_empty());
    let audible = input.receive(origin).unwrap().unwrap();
    for progress in [&plain, &witnessed] {
        progress.forwarded(deadline - 1, &audible);
        progress.gateway_read_error();
        let held = progress.frames.lock().unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].available, origin);
        assert_eq!(&*held[0].pcm, &[0.25]);
    }
    let trace = witnessed.trace.unwrap();
    assert_eq!(trace.received.load(Ordering::Relaxed), 3);
    assert_eq!(trace.bad_age.load(Ordering::Relaxed), 2);
    assert_eq!(trace.audible.load(Ordering::Relaxed), 1);
    assert_eq!(trace.read_errors.load(Ordering::Relaxed), 1);
}

#[test]
fn progress_diagnostics_preserve_nonblocking_eviction_and_expiry() {
    // The trace prints only the first four summaries. Subsequent calls must
    // still account for exactly the frames the callback actually lost.
    for _ in 0..5 {
        let progress = traced();
        let now = now_ns();
        progress.sink(8000, now);
        let held = progress.frames.lock().unwrap();
        progress.admit(now, &[1.0], || now);
        assert!(held.is_empty());
        drop(held);
        progress.admit(now, &[0.25; 1600], || now);
        progress.admit(now, &[0.5], || now);
        progress.frames.lock().unwrap()[0].available = now - PRIVATE_RESIDENCE_NS - 1;
        let mut pcm = [1.0];
        // SAFETY: one writable frame, disjoint from every retained block.
        assert_eq!(unsafe { progress.copy(pcm.as_mut_ptr(), 1) }, (0, 0, 0, 0));
        assert_eq!(pcm, [1.0]);
        assert!(progress.frames.lock().unwrap().is_empty());
        let trace = progress.trace.unwrap();
        assert_eq!(trace.queue_lock_drops.load(Ordering::Relaxed), 1);
        assert_eq!(trace.queued_frames.load(Ordering::Relaxed), 1601);
        assert_eq!(trace.evicted_frames.load(Ordering::Relaxed), 1600);
        assert_eq!(trace.expired_frames.load(Ordering::Relaxed), 1);
    }
}
