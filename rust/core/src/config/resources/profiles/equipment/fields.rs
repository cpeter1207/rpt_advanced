//! Checked authoring field types for each public station equipment family.
use super::*;

fn finite(v: &Value) -> Option<Value> {
    v.as_f64().map(|_| v.clone())
}
fn string(v: &Value) -> Option<Value> {
    v.as_str().filter(|s| !s.contains('\0')).map(Value::from)
}
fn device(v: &Value) -> Option<Value> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.chars().count() <= 255 && !s.contains('\0'))
        .map(Value::from)
}
fn selector(v: &Value) -> Option<Value> {
    v.as_str()
        .filter(|s| !s.is_empty() && !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit()))
        .map(Value::from)
}
fn property(v: &Value) -> Option<Value> {
    let path = v.as_str()?;
    let pointer = jsonptr::Pointer::parse(path).ok()?;
    let mut components = pointer.tokens();
    let root = components.next()?;
    (matches!(root.decoded().as_ref(), "gpio" | "parallel" | "audio")
        && components.next().is_some())
    .then(|| v.clone())
}
fn actions(v: &Value) -> Option<Value> {
    let rows = v.as_array()?;
    rows.iter()
        .all(|row| {
            row.as_str()
                .and_then(crate::config::site::parse_action)
                .is_some()
        })
        .then(|| v.clone())
}
fn ports(v: &Value) -> Option<Value> {
    let mut names = BTreeSet::new();
    v.as_array()?
        .iter()
        .all(|v| v.as_str().is_some_and(|s| names.insert(s)))
        .then(|| v.clone())
}
fn temperature_curve(v: &Value) -> Option<Value> {
    let points = v
        .as_array()?
        .iter()
        .map(|row| {
            Some((
                row.get("temperature")?.as_f64()?,
                row.get("duty")?.as_f64()?,
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    if !crate::config::site::curve_valid(&points) {
        return None;
    }
    Some(Value::Array(
        points
            .into_iter()
            .map(|(temperature, duty)| serde_json::json!({"temperature":temperature,"duty":duty}))
            .collect(),
    ))
}

use SiteBackend::{Cm119, Gpiod, Hwmon, Iio, Parallel, Serial};

/// Physical channel selectors in lookup order for a normalized source type.
pub(super) fn physical_source(name: &str) -> Option<(SiteBackend, &'static [&'static str])> {
    Some(match name {
        "gpiod" => (Gpiod, &["pin", "line"]),
        "radio_interface_gpio" => (Cm119, &["pin"]),
        "parallel" => (Parallel, &["pin"]),
        "serial" => (Serial, &["pin"]),
        "hwmon" => (Hwmon, &["channel"]),
        "iio" => (Iio, &["channel"]),
        _ => return None,
    })
}

fn source_type(value: &Value, allowed: &[SiteBackend]) -> Option<Value> {
    let name = value.as_str()?;
    (name == "interface"
        || physical_source(name).is_some_and(|(backend, _)| allowed.contains(&backend)))
    .then(|| value.clone())
}

const INTERFACE_NODE: Rule = Rule::Value(|value| value.as_str().map(Value::from));

const SENSOR_SOURCE: Fields = &[
    ("type", Rule::Value(|v| source_type(v, &[Hwmon, Iio]))),
    ("device", Rule::Value(device)),
    ("channel", Rule::Value(device)),
    ("node", INTERFACE_NODE),
    ("property", Rule::Value(property)),
];
const INPUT_SOURCE: Fields = &[
    (
        "type",
        Rule::Value(|v| source_type(v, &[Gpiod, Cm119, Parallel, Serial])),
    ),
    ("device", Rule::Value(device)),
    ("line", Rule::Value(device)),
    ("pin", Rule::Value(device)),
    ("node", INTERFACE_NODE),
    ("property", Rule::Value(property)),
];
const OUTPUT_SOURCE: Fields = &[
    (
        "type",
        Rule::Value(|v| source_type(v, &[Hwmon, Gpiod, Cm119, Parallel, Serial])),
    ),
    ("device", Rule::Value(device)),
    ("line", Rule::Value(device)),
    ("pin", Rule::Value(device)),
    ("channel", Rule::Value(device)),
    ("node", INTERFACE_NODE),
    ("property", Rule::Value(property)),
];
const POINT: Fields = &[("low", Rule::Value(finite)), ("high", Rule::Value(finite))];
pub(super) const SENSOR: Fields = &[
    ("enabled", Rule::Bool),
    ("unit", Rule::Value(string)),
    ("precision", Rule::Unsigned(0, 15)),
    ("dtmf_id", Rule::Value(selector)),
    ("label", Rule::Value(string)),
    (
        "timing",
        Rule::Object(&[
            ("poll_interval_ms", Rule::Unsigned(1, u64::MAX - 1)),
            ("stale_after_ms", Rule::Unsigned(1, u64::MAX)),
            ("smoothing_ms", Rule::Unsigned(0, u64::MAX)),
        ]),
    ),
    (
        "calibration",
        Rule::Object(&[
            ("mode", Rule::Choice(&["none", "two_point"])),
            ("input", Rule::Object(POINT)),
            ("value", Rule::Object(POINT)),
        ]),
    ),
    ("source", Rule::Object(SENSOR_SOURCE)),
];
pub(super) const INPUT: Fields = &[
    ("enabled", Rule::Bool),
    ("allow_ports", Rule::Value(ports)),
    ("deny_ports", Rule::Value(ports)),
    ("active_level", Rule::Choice(&["high", "low"])),
    ("dtmf_id", Rule::Value(selector)),
    (
        "timing",
        Rule::Object(&[("debounce_ms", Rule::Unsigned(0, u64::MAX))]),
    ),
    ("on_active", Rule::Value(actions)),
    ("on_inactive", Rule::Value(actions)),
    ("source", Rule::Object(INPUT_SOURCE)),
];
pub(super) const OUTPUT: Fields = &[
    ("enabled", Rule::Bool),
    ("allow_ports", Rule::Value(ports)),
    ("deny_ports", Rule::Value(ports)),
    ("active_level", Rule::Choice(&["high", "low"])),
    ("startup_state", Rule::Choice(&["on", "off"])),
    ("safe_state", Rule::Choice(&["on", "off"])),
    (
        "timing",
        Rule::Object(&[("pulse_ms", Rule::Unsigned(1, u64::MAX))]),
    ),
    ("source", Rule::Object(OUTPUT_SOURCE)),
];
pub(super) const ALARM: Fields = &[
    ("enabled", Rule::Bool),
    ("source", Rule::Value(string)),
    (
        "condition",
        Rule::Choice(&["above", "below", "active", "inactive", "unavailable"]),
    ),
    ("trip_value", Rule::Value(finite)),
    ("clear_value", Rule::Value(finite)),
    ("reading", Rule::Choice(&["current", "smoothed"])),
    (
        "timing",
        Rule::Object(&[
            ("trip_delay_ms", Rule::Unsigned(0, u64::MAX)),
            ("clear_delay_ms", Rule::Unsigned(0, u64::MAX)),
            ("repeat_interval_ms", Rule::Unsigned(0, u64::MAX)),
        ]),
    ),
    ("latched", Rule::Bool),
    ("trip_message", Rule::Value(string)),
    ("clear_message", Rule::Value(string)),
    ("repeat_message", Rule::Value(string)),
    ("on_trip", Rule::Value(actions)),
    ("on_clear", Rule::Value(actions)),
];
pub(super) const FAN: Fields = &[
    ("enabled", Rule::Bool),
    ("output", Rule::Value(string)),
    ("mode", Rule::Choice(&["ptt", "temperature", "combined"])),
    ("ptt_nodes", Rule::Value(ports)),
    (
        "timing",
        Rule::Object(&[
            ("run_on_ms", Rule::Unsigned(0, u64::MAX)),
            ("spinup_ms", Rule::Unsigned(0, u64::MAX)),
        ]),
    ),
    ("temperature_sensor", Rule::Value(string)),
    ("on_temperature", Rule::Value(finite)),
    ("off_temperature", Rule::Value(finite)),
    ("temperature_curve", Rule::Value(temperature_curve)),
    ("rpm_sensor", Rule::Value(string)),
    (
        "minimum_rpm",
        Rule::Value(|v| v.as_f64().filter(|n| *n > 0.0).map(|_| v.clone())),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn equipment_validation_accepts_only_usable_device_names_and_dtmf_ids() {
        let max_name = json!("é".repeat(255));
        assert_eq!(device(&max_name), Some(max_name));
        for invalid in [
            json!(2),
            json!(""),
            json!("é".repeat(256)),
            json!("chip\0pin"),
        ] {
            assert_eq!(device(&invalid), None);
        }
        let valid = json!("401");
        assert_eq!(selector(&valid), Some(valid));
        for invalid in [
            json!(401),
            json!(""),
            json!("0401"),
            json!("4A1"),
            json!("４０１"),
        ] {
            assert_eq!(selector(&invalid), None);
        }
    }

    #[test]
    fn equipment_numeric_fields_reject_values_outside_the_runtime_range() {
        let huge = rptadv_json::decode_value(b"1e400").unwrap();
        let finite_value = json!(-3.5);
        assert_eq!(finite(&finite_value), Some(finite_value));
        assert_eq!(finite(&huge), None);
        let (_, Rule::Value(minimum_rpm)) =
            FAN.iter().find(|(name, _)| *name == "minimum_rpm").unwrap()
        else {
            panic!("minimum RPM must use the numeric equipment validator");
        };
        for invalid in [huge, json!(-1), json!(0), json!("750")] {
            assert_eq!(minimum_rpm(&invalid), None);
        }
        assert_eq!(minimum_rpm(&json!(750)), Some(json!(750)));
    }

    #[test]
    fn temperature_curve_rejects_incomplete_and_nonmonotonic_points() {
        for invalid in [
            json!({"temperature": 30, "duty": 0.1}),
            json!([{"temperature": 30}]),
            json!([{"temperature": 30, "duty": 0.6}, {"temperature": 34, "duty": 0.2}]),
        ] {
            assert_eq!(temperature_curve(&invalid), None);
        }
        let curve = json!([{"temperature": 30.0, "duty": 0.1}, {"temperature": 34.0, "duty": 0.5}]);
        assert_eq!(temperature_curve(&curve), Some(curve));
    }
}
