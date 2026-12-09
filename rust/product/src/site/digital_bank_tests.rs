//! Shared bank owner behavior with only the serial transport replaced.
use super::super::equipment_fixture::native_gpio_fixture;
use super::*;

#[derive(Default)]
struct Tty {
    idle: u32,
    output: u32,
    input: u32,
    fail: bool,
    wrong_output: bool,
    fail_close: bool,
    closed: bool,
    quarantined: bool,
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
        output.write(tty.output ^ u32::from(tty.wrong_output));
    }
    0
}

unsafe extern "C" fn close(context: *mut abi::rptadv_gpio_serial_device) -> i32 {
    // SAFETY: the test supplies a live unique tty.
    let tty = unsafe { &mut *context.cast::<Tty>() };
    if tty.fail_close {
        return -1;
    }
    tty.closed = true;
    0
}

unsafe extern "C" fn quarantine(context: *mut abi::rptadv_gpio_serial_device) {
    // SAFETY: the test retains the tty while the bank reports failed close ownership.
    unsafe { (*context.cast::<Tty>()).quarantined = true };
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

fn tty_bank(tty: &mut Tty, layout: Layout) -> Bank {
    Bank {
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
                quarantine: Some(quarantine),
            },
            std::ptr::from_mut(tty).cast(),
            layout.safe,
        ),
        layout,
        levels: layout.startup,
    }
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
    let mut bank = tty_bank(&mut tty, layout);
    bank.perform(&dtr, Some(1.0)).unwrap();
    assert_eq!(tty.output, 3);
    bank.perform(&rts, Some(1.0)).unwrap();
    assert_eq!(tty.output, 2, "writing RTS preserves DTR");
    assert_eq!(
        bank.perform(&cts, None),
        Ok(Outcome::Reading(Sample::Digital(true)))
    );
    assert_eq!(tty.output, 2, "sampling an input preserves both outputs");
    assert_eq!(
        bank.perform(&cts, Some(0.0)),
        Err(ReadingQuality::Unavailable)
    );
    assert_eq!(
        bank.perform(&dtr, Some(f64::NAN)),
        Err(ReadingQuality::Unavailable)
    );
    tty.wrong_output = true;
    assert_eq!(bank.perform(&dtr, Some(0.0)), Err(ReadingQuality::Fault));
    assert_eq!(bank.levels, 2);
    tty.wrong_output = false;
    tty.fail = true;
    assert_eq!(bank.perform(&dtr, Some(0.0)), Err(ReadingQuality::Fault));
    assert_eq!(bank.close(), Err(ReadingQuality::Fault));
    tty.fail = false;
    bank.perform(&rts, Some(0.0)).unwrap();
    assert_eq!(
        tty.output, 3,
        "a later successful write still preserves DTR"
    );
    tty.fail_close = true;
    assert_eq!(bank.close(), Err(ReadingQuality::Fault));
    assert_eq!(tty.output, 1);
    assert!(!tty.closed);
    tty.fail_close = false;
    bank.close().unwrap();
    drop(bank);
    assert!(tty.closed);
    assert!(!tty.quarantined);

    tty.closed = false;
    drop(tty_bank(&mut tty, layout));
    assert!(tty.closed);
    assert!(!tty.quarantined);

    tty.fail_close = true;
    drop(tty_bank(&mut tty, layout));
    assert!(tty.quarantined);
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

