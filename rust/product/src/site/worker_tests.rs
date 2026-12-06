//! Hardware-boundary fixtures keep queueing, lifecycle, and generation fencing real.
use super::*;
use crate::site::{
    equipment_fixture::native_gpio_fixture,
    worker::{DeviceWorker, Outcome},
};
use rpt_advanced_core::{
    config::resources::profiles::devices::EquipmentDevice,
    runtime::{GenerationSettings, GenerationWork, NodeHost, RuntimeGeneration},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) static BLOCK_GPIO: AtomicBool = AtomicBool::new(false);
pub(super) static GPIO_ENTERED: AtomicBool = AtomicBool::new(false);
pub(super) static BLOCK_OPEN: AtomicBool = AtomicBool::new(false);
pub(super) static OPEN_ENTERED: AtomicBool = AtomicBool::new(false);

fn until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "owner did not complete bounded fixture work"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}
struct ReleaseInput;
impl Drop for ReleaseInput {
    fn drop(&mut self) {
        BLOCK_GPIO.store(false, Ordering::Release);
        BLOCK_OPEN.store(false, Ordering::Release);
    }
}
fn generation(id: u64) -> RuntimeGeneration<(), ()> {
    RuntimeGeneration::prepare(
        id,
        GenerationSettings {
            node: "1000".into(),
            device: "fixture".into(),
            receive_maximum: 960,
            transmit_maximum: 960,
            squelch_delay_ms: 0,
            status_snapshot_interval_ms: 50,
        },
        (),
        (),
    )
    .unwrap()
}
fn permit(host: &mut NodeHost<(), ()>) -> GenerationWork {
    host.control().work().unwrap()
}
fn read_result(worker: &mut DeviceWorker) -> crate::site::worker::Reply {
    let mut reply = None;
    until(|| {
        reply = worker.poll();
        reply.is_some()
    });
    reply.unwrap()
}
fn close(worker: &mut DeviceWorker) {
    worker.pause(true);
    until(|| worker.barrier().is_some());
    assert_eq!(worker.barrier(), Some(Ok(())));
    assert!(worker.finish());
    assert!(!worker.stage(Vec::new()));
    assert!(!worker.resume());
}
fn host_cleanup(host: &mut NodeHost<(), ()>, generation: u64) {
    host.control().stop(0).unwrap();
    host.control().mark_detached(generation).unwrap();
    assert!(host.reclaim());
}

#[test]
fn site_worker_slow_device_isolated_and_repeated_polls_bounded() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    *PROBE.lock().unwrap() = Probe::default();
    BLOCK_GPIO.store(true, Ordering::Release);
    GPIO_ENTERED.store(false, Ordering::Release);
    let direction = Direction::Input { active_high: true };
    let mut host = NodeHost::new(generation(1));
    let mut slow = DeviceWorker::start(
        backends(),
        vec![(settings(SiteBackend::Gpiod), direction)],
        Instant::now(),
    )
    .unwrap();
    let mut fast = DeviceWorker::start(
        backends(),
        vec![(settings(SiteBackend::Hwmon), direction)],
        Instant::now(),
    )
    .unwrap();
    let release = ReleaseInput;
    assert_eq!(slow.barrier(), None);
    assert!(!slow.stage(Vec::new()));
    assert!(!slow.commit());
    assert!(!slow.finish());
    assert!(slow.submit(0, None, permit(&mut host)));
    until(|| GPIO_ENTERED.load(Ordering::Acquire));
    for _ in 0..1000 {
        assert!(!slow.submit(0, None, permit(&mut host)));
    }
    assert!(fast.submit(0, None, permit(&mut host)));
    assert_eq!(
        read_result(&mut fast).outcome,
        Ok(Outcome::Reading(Sample::Number(12.5)))
    );
    assert!(slow.poll().is_none());
    drop(release);
    assert_eq!(
        read_result(&mut slow).outcome,
        Ok(Outcome::Reading(Sample::Digital(true)))
    );
    close(&mut slow);
    close(&mut fast);
    host_cleanup(&mut host, 1);
}

