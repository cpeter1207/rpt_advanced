//! Dynamic descriptor fixtures never acquire radio or site hardware.
use super::*;
use crate::site::equipment_fixture::{endpoint, input, output, sensor};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "rpt-site-loader-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn provider(&self, name: &str, variant: &str) {
        let header = std::env::var_os("URP_PRODUCT_INCLUDE")
            .map_or_else(|| PathBuf::from("/usr/include"), PathBuf::from);
        let safe_type = if name == "gpiod" {
            "uint32_t"
        } else {
            "double"
        };
        let source = format!(
            r#"
#include <rptadv-system-{name}/rptadv_{name}_adapter.h>
static uint32_t opens;
uint32_t fixture_open_count(void) {{ return opens; }}
static int32_t open_endpoint(const rptadv_{name}_endpoint_v1 *e, void **c) {{ ++opens; (void)e; *c = 0; return 1; }}
static int32_t read_endpoint(void *c, rptadv_{name}_observation_v1 *o) {{ (void)c; (void)o; return 1; }}
static int32_t write_endpoint(void *c, const rptadv_{name}_output_v1 *o) {{ (void)c; (void)o; return 1; }}
static int32_t capabilities(void *c, uint32_t *o) {{ (void)c; (void)o; return 1; }}
static void destroy(void *c) {{ (void)c; }}
static int32_t set_safe(void *c, {safe_type} level) {{ (void)c; (void)level; return 0; }}
static rptadv_{name}_descriptor_v1 table = {{
    .struct_size=sizeof(table), .abi_version=1, .capability="rptadv.{name}",
    .open=open_endpoint, .read=read_endpoint, .write=write_endpoint,
    .capabilities=capabilities, .destroy=destroy, .set_safe=set_safe
}};
const rptadv_{name}_descriptor_v1 *rptadv_{name}_adapter_descriptor_v1(void) {{ {variant} return &table; }}
"#
        );
        self.build_provider(name, &header, &source);
    }

    fn sound_chip_provider(&self, descriptor: &str, discovery: &str) -> PathBuf {
        let header = std::env::var_os("URP_PRODUCT_INCLUDE")
            .map_or_else(|| PathBuf::from("/usr/include"), PathBuf::from);
        let source = format!(
            r#"
#include <rptadv_gpio_adapter/rptadv_gpio_adapter.h>
#define GPIO_ABI RPTADV_GPIO_ADAPTER_ABI_VERSION
#define DEVICE(version, found, bus, count, ...) {{ \
    .struct_size = sizeof(struct rptadv_gpio_device_info), .abi_version = (version), \
    .present = (found), .usb_bus = (bus), .usb_port_number_count = (count), \
    .usb_port_numbers = {{__VA_ARGS__}} \
}}
static enum rptadv_gpio_result discover(struct rptadv_gpio_device_list *output) {{
    if (output->struct_size != sizeof(*output)) return RPTADV_GPIO_INVALID_ARGUMENT;
    *output = (struct rptadv_gpio_device_list){{
        .struct_size = sizeof(*output),
        .abi_version = GPIO_ABI,
        .matching_device_count = 8,
        .returned_device_count = 8,
        .devices = {{
            DEVICE(GPIO_ABI, 1, 4, 1, 2),
            DEVICE(GPIO_ABI, 0, 8, 1, 2),
            DEVICE(GPIO_ABI + 1, 1, 9, 1, 2),
            DEVICE(GPIO_ABI, 1, 0, 1, 2),
            DEVICE(GPIO_ABI, 1, 5, 0, 0),
            DEVICE(GPIO_ABI, 1, 6, 2, 2, 0),
            DEVICE(GPIO_ABI, 1, 2, 2, 3, 5),
            DEVICE(GPIO_ABI, 1, 4, 1, 2),
        }},
    }};
    enum rptadv_gpio_result result = RPTADV_GPIO_OK;
    {discovery}
    return result;
}}
static struct rptadv_gpio_adapter_descriptor table = {{
    .struct_size = sizeof(table), .abi_version = GPIO_ABI,
    .capability_name = "rptadv.cm119-hid-gpio", .device_discover = discover,
}};
const struct rptadv_gpio_adapter_descriptor *rptadv_gpio_adapter_descriptor(void) {{
    {descriptor}
    return &table;
}}
"#
        );
        self.build_provider("gpio", &header, &source)
    }

    fn build_provider(&self, name: &str, header: &Path, source: &str) -> PathBuf {
        let input = self.0.join(format!("{name}.c"));
        let library = self.0.join(format!("librptadv_{name}_adapter.so.1"));
        fs::write(&input, source).unwrap();
        let result = Command::new("cc")
            .args(["-shared", "-fPIC", "-Wall", "-Wextra", "-Werror"])
            .arg("-I")
            .arg(header)
            .arg(input)
            .arg("-o")
            .arg(&library)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        library
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn config(backend: &str, enabled: bool) -> ResolvedSiteSettings {
    match backend {
        "gpiod" => {
            let mut probe = input("probe", endpoint(SiteBackend::Gpiod, "/no-device", "0"));
            probe.enabled = enabled;
            ResolvedSiteSettings {
                inputs: vec![probe],
                ..Default::default()
            }
        }
        "hwmon" => {
            let mut probe = sensor(
                "probe",
                endpoint(SiteBackend::Hwmon, "/no-device", "temp1_input"),
            );
            probe.enabled = enabled;
            ResolvedSiteSettings {
                sensors: vec![probe],
                ..Default::default()
            }
        }
        _ => panic!("unexpected fixture backend"),
    }
}

#[test]
fn sound_chip_discovery_ignores_unavailable_or_incompatible_providers() {
    let missing = Fixture::new();
    assert!(sound_chip_devices_at(&missing.0.join("librptadv_gpio_adapter.so.1")).is_empty());

    for (case, descriptor, discovery) in [
        ("unsupported descriptor", "table.abi_version += 1;", ""),
        (
            "unaligned descriptor",
            "return (const struct rptadv_gpio_adapter_descriptor *)((const unsigned char *)&table + 1);",
            "",
        ),
        (
            "missing GPIO capability name",
            "table.capability_name = 0;",
            "",
        ),
        ("no discovery callback", "table.device_discover = 0;", ""),
        (
            "USB enumeration failed",
            "",
            "result = RPTADV_GPIO_USB_ERROR;",
        ),
        ("unsupported list", "", "output->abi_version += 1;"),
    ] {
        let fixture = Fixture::new();
        let library = fixture.sound_chip_provider(descriptor, discovery);
        assert!(sound_chip_devices_at(&library).is_empty(), "{case}");
    }
}

#[test]
fn sound_chip_discovery_filters_unusable_rows_and_sorts_unique_topologies() {
    let fixture = Fixture::new();
    let library = fixture.sound_chip_provider("", "");
    assert_eq!(sound_chip_devices_at(&library), ["2-3.5", "4-2"]);
}

#[test]
fn sized_site_descriptor_can_only_copy_a_prefix_that_fits_its_local_table() {
    let fixture = Fixture::new();
    let library = fixture.sound_chip_provider(
        r#"
        static struct { struct rptadv_gpio_adapter_descriptor known; uint64_t extension; } newer;
        newer.known = table;
        newer.known.struct_size = sizeof(newer);
        return &newer.known;
        "#,
        "",
    );
    let read = |minimum| {
        // SAFETY: this fixture provides an aligned, immutable larger GPIO descriptor.
        unsafe {
            Provider::<rptadv_gpio_adapter_descriptor>::open_sized(
                &library,
                b"rptadv_gpio_adapter_descriptor",
                minimum,
            )
        }
    };
    let known = size_of::<rptadv_gpio_adapter_descriptor>();
    let provider = read(known).unwrap();
    let published = provider.table.struct_size as usize;
    assert!(published > known);
    assert!(valid_gpio(&provider.table));
    assert!(matches!(read(published), Err(RuntimeError::Preparation)));
    assert_eq!(sound_chip_devices_at(&library), ["2-3.5", "4-2"]);
}

#[test]
fn site_backends_absent_unselected_is_allowed_selected_is_required() {
    let fixture = Fixture::new();
    let empty = SiteBackends::load_scopes_at([&config("hwmon", false)], &fixture.0).unwrap();
    assert!(empty.hwmon.is_none() && empty.gpiod.is_none());
    assert!(SiteBackends::load_scopes_at([&config("hwmon", true)], &fixture.0).is_err());
    for name in ["hwmon", "gpiod"] {
        assert!(SiteBackends::load_scopes_at([&config(name, true)], &fixture.0).is_err());
    }
    let local = crate::fixture::station::LOCAL;
    let disabled = crate::fixture::station::prepare(
        &[(local, "1000", serde_json::json!({"enabled":false}))],
        &[(
            local,
            rpt_advanced_core::config::resources::candidate::ResourceKind::Input,
            "door",
            serde_json::json!({"enabled":true,"source":{"type":"gpiod","device":"/absent","line":"0"}}),
        )],
    );
    let settings = &disabled.runtime().acquisition;
    assert!(required(settings.values()).is_empty());
    assert!(SiteBackends::load_scopes_at(settings.values(), &fixture.0).is_ok());
    let relay = ResolvedSiteSettings {
        outputs: vec![output(
            "relay",
            endpoint(SiteBackend::Gpiod, "/absent", "0"),
        )],
        ..Default::default()
    };
    assert!(SiteBackends::load_scopes_at([&relay], &fixture.0).is_err());
    let iio = ResolvedSiteSettings {
        sensors: vec![sensor(
            "volt",
            endpoint(SiteBackend::Iio, "/absent", "in_voltage0"),
        )],
        ..Default::default()
    };
    assert!(SiteBackends::load_scopes_at([&iio], &fixture.0).is_ok());
}

#[test]
fn modular_equipment_loads_only_the_selected_serial_and_radio_interface_tables() {
    let mut settings = ResolvedSiteSettings {
        inputs: vec![input(
            "serial",
            endpoint(SiteBackend::Serial, "/unbound-serial", "dcd"),
        )],
        ..Default::default()
    };
    let serial = SiteBackends::load_modular([&settings], EquipmentDevices::default()).unwrap();
    assert!(serial.serial().is_some());
    assert!(serial.gpio().is_none());

    settings.inputs = vec![input(
        "parallel",
        endpoint(SiteBackend::Parallel, "/unbound-parallel", "10"),
    )];
    let parallel = SiteBackends::load_modular([&settings], EquipmentDevices::default()).unwrap();
    let table = parallel.gpio().unwrap();
    assert!(table.parallel_open.is_some());
    assert!(table.device_open_without_ptt.is_none());
    assert!(parallel.serial().is_none());

    settings.inputs.push(input(
        "radio-interface",
        endpoint(SiteBackend::Cm119, "/unbound-radio-interface", "1"),
    ));
    let combined = SiteBackends::load_modular([&settings], EquipmentDevices::default()).unwrap();
    let table = combined.gpio().unwrap();
    assert!(table.parallel_open.is_some());
    assert!(table.device_open_without_ptt.is_some());
    assert!(combined.serial().is_none());
}

#[test]
fn modular_site_providers_require_every_callback_for_each_selected_backend() {
    let settings = ResolvedSiteSettings {
        inputs: vec![
            input("gpio", endpoint(SiteBackend::Cm119, "/unbound-gpio", "1")),
            input(
                "parallel",
                endpoint(SiteBackend::Parallel, "/unbound-parallel", "10"),
            ),
            input(
                "serial",
                endpoint(SiteBackend::Serial, "/unbound-serial", "dcd"),
            ),
        ],
        ..Default::default()
    };
    let mut providers =
        SiteBackends::load_modular([&settings], EquipmentDevices::default()).unwrap();
    let valid = required([&settings]);
    assert!(providers.validate_required(valid.clone()).is_ok());

    macro_rules! check_required_callbacks {
        ($provider:ident, $backend:expr, $($callback:ident),+ $(,)?) => {
            let complete = providers.$provider.as_ref().unwrap().table;
            $(
                providers.$provider.as_mut().unwrap().table.$callback = None;
                assert!(
                    matches!(
                        providers.validate_required(BTreeSet::from([$backend])),
                        Err(RuntimeError::Preparation)
                    ),
                    "{}",
                    stringify!($callback)
                );
                providers.$provider.as_mut().unwrap().table = complete;
            )+
        };
    }
    check_required_callbacks!(
        gpio,
        SiteBackend::Cm119,
        device_open_without_ptt,
        device_publish_outputs,
        device_service,
        device_get_inputs,
        device_close,
    );
    check_required_callbacks!(
        gpio,
        SiteBackend::Parallel,
        parallel_open,
        parallel_publish_outputs,
        parallel_service,
        parallel_get_inputs,
        parallel_close,
        parallel_close_outputs,
    );
    check_required_callbacks!(
        serial,
        SiteBackend::Serial,
        open,
        open_retiring,
        service_outputs,
        close,
        quarantine,
    );

    let serial = providers.serial.as_ref().unwrap().table;
    let selected = || BTreeSet::from([SiteBackend::Serial]);
    for name in [std::ptr::null(), c"rptadv.unrelated-device".as_ptr()] {
        providers.serial.as_mut().unwrap().table.capability_name = name;
        assert!(matches!(
            providers.validate_required(selected()),
            Err(RuntimeError::Preparation)
        ));
    }
    providers.serial.as_mut().unwrap().table = serial;
    assert!(providers.validate_required(valid).is_ok());
}

#[test]
fn enabled_port_adds_its_provider_and_poll_demand_to_the_shared_site_sensor() {
    use crate::fixture::station::{LOCAL, SITE, prepare};
    use rpt_advanced_core::config::resources::candidate::{ResourceKind, ResourceScope};
    use serde_json::json;

    let site = ResourceScope::Site(SITE.parse().unwrap());
    let port = ResourceScope::Port(LOCAL.parse().unwrap());
    for enabled in [false, true] {
        let configuration = prepare(
            &[(LOCAL, "1000", json!({"enabled": enabled}))],
            &[
                (
                    SITE,
                    ResourceKind::Sensor,
                    "temperature",
                    json!({
                        "enabled": true, "source": {"type":"hwmon","device":"/board","channel":"temp1_input"},
                        "timing":{"poll_interval_ms":1000}
                    }),
                ),
                (
                    LOCAL,
                    ResourceKind::Sensor,
                    "temperature",
                    json!({"timing":{"poll_interval_ms":75}}),
                ),
                (
                    LOCAL,
                    ResourceKind::Input,
                    "door",
                    json!({
                        "enabled":true,"source":{"type":"gpiod","device":"/absent","line":"0"}
                    }),
                ),
            ],
        );
        let runtime = configuration.runtime();
        let effective = &runtime.scopes[&port].equipment.settings;
        assert!(
            effective
                .inputs
                .iter()
                .any(|input| input.name == "door" && input.enabled)
        );
        assert_eq!(effective.sensors[0].poll_interval_ms, 75);
        let plan = &runtime.acquisition;
        let selected = required(plan.values());
        assert!(selected.contains(&SiteBackend::Hwmon));
        assert_eq!(selected.contains(&SiteBackend::Gpiod), enabled);
        assert_eq!(plan.values().map(|v| v.sensors.len()).sum::<usize>(), 1);
        assert_eq!(
            plan[&site].sensors[0].poll_interval_ms,
            if enabled { 75 } else { 1000 }
        );
    }
}

#[test]
fn modular_site_plan_admits_only_enabled_physical_owners_before_opening_devices() {
    use rpt_advanced_core::config::{Calibration, SensorSettings, SiteEndpoint};
    let fixture = Fixture::new();
    let mut equipment = ResolvedSiteSettings::default();
    equipment.sensors.push(SensorSettings {
        name: "cabinet temperature".into(),
        enabled: false,
        endpoint: Some(SiteEndpoint {
            backend: SiteBackend::Hwmon,
            device: "/absent-device".into(),
            channel: "temp1_input".into(),
        }),
        interface: None,
        label_message_id: String::new(),
        unit: "C".into(),
        precision: 1,
        poll_interval_ms: 1000,
        stale_after_ms: 5000,
        smoothing_ms: 0,
        calibration: Calibration::None,
        dtmf_id: None,
    });
    let old = SiteBackends::load_scopes_at([&equipment], &fixture.0).unwrap();
    assert!(old.hwmon.is_none());
    equipment.sensors[0].enabled = true;
    assert!(SiteBackends::load_scopes_at([&equipment], &fixture.0).is_err());
    fixture.provider("hwmon", "");
    let new = SiteBackends::load_scopes_at([&equipment], &fixture.0).unwrap();
    let loaded = new.hwmon.as_ref().unwrap();
    // SAFETY: this fixture provides the exact function and retains its DSO while it runs.
    let opens = unsafe {
        loaded
            ._library
            .get::<unsafe extern "C" fn() -> u32>(b"fixture_open_count")
            .unwrap()()
    };
    assert_eq!(opens, 0);
    assert!(new.gpiod.is_none());
    assert!(old.hwmon.is_none());
}

#[test]
fn site_backends_complete_selected_tables_load_and_reload_without_new_code() {
    let fixture = Fixture::new();
    for name in ["hwmon", "gpiod"] {
        fixture.provider(name, "");
        let providers = SiteBackends::load_scopes_at([&config(name, true)], &fixture.0).unwrap();
        fs::remove_file(fixture.0.join(format!("librptadv_{name}_adapter.so.1"))).unwrap();
        let retained = match name {
            "gpiod" => &providers.gpiod.as_ref().unwrap()._library,
            "hwmon" => &providers.hwmon.as_ref().unwrap()._library,
            _ => unreachable!(),
        };
        // SAFETY: the retained library provides this exact fixture function even after unlink.
        let opens = unsafe {
            retained
                .get::<unsafe extern "C" fn() -> u32>(b"fixture_open_count")
                .unwrap()()
        };
        assert_eq!(opens, 0);
        drop(providers);
        assert!(SiteBackends::load_scopes_at([&config(name, false)], &fixture.0).is_ok());
        assert!(SiteBackends::load_scopes_at([&config(name, true)], &fixture.0).is_err());
    }
}

#[test]
fn site_backends_reject_incomplete_or_incompatible_descriptor() {
    for name in ["hwmon", "gpiod"] {
        let newer_layout = format!(
            r#"
            static struct {{ rptadv_{name}_descriptor_v1 known; uint64_t extension; }} newer;
            newer.known = table;
            newer.known.struct_size = sizeof(newer);
            return &newer.known;
            "#
        );
        for variant in [
            "return 0;",
            "table.struct_size=4;",
            &newer_layout,
            "table.abi_version=2;",
            "table.capability[0]='?';",
            "table.open=0;",
            "table.read=0;",
            "table.write=0;",
            "table.capabilities=0;",
            "table.destroy=0;",
            "table.set_safe=0;",
        ] {
            let fixture = Fixture::new();
            fixture.provider(name, variant);
            assert!(
                SiteBackends::load_scopes_at([&config(name, true)], &fixture.0).is_err(),
                "{name}: {variant}"
            );
        }
    }
}

#[test]
fn radio_preparation_requires_both_hardware_free_sdk_capabilities() {
    use crate::configuration_radio::{PreparationError, RadioPreparationApi};

    let header = std::env::var_os("URP_PRODUCT_INCLUDE")
        .map_or_else(|| PathBuf::from("/usr/include"), PathBuf::from);
    let ordinary = r#"
#include <usbradioplus_product.h>

const UrpAstDescriptor *usbradioplus_product_descriptor_v1(void) {
    static const UrpAstDescriptor product = {
        .struct_size = sizeof(product),
        .abi_version = 1,
        .capability_name = "usbradioplus.product1",
    };
    return &product;
}
"#;
    let physical = r#"
const UrpPreparationDescriptor *usbradioplus_physical_preparation_descriptor(void) {
    static const UrpPreparationDescriptor product = {
        .struct_size = sizeof(product),
        .abi_version = 1,
        .capability_name = "usbradioplus.physical-preparation1",
    };
    return &product;
}
"#;
    for (missing, additions) in [("physical", ""), ("link", physical)] {
        let fixture = Fixture::new();
        let library = fixture.build_provider("radio", &header, &format!("{ordinary}{additions}"));
        // SAFETY: each fixture DSO exposes only immutable tables with the published ABI.
        let _loaded = unsafe { Library::new(&library) }.unwrap();
        assert!(
            matches!(
                unsafe { RadioPreparationApi::open_at(&library) },
                Err(PreparationError::Unavailable)
            ),
            "missing {missing} preparation must reject the load"
        );
    }
}