#[test]
fn bank_layout_rejects_pin_aliases_and_exposes_only_supported_lines() {
    let line = |backend, channel: &str, direction| {
        (
            SiteEndpoint {
                backend,
                device: "fixture".into(),
                channel: channel.into(),
            },
            direction,
        )
    };
    let output = Direction::Output {
        active_high: true,
        startup_on: true,
        safe_on: false,
    };
    let input = Direction::Input { active_high: true };
    let one = line(SiteBackend::Cm119, "1", output);
    let duplicate = line(SiteBackend::Cm119, "01", output);
    let crossed = line(SiteBackend::Cm119, "1", input);
    let unsupported = line(SiteBackend::Cm119, "3", output);
    let valid = Layout::build(std::slice::from_ref(&one), 1).unwrap();
    assert_eq!((valid.outputs, valid.startup, valid.safe), (1, 1, 0));
    assert!(matches!(
        Layout::build(&[one.clone(), duplicate], 1),
        Err(ReadingQuality::Fault)
    ));
    assert!(matches!(
        Layout::build(&[one, crossed], 1),
        Err(ReadingQuality::Fault)
    ));
    assert!(matches!(
        Layout::build(&[unsupported], 1),
        Err(ReadingQuality::Unavailable)
    ));
    assert!(matches!(
        Bank::open(&SiteBackends::default(), &[], None),
        Err(ReadingQuality::Unavailable)
    ));
}

#[test]
fn direct_banks_apply_wiring_and_safe_levels_through_the_native_fixture() {
    let (_cleanup, backends) = native_gpio_fixture("layout");
    let output = |backend, device: &str, channel: &str| {
        (
            SiteEndpoint {
                backend,
                device: device.into(),
                channel: channel.into(),
            },
            Direction::Output {
                active_high: true,
                startup_on: false,
                safe_on: true,
            },
        )
    };
    let sound = output(SiteBackend::Cm119, "3-1", "1");
    for profile in ["nhrc", "unrecognized-interface"] {
        let incompatible = EquipmentDevice::SoundChipGpio {
            wiring_profile: Some(profile.to_owned()),
            clip_led_pin: None,
        };
        assert!(matches!(
            Bank::open(&backends, std::slice::from_ref(&sound), Some(&incompatible)),
            Err(ReadingQuality::Unavailable)
        ));
    }
    let separate_gpio = output(SiteBackend::Gpiod, "/dev/gpiochip0", "1");
    assert!(matches!(
        Bank::open(&backends, &[separate_gpio], None),
        Err(ReadingQuality::Unavailable)
    ));
    let raw = output(SiteBackend::Parallel, "/dev/port", "2");
    assert!(matches!(
        Bank::open(&backends, std::slice::from_ref(&raw), None),
        Err(ReadingQuality::Unavailable)
    ));
    let raw_options = EquipmentDevice::Parallel {
        base_address: Some(888),
    };
    for (line, device) in [
        (sound, None),
        (output(SiteBackend::Parallel, "/dev/parport0", "2"), None),
        (raw, Some(&raw_options)),
    ] {
        let mut opened = Bank::open(&backends, std::slice::from_ref(&line), device).unwrap();
        assert_eq!(opened.levels, 0);
        assert_eq!(
            opened.perform(&line, Some(1.0)),
            Ok(Outcome::Submitted { pwm: false })
        );
        assert_eq!(opened.levels, 1);
        opened.perform(&line, Some(0.0)).unwrap();
        assert_eq!(opened.levels, 0);
        opened.close().unwrap();
        assert_eq!(opened.levels, 1);
    }

    for (backend, device, channel, profile) in [
        (SiteBackend::Cm119, "3-1", "1", Some("sphusb")),
        (SiteBackend::Cm119, "3-1", "1", Some("custom")),
        (SiteBackend::Parallel, "/dev/parport0", "10", None),
    ] {
        let input = (
            SiteEndpoint {
                backend,
                device: device.into(),
                channel: channel.into(),
            },
            Direction::Input { active_high: false },
        );
        let configured = profile.map(|name| EquipmentDevice::SoundChipGpio {
            wiring_profile: Some(name.to_owned()),
            clip_led_pin: None,
        });
        let bindings = std::slice::from_ref(&input);
        let mut bank = Bank::open(&backends, bindings, configured.as_ref()).unwrap();
        assert_eq!(bank.layout.outputs, 0);
        assert_eq!(
            bank.perform(&input, None),
            Ok(Outcome::Reading(Sample::Digital(true)))
        );
        assert_eq!(bank.levels, 0);
        // Exercise fallback release without changing any owned output line.
        drop(bank);
    }
}