#[test]
fn site_worker_fence_cancels_old_queued_writes_before_handoff() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    *PROBE.lock().unwrap() = Probe::default();
    BLOCK_GPIO.store(true, Ordering::Release);
    GPIO_ENTERED.store(false, Ordering::Release);
    let mut host = NodeHost::new(generation(1));
    let mut output = settings(SiteBackend::Gpiod);
    output.channel = "8".into();
    let mut worker = DeviceWorker::start(
        backends(),
        vec![
            (
                settings(SiteBackend::Gpiod),
                Direction::Input { active_high: true },
            ),
            (
                output,
                Direction::Output {
                    active_high: true,
                    startup_on: false,
                    safe_on: false,
                },
            ),
        ],
        Instant::now(),
    )
    .unwrap();
    let release = ReleaseInput;
    assert!(worker.submit(0, None, permit(&mut host)));
    until(|| GPIO_ENTERED.load(Ordering::Acquire));
    assert!(worker.submit(1, Some(1.0), permit(&mut host)));
    worker.pause(false);
    assert!(!worker.submit(1, Some(0.0), permit(&mut host)));
    assert_eq!(worker.barrier(), None); // Physical read is still using the old owner.
    drop(release);
    until(|| worker.barrier().is_some());
    assert!(!worker.stage(Vec::new())); // Undrained replies still own old permits.
    while worker.poll().is_some() {}
    let mut other = settings(SiteBackend::Gpiod);
    other.device = "another-device".into();
    assert!(!worker.stage(vec![(other, Direction::Input { active_high: true })]));
    assert!(PROBE.lock().unwrap().written.is_empty());
    host.control().publish(generation(2), 1).unwrap();
    host.control().mark_detached(1).unwrap();
    assert!(host.reclaim()); // No lifetime-held or undrained old work permit.
    assert!(worker.resume());
    assert!(worker.submit(1, Some(0.0), permit(&mut host)));
    assert_eq!(
        read_result(&mut worker).outcome,
        Ok(Outcome::Submitted { pwm: false })
    );
    assert_eq!(PROBE.lock().unwrap().written.clone(), vec![0.0]);
    close(&mut worker);
    host_cleanup(&mut host, 2);
}

#[test]
fn site_worker_safe_failure_retains_owner_and_unchanged_resume_does_not_reopen() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    *PROBE.lock().unwrap() = Probe::default();
    let mut host = NodeHost::new(generation(1));
    let mut worker = DeviceWorker::start(
        backends(),
        vec![(
            settings(SiteBackend::Gpiod),
            Direction::Output {
                active_high: true,
                startup_on: false,
                safe_on: false,
            },
        )],
        Instant::now(),
    )
    .unwrap();
    assert!(worker.submit(0, Some(1.0), permit(&mut host)));
    assert_eq!(
        read_result(&mut worker).outcome,
        Ok(Outcome::Submitted { pwm: false })
    );
    worker.pause(false);
    until(|| worker.barrier().is_some());
    assert_eq!(PROBE.lock().unwrap().written.clone(), vec![1.0]);
    assert!(worker.resume());
    assert!(worker.submit(0, Some(0.0), permit(&mut host)));
    assert!(read_result(&mut worker).outcome.is_ok());
    assert_eq!(PROBE.lock().unwrap().opened.len(), 1);
    PROBE.lock().unwrap().failure = true;
    worker.pause(true);
    until(|| worker.barrier().is_some());
    assert_eq!(worker.barrier(), Some(Err(ReadingQuality::Fault)));
    assert!(!worker.finish());
    assert_eq!(PROBE.lock().unwrap().closed, 0);
    PROBE.lock().unwrap().failure = false;
    close(&mut worker);
    assert_eq!(PROBE.lock().unwrap().closed, 1);
    assert_eq!(PROBE.lock().unwrap().written.clone(), vec![1.0, 0.0, 0.0]);
    host_cleanup(&mut host, 1);
}

