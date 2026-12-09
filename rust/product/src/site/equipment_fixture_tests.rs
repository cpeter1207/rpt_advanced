//! Resolved physical endpoints used by acquisition, backend and radio owner tests.
use super::backends::SiteBackends;
use rpt_advanced_core::config::{
    Calibration, InputSettings, OutputSettings, SensorSettings, SiteBackend, SiteEndpoint,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) fn endpoint(backend: SiteBackend, device: &str, channel: &str) -> SiteEndpoint {
    SiteEndpoint {
        backend,
        device: device.into(),
        channel: channel.into(),
    }
}

pub(super) fn input(name: &str, endpoint: SiteEndpoint) -> InputSettings {
    InputSettings {
        name: name.into(),
        enabled: true,
        endpoint: Some(endpoint),
        interface: None,
        active_high: true,
        debounce_ms: 50,
        dtmf_id: None,
        on_active: vec![],
        on_inactive: vec![],
    }
}

pub(super) fn output(name: &str, endpoint: SiteEndpoint) -> OutputSettings {
    OutputSettings {
        name: name.into(),
        enabled: true,
        endpoint: Some(endpoint),
        interface: None,
        active_high: true,
        startup_on: false,
        safe_on: false,
        pulse_ms: 500,
    }
}

pub(super) fn sensor(name: &str, endpoint: SiteEndpoint) -> SensorSettings {
    SensorSettings {
        name: name.into(),
        enabled: true,
        endpoint: Some(endpoint),
        interface: None,
        label_message_id: String::new(),
        unit: String::new(),
        precision: 1,
        poll_interval_ms: 1000,
        stale_after_ms: 5000,
        smoothing_ms: 0,
        calibration: Calibration::None,
        dtmf_id: None,
    }
}

pub(super) struct NativeGpioFixture(PathBuf);

impl NativeGpioFixture {
    pub(super) fn backends(&self) -> SiteBackends {
        SiteBackends::with_gpio_fixture(&self.0.join("gpio-fixture.so")).unwrap()
    }
}

impl Drop for NativeGpioFixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

pub(super) fn native_gpio_fixture(case: &str) -> (NativeGpioFixture, SiteBackends) {
    let directory =
        std::env::temp_dir().join(format!("rptadv-direct-bank-{}-{case}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let cleanup = NativeGpioFixture(directory.clone());
    let provider = directory.join("gpio-fixture.so");
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/managed_station_fixture/gpio.c");
    let mut compile = Command::new("cc");
    compile.args([
        "-std=c11", "-shared", "-fPIC", "-Wall", "-Wextra", "-Werror",
    ]);
    if let Some(include) = std::env::var_os("URP_PRODUCT_INCLUDE") {
        compile.arg("-I").arg(include);
    }
    let built = compile
        .arg(source)
        .arg("-o")
        .arg(&provider)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let backends = cleanup.backends();
    (cleanup, backends)
}
