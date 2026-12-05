//! Shared bank owner behavior with only the serial transport replaced.
use super::*;

#[derive(Default)]
struct Tty {
    idle: u32,
    output: u32,
    input: u32,
    fail: bool,
    closed: bool,
}

unsafe extern "C" fn service(
    context: *mut abi::rptadv_gpio_serial_device,
    active: u32,
    input: *mut u32,
    output: *mut u32,
) -> i32 {
    // SAFETY: the test supplies a live unique tty and disjoint result words.
    let tty = unsafe { &mut *context.cast::<Tty>() };
    if tty.fail {
        return -1;
    }
    tty.output = active ^ tty.idle;
    unsafe {
        input.write(tty.input);
        output.write(tty.output);
    }
    0
}

unsafe extern "C" fn close(context: *mut abi::rptadv_gpio_serial_device) -> i32 {
    // SAFETY: the test supplies a live unique tty.
    let tty = unsafe { &mut *context.cast::<Tty>() };
    tty.closed = true;
    0
}

fn line(name: &str, direction: Direction) -> Binding {
    (
        SiteEndpoint {
            backend: SiteBackend::Serial,
            device: "/dev/ttyS0".into(),
            channel: name.into(),
        },
        direction,
    )
}

#[test]
fn different_lines_share_one_byte_and_a_failed_write_does_not_replace_confirmed_intent() {
    let output = |name, active_high| {
        line(
            name,
            Direction::Output {
                active_high,
                startup_on: false,
                safe_on: false,
            },
        )
    };
    let rts = output("RTS", false);
    let dtr = output("DTR", true);
    let cts = line("CTS", Direction::Input { active_high: true });
    let layout = Layout::build(&[rts.clone(), dtr.clone(), cts.clone()], u32::MAX).unwrap();
    assert_eq!((layout.outputs, layout.startup, layout.safe), (3, 1, 1));
    let mut tty = Box::new(Tty {
        idle: layout.safe,
        input: 1,
        ..Default::default()
    });
    let mut bank = Bank {
        driver: Driver::Serial(
            abi::rptadv_gpio_serial_api {
                struct_size: size_of::<abi::rptadv_gpio_serial_api>() as u32,
                abi_version: 1,
                capability_name: c"rptadv.serial-modem1".as_ptr(),
                open: None,
                service: None,
                close: Some(close),
                service_outputs: Some(service),
                open_retiring: None,
                quarantine: None,
            },
            std::ptr::from_mut(tty.as_mut()).cast(),
            layout.safe,
        ),
        layout,
        levels: layout.startup,
    };
    bank.perform(&dtr, Some(1.0)).unwrap();
    assert_eq!(tty.output, 3);
    bank.perform(&rts, Some(1.0)).unwrap();
    assert_eq!(tty.output, 2, "writing RTS preserves DTR");
    assert_eq!(
        bank.perform(&cts, None),
        Ok(Outcome::Reading(Sample::Digital(true)))
    );
    assert_eq!(tty.output, 2, "sampling an input preserves both outputs");
    tty.fail = true;
    assert_eq!(bank.perform(&dtr, Some(0.0)), Err(ReadingQuality::Fault));
    tty.fail = false;
    bank.perform(&rts, Some(0.0)).unwrap();
    assert_eq!(
        tty.output, 3,
        "a later successful write still preserves DTR"
    );
    bank.close().unwrap();
    assert_eq!(tty.output, 1);
    assert!(tty.closed);
}

#[test]
fn direct_pin_masks_cannot_turn_an_input_into_an_output() {
    assert_eq!(
        pin(
            &line("CTS", Direction::Input { active_high: true }).0,
            false
        ),
        Ok(1)
    );
    assert_eq!(
        pin(&line("CTS", Direction::Input { active_high: true }).0, true),
        Err(ReadingQuality::Unavailable)
    );
    let pp = SiteEndpoint {
        backend: SiteBackend::Parallel,
        device: "/dev/parport0".into(),
        channel: "10".into(),
    };
    assert_eq!(pin(&pp, false), Ok(0x40));
    assert_eq!(pin(&pp, true), Err(ReadingQuality::Unavailable));
}