#[test]
fn site_worker_reconfigure_retains_unchanged_output_and_safes_removed_line() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    *PROBE.lock().unwrap() = Probe::default();
    let mut host = NodeHost::new(generation(1));
    let output = (
        settings(SiteBackend::Gpiod),
        Direction::Output {
            active_high: true,
            startup_on: false,
            safe_on: false,
        },
    );
    let mut input = settings(SiteBackend::Gpiod);
    input.channel = "8".into();
    let input = (input, Direction::Input { active_high: true });
    let mut worker = DeviceWorker::start(backends(), vec![output.clone()], Instant::now()).unwrap();
    assert!(worker.submit(0, Some(1.0), permit(&mut host)));
    assert!(read_result(&mut worker).outcome.is_ok());
    worker.pause(false);
    until(|| worker.barrier().is_some());
    assert!(worker.stage(vec![input.clone(), output]));
    until(|| worker.barrier().is_some());
    assert_eq!(worker.barrier(), Some(Ok(())));
    assert!(!worker.resume()); // Prepared bindings must be committed first.
    assert!(worker.commit());
    until(|| worker.barrier().is_some());
    assert!(worker.resume());
    assert!(worker.submit(0, None, permit(&mut host)));
    assert_eq!(
        read_result(&mut worker).outcome,
        Ok(Outcome::Reading(Sample::Digital(true)))
    );
    assert!(worker.submit(1, Some(0.0), permit(&mut host)));
    assert!(read_result(&mut worker).outcome.is_ok());
    assert_eq!(PROBE.lock().unwrap().opened.len(), 2);
    assert_eq!(PROBE.lock().unwrap().written.clone(), [1.0, 0.0]);
    assert_eq!(PROBE.lock().unwrap().closed, 0);
    worker.pause(false);
    until(|| worker.barrier().is_some());
    PROBE.lock().unwrap().failure = true;
    assert!(worker.stage(vec![input.clone()]));
    until(|| worker.barrier().is_some());
    assert_eq!(worker.barrier(), Some(Err(ReadingQuality::Fault)));
    assert!(!worker.commit());
    assert_eq!(PROBE.lock().unwrap().closed, 0);
    PROBE.lock().unwrap().failure = false;
    assert!(worker.stage(vec![input]));
    until(|| worker.barrier().is_some());
    assert_eq!(worker.barrier(), Some(Ok(())));
    assert!(worker.commit());
    until(|| worker.barrier().is_some());
    assert_eq!(PROBE.lock().unwrap().closed, 1);
    assert_eq!(PROBE.lock().unwrap().written.clone(), [1.0, 0.0, 0.0]);
    close(&mut worker);
    assert_eq!(PROBE.lock().unwrap().closed, 2);
    host_cleanup(&mut host, 1);
}

#[test]
fn site_worker_pause_cannot_lose_an_already_committed_queue_handoff() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    *PROBE.lock().unwrap() = Probe::default();
    let mut host = NodeHost::new(generation(1));
    let output = (
        settings(SiteBackend::Gpiod),
        Direction::Output {
            active_high: true,
            startup_on: false,
            safe_on: false,
        },
    );
    let mut input = settings(SiteBackend::Gpiod);
    input.channel = "8".into();
    let input = (input, Direction::Input { active_high: true });
    let mut worker = DeviceWorker::start(backends(), vec![output.clone()], Instant::now()).unwrap();
    for _ in 0..20 {
        worker.pause(false);
        until(|| worker.barrier().is_some());
        assert!(worker.stage(vec![input.clone(), output.clone()]));
        until(|| worker.barrier().is_some());
        assert!(worker.commit());
        worker.pause(false); // Cancellation may race the device's INSTALL observation.
        until(|| worker.barrier().is_some());
        assert!(worker.resume());
        assert!(worker.submit(0, None, permit(&mut host)));
        assert_eq!(
            read_result(&mut worker).outcome,
            Ok(Outcome::Reading(Sample::Digital(true)))
        );
    }
    close(&mut worker);
    host_cleanup(&mut host, 1);
}