#[test]
fn serial_banks_pass_line_settings_and_retry_an_unconfirmed_open() {
    let (_cleanup, backends) = native_gpio_fixture("serial");
    let bindings = |device: &str| {
        let mut pins = [
            line(
                "RTS",
                Direction::Output {
                    active_high: false,
                    startup_on: true,
                    safe_on: false,
                },
            ),
            line(
                "DTR",
                Direction::Output {
                    active_high: true,
                    startup_on: true,
                    safe_on: false,
                },
            ),
            line("CTS", Direction::Input { active_high: true }),
            line("DSR", Direction::Input { active_high: true }),
            line("DCD", Direction::Input { active_high: true }),
            line("RI", Direction::Input { active_high: true }),
        ];
        for (endpoint, _) in &mut pins {
            endpoint.device = device.into();
        }
        pins
    };
    for (level, parity) in [
        SerialParity::None,
        SerialParity::Odd,
        SerialParity::Even,
        SerialParity::Mark,
        SerialParity::Space,
    ]
    .into_iter()
    .enumerate()
    {
        let serial = EquipmentDevice::Serial {
            baud: 19200,
            data_bits: 7,
            stop_half_bits: 4,
            parity,
        };
        let pins = bindings("/dev/fixture-serial-configured");
        let mut bank = Bank::open(&backends, &pins, Some(&serial)).unwrap();
        assert_eq!(bank.levels, 2);
        for (bit, pin) in pins[2..].iter().enumerate() {
            assert_eq!(
                bank.perform(pin, None),
                Ok(Outcome::Reading(Sample::Digital(level & (1 << bit) != 0)))
            );
        }
        bank.close().unwrap();
        assert_eq!(bank.levels, 1);
    }

    let pins = bindings("/dev/fixture-serial-default");
    Bank::open(&backends, &pins, None).unwrap().close().unwrap();
    let missing = bindings("/dev/fixture-serial-missing");
    assert!(matches!(
        Bank::open(&backends, &missing, None),
        Err(ReadingQuality::Fault)
    ));
    let recovering = bindings("/dev/fixture-serial-recover");
    assert!(matches!(
        Bank::open(&backends, &recovering, None),
        Err(ReadingQuality::Fault)
    ));
    // The fixture admits a successor only after the failed handle is transferred.
    let mut recovered = Bank::open(&backends, &recovering, None).unwrap();
    recovered.close().unwrap();
}

#[test]
fn disconnected_banks_keep_the_last_confirmed_output() {
    unsafe extern "C" fn sound_offline(
        _: *const abi::rptadv_gpio_device,
        sample: *mut abi::rptadv_gpio_input_snapshot,
    ) -> i32 {
        // SAFETY: the bank supplies one initialized result for this call.
        unsafe { (*sample).online = 0 };
        0
    }

    unsafe extern "C" fn parallel_offline(
        _: *const abi::rptadv_gpio_parallel_device,
        sample: *mut abi::rptadv_gpio_parallel_input_snapshot,
    ) -> i32 {
        // SAFETY: the bank supplies one initialized result for this call.
        unsafe { (*sample).online = 0 };
        0
    }

    let (_cleanup, backends) = native_gpio_fixture("offline");
    for (backend, device, channel) in [
        (SiteBackend::Cm119, "3-1", "1"),
        (SiteBackend::Parallel, "/dev/parport0", "2"),
    ] {
        let line = (
            SiteEndpoint {
                backend,
                device: device.into(),
                channel: channel.into(),
            },
            Direction::Output {
                active_high: true,
                startup_on: true,
                safe_on: false,
            },
        );
        let mut bank = Bank::open(&backends, std::slice::from_ref(&line), None).unwrap();
        match &mut bank.driver {
            Driver::Sound(api, _) => api.device_get_inputs = Some(sound_offline),
            Driver::Parallel(api, _) => api.parallel_get_inputs = Some(parallel_offline),
            Driver::Serial(..) => panic!("serial is not selected"),
        }
        assert_eq!(
            bank.perform(&line, Some(0.0)),
            Err(ReadingQuality::Unavailable)
        );
        assert_eq!(bank.levels, 1);
    }
}