#[test]
fn site_worker_safe_metadata_install_precedes_pause_and_latches_provider_failure() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for failure in [false, true] {
        *PROBE.lock().unwrap() = Probe::default();
        let mut host = NodeHost::new(generation(1));
        let endpoint = settings(SiteBackend::Gpiod);
        let mut worker = DeviceWorker::start(
            backends(),
            vec![(
                endpoint.clone(),
                Direction::Output {
                    active_high: true,
                    startup_on: false,
                    safe_on: false,
                },
            )],
            Instant::now(),
        )
        .unwrap();
        assert!(worker.submit(0, Some(1.0), permit(&mut host)));
        assert!(read_result(&mut worker).outcome.is_ok());
        worker.pause(false);
        until(|| worker.barrier().is_some());
        assert!(worker.stage(vec![(
            endpoint,
            Direction::Output {
                active_high: true,
                startup_on: false,
                safe_on: true
            },
        )]));
        until(|| worker.barrier().is_some());
        assert_eq!(PROBE.lock().unwrap().written, [1.0]);
        PROBE.lock().unwrap().fail_metadata = failure;
        assert!(worker.commit());
        worker.pause(true);
        until(|| worker.barrier().is_some());
        if failure {
            assert_eq!(worker.barrier(), Some(Err(ReadingQuality::Fault)));
            assert!(!worker.resume());
            assert!(!worker.finish());
            worker.pause(false);
            until(|| worker.barrier().is_some());
            assert_eq!(worker.barrier(), Some(Err(ReadingQuality::Fault)));
            assert_eq!(PROBE.lock().unwrap().closed, 0);
        } else {
            assert_eq!(worker.barrier(), Some(Ok(())));
            assert_eq!(PROBE.lock().unwrap().written, [1.0, 1.0]);
            assert_eq!(PROBE.lock().unwrap().safety, [1.0]);
            assert!(worker.finish());
        }
        drop(worker);
        host_cleanup(&mut host, 1);
    }
}

#[test]
fn site_worker_stale_permit_cannot_apply_observation_or_dispatch_queued_write() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    *PROBE.lock().unwrap() = Probe::default();
    BLOCK_GPIO.store(true, Ordering::Release);
    GPIO_ENTERED.store(false, Ordering::Release);
    let mut host = NodeHost::new(generation(1));
    let mut output = settings(SiteBackend::Gpiod);
    output.channel = "8".into();
    let mut worker = DeviceWorker::start(
        backends(),
        vec![
            (
                settings(SiteBackend::Gpiod),
                Direction::Input { active_high: true },
            ),
            (
                output,
                Direction::Output {
                    active_high: true,
                    startup_on: false,
                    safe_on: false,
                },
            ),
        ],
        Instant::now(),
    )
    .unwrap();
    let release = ReleaseInput;
    let stale = permit(&mut host);
    assert!(worker.submit(0, None, permit(&mut host)));
    until(|| GPIO_ENTERED.load(Ordering::Acquire));
    assert!(worker.submit(1, Some(1.0), permit(&mut host)));
    host.control().publish(generation(2), 1).unwrap();
    drop(release);
    for _ in 0..2 {
        let reply = read_result(&mut worker);
        assert!(!reply.work.is_current());
        assert_eq!(reply.outcome, Err(ReadingQuality::Unavailable));
    }
    assert_eq!(PROBE.lock().unwrap().opened.len(), 1);
    assert!(PROBE.lock().unwrap().written.is_empty());
    assert!(!worker.submit(0, None, stale));
    host.control().mark_detached(1).unwrap();
    assert!(host.reclaim());
    close(&mut worker);
    host_cleanup(&mut host, 2);
}

#[test]
fn site_worker_rejects_mixed_owners_and_removes_unopened_endpoints() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    *PROBE.lock().unwrap() = Probe::default();
    let direction = Direction::Input { active_high: true };
    let input = (settings(SiteBackend::Gpiod), direction);
    assert!(matches!(
        DeviceWorker::start(backends(), Vec::new(), Instant::now()),
        Err(ReadingQuality::Unavailable)
    ));
    for mut other in [settings(SiteBackend::Hwmon), settings(SiteBackend::Gpiod)] {
        other.device = "other-device".into();
        assert!(matches!(
            DeviceWorker::start(
                backends(),
                vec![input.clone(), (other, direction)],
                Instant::now()
            ),
            Err(ReadingQuality::Fault)
        ));
    }
    let mut worker = DeviceWorker::start(backends(), vec![input], Instant::now()).unwrap();
    worker.pause(false);
    until(|| worker.barrier().is_some());
    assert!(worker.stage(Vec::new()));
    until(|| worker.barrier().is_some());
    assert!(worker.commit());
    until(|| worker.barrier().is_some());
    close(&mut worker);
    let mut host = NodeHost::new(generation(1));
    assert!(!worker.submit(0, None, permit(&mut host)));
    host_cleanup(&mut host, 1);
    let probe = PROBE.lock().unwrap();
    assert!(probe.opened.is_empty());
    assert!(probe.written.is_empty());
    assert_eq!(probe.closed, 0);
}

#[test]
fn site_worker_revalidates_generation_after_slow_open_before_reading() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    *PROBE.lock().unwrap() = Probe::default();
    GPIO_ENTERED.store(false, Ordering::Release);
    OPEN_ENTERED.store(false, Ordering::Release);
    BLOCK_OPEN.store(true, Ordering::Release);
    let mut host = NodeHost::new(generation(1));
    let mut worker = DeviceWorker::start(
        backends(),
        vec![(
            settings(SiteBackend::Gpiod),
            Direction::Input { active_high: true },
        )],
        Instant::now(),
    )
    .unwrap();
    let release = ReleaseInput;
    assert!(worker.submit(0, None, permit(&mut host)));
    until(|| OPEN_ENTERED.load(Ordering::Acquire));
    host.control().publish(generation(2), 1).unwrap();
    drop(release);
    assert_eq!(
        read_result(&mut worker).outcome,
        Err(ReadingQuality::Unavailable)
    );
    assert!(!GPIO_ENTERED.load(Ordering::Acquire));
    assert_eq!(PROBE.lock().unwrap().opened.len(), 1);
    host.control().mark_detached(1).unwrap();
    assert!(host.reclaim());
    close(&mut worker);
    host_cleanup(&mut host, 2);
}

#[test]
fn direct_device_worker_reopens_the_bank_after_a_failed_wiring_change() {
    let (_cleanup, backends) = native_gpio_fixture("worker-handoff");
    let mut host = NodeHost::new(generation(1));
    let input = (
        SiteEndpoint {
            backend: SiteBackend::Cm119,
            device: "3-1".into(),
            channel: "1".into(),
        },
        Direction::Input { active_high: false },
    );
    let mut worker =
        DeviceWorker::start(Arc::new(backends), vec![input.clone()], Instant::now()).unwrap();
    assert!(worker.direct());
    for _ in 0..2 {
        assert!(worker.submit(0, None, permit(&mut host)));
        assert_eq!(
            read_result(&mut worker).outcome,
            Ok(Outcome::Reading(Sample::Digital(true)))
        );
    }

    let incompatible = EquipmentDevice::SoundChipGpio {
        wiring_profile: Some("nhrc".into()),
        clip_led_pin: None,
    };
    for (options, expected) in [
        (Some(incompatible), Err(ReadingQuality::Unavailable)),
        (None, Ok(Outcome::Reading(Sample::Digital(true)))),
    ] {
        worker.pause(false);
        until(|| worker.barrier().is_some());
        assert_eq!(worker.barrier(), Some(Ok(())));
        assert!(worker.stage_configured(vec![input.clone()], options));
        until(|| worker.barrier().is_some());
        assert!(worker.commit());
        until(|| worker.barrier().is_some());
        assert!(worker.resume());
        assert!(worker.submit(0, None, permit(&mut host)));
        assert_eq!(read_result(&mut worker).outcome, expected);
    }
    close(&mut worker);
    host_cleanup(&mut host, 1);
}

#[test]
fn direct_device_worker_rejects_stale_work_and_reopens_only_for_changed_bindings() {
    use std::sync::atomic::AtomicUsize;

    type Open = unsafe extern "C" fn(
        *const abi::rptadv_gpio_device_config,
        *mut *mut abi::rptadv_gpio_device,
    ) -> i32;
    static ORIGINAL: Mutex<Option<Open>> = Mutex::new(None);
    static OPEN_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn held_open(
        config: *const abi::rptadv_gpio_device_config,
        device: *mut *mut abi::rptadv_gpio_device,
    ) -> i32 {
        OPEN_COUNT.fetch_add(1, Ordering::AcqRel);
        while BLOCK_OPEN.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let open = ORIGINAL.lock().unwrap().unwrap();
        // SAFETY: the worker supplies valid arguments and still owns the fixture library.
        unsafe { open(config, device) }
    }

    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let (_cleanup, mut backends) = native_gpio_fixture("worker-generation");
    let table = &mut backends.gpio.as_mut().unwrap().table;
    *ORIGINAL.lock().unwrap() = table.device_open_without_ptt.replace(held_open);
    OPEN_COUNT.store(0, Ordering::Release);
    let bindings: Vec<_> = ["1", "2"]
        .into_iter()
        .map(|channel| {
            (
                crate::site::equipment_fixture::endpoint(SiteBackend::Cm119, "3-1", channel),
                Direction::Input { active_high: false },
            )
        })
        .collect();
    let mut host = NodeHost::new(generation(1));
    let mut worker =
        DeviceWorker::start(Arc::new(backends), bindings.clone(), Instant::now()).unwrap();
    let release = ReleaseInput;
    BLOCK_OPEN.store(true, Ordering::Release);
    assert!(worker.submit(0, None, permit(&mut host)));
    until(|| OPEN_COUNT.load(Ordering::Acquire) == 1);
    assert!(worker.submit(1, None, permit(&mut host)));
    host.control().publish(generation(2), 1).unwrap();
    drop(release);
    for index in 0..2 {
        let reply = read_result(&mut worker);
        assert_eq!(reply.index, index);
        assert!(!reply.work.is_current());
        assert_eq!(reply.outcome, Err(ReadingQuality::Unavailable));
    }
    host.control().mark_detached(1).unwrap();
    assert!(host.reclaim());

    let mut changed = bindings.clone();
    changed[0].1 = Direction::Input { active_high: true };
    for (bindings, open_count, expected) in [(bindings, 1, true), (changed, 2, false)] {
        worker.pause(false);
        until(|| worker.barrier().is_some());
        assert!(worker.stage(bindings));
        until(|| worker.barrier().is_some());
        assert!(worker.commit());
        until(|| worker.barrier().is_some());
        assert!(worker.resume());
        assert!(worker.submit(0, None, permit(&mut host)));
        assert_eq!(
            read_result(&mut worker).outcome,
            Ok(Outcome::Reading(Sample::Digital(expected)))
        );
        assert_eq!(OPEN_COUNT.load(Ordering::Acquire), open_count);
    }
    close(&mut worker);
    *ORIGINAL.lock().unwrap() = None;
    host_cleanup(&mut host, 2);
}
