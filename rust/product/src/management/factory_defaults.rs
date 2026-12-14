//! Portable first-install settings and setup presets. Hardware selections stay local.

use rpt_advanced_core::config::resources::candidate::ResourceKind as Kind;
use rpt_advanced_core::config::resources::profiles::public_messages::telemetry::factory_station_identifier_content;
use serde_json::{Map, Value, json};
use std::{fs::File, io::Read, path::Path};

/// Stable provisionable site sections shared by the first-publication proof.
pub(crate) const SITE_SECTIONS: [Kind; 7] = [
    Kind::Radio,
    Kind::RxAudio,
    Kind::RxSignaling,
    Kind::TxAudio,
    Kind::TxSignaling,
    Kind::PeerAudio,
    Kind::TelemetrySettings,
];

const MAX_BYTES: u64 = 64 * 1024;

/// One immutable view of the shipped defaults for an authoring operation.
pub(crate) struct Catalog(Value);

impl Catalog {
    /// Read the package-owned catalog, never the operator's working files.
    pub(crate) fn load() -> Option<Self> {
        #[cfg(not(test))]
        const PATH: &str = "/usr/share/rpt-advanced/factory-defaults-v1.json";
        #[cfg(test)]
        const PATH: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/management/factory_defaults.fixture.json"
        );
        #[cfg(test)]
        if let Some(path) = TEST_CATALOG_PATH.with(|slot| slot.borrow().clone()) {
            return Self::load_at(&path);
        }
        Self::load_at(Path::new(PATH))
    }

    fn load_at(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let catalog = rptadv_json::decode_value(&bytes).ok()?;
        let fields = catalog.as_object()?;
        let groups = [fields.get("site")?, fields.get("port")?];
        if !groups.iter().all(|group| group.is_object())
            || !fields.get("new_identifier_interval_ms")?.is_u64()
            || !fields.get("courtesy_tones")?.is_object()
        {
            return None;
        }
        Some(Self(catalog))
    }

    /// Standalone settings staged when an empty site is provisioned.
    pub(crate) fn site_sections(&self) -> impl Iterator<Item = (Kind, &Value)> {
        SITE_SECTIONS
            .into_iter()
            .filter_map(|kind| self.site(kind).map(|fields| (kind, fields)))
    }

    /// Values used by site-scoped Reset to Defaults alongside inherited settings.
    pub(super) fn site(&self, kind: Kind) -> Option<&Value> {
        self.0["site"].get(kind.as_str())
    }

    /// Applicable AllStarLink runtime default, materialized only for new members.
    pub(super) fn identifier_interval(&self) -> &Value {
        &self.0["new_identifier_interval_ms"]
    }

    /// Optional in a v1 catalog so older controller/package pairings remain valid.
    pub(super) fn station_identifier(&self) -> Option<Map<String, Value>> {
        let mut fields = self
            .0
            .get("station_identifier")?
            .get("identifier")?
            .as_object()?
            .clone();
        if let Some(content) = fields.get("content").and_then(Value::as_str) {
            let content = factory_station_identifier_content(content).to_owned();
            fields.insert("content".into(), json!(content));
        }
        Some(fields)
    }

    /// Stock tone shapes offered on creation. A preset grants no automatic route.
    pub(super) fn courtesy(&self) -> &Value {
        &self.0["courtesy_tones"]
    }
}

#[cfg(test)]
thread_local! {
    static TEST_CATALOG_PATH: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Give this thread a private catalog path without changing the installed archive.
#[cfg(test)]
pub(super) fn with_test_catalog_path<T>(path: &Path, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<std::path::PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_CATALOG_PATH.with(|slot| slot.replace(self.0.take()));
        }
    }
    let _restore = Restore(TEST_CATALOG_PATH.with(|slot| slot.replace(Some(path.into()))));
    run()
}

/// Port setup selected during creation. A selector never becomes port metadata.
#[derive(Clone, Copy, Default)]
pub(super) enum PortProfile {
    #[default]
    Simplex,
    Repeater,
    Sa818Simplex,
    UsbSimplex,
    UsbRepeater,
    NetworkHub,
}

impl PortProfile {
    /// Stable request enum and factory catalog key order.
    pub(super) const ALL: [Self; 6] = [
        Self::Simplex,
        Self::Repeater,
        Self::Sa818Simplex,
        Self::UsbSimplex,
        Self::UsbRepeater,
        Self::NetworkHub,
    ];

    /// Read the requested choice without retaining malformed input.
    pub(super) fn read(value: &Value) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|profile| value.as_str() == Some(profile.as_str()))
    }

    /// Canonical request spelling.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Simplex => "simplex",
            Self::Repeater => "repeater",
            Self::Sa818Simplex => "sa818-simplex",
            Self::UsbSimplex => "usb-simplex",
            Self::UsbRepeater => "usb-repeater",
            Self::NetworkHub => "network-hub",
        }
    }

    /// Authored section overrides keeping duplex and transmitter timing together.
    pub(super) fn sections(
        self,
        catalog: &Catalog,
    ) -> impl Iterator<Item = (Kind, Map<String, Value>)> {
        // A v1 catalog from before the USB choices still supplies the requested topology.
        let fallback = match self {
            Self::UsbSimplex => Self::Simplex,
            Self::UsbRepeater => Self::Repeater,
            other => other,
        };
        let port = &catalog.0["port"];
        let values = port.get(self.as_str()).unwrap_or(&port[fallback.as_str()]);
        Kind::catalog().filter_map(move |kind| {
            values
                .get(kind.as_str())
                .and_then(Value::as_object)
                .map(|fields| (kind, fields.clone()))
        })
    }
}

/// An explicit blank port callsign overrides a nonempty site callsign.
pub(super) fn has_station_callsign(fields: &Map<String, Value>, site: Option<&str>) -> bool {
    fields
        .get("callsign")
        .and_then(Value::as_str)
        .filter(|call| call.chars().count() <= 63)
        .or(site)
        .is_some_and(|call| {
            !call.is_empty()
                && call
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-'))
        })
}

/// Seed optional fields only while creating a new identifier or generated courtesy.
pub(super) fn new_member(catalog: &Catalog, kind: Kind, fields: &mut Map<String, Value>) {
    match kind {
        Kind::Identifier => {
            let timing = fields.entry("timing").or_insert_with(|| json!({}));
            if let Some(timing) = timing.as_object_mut() {
                timing
                    .entry("interval_ms")
                    .or_insert_with(|| catalog.identifier_interval().clone());
            }
        }
        Kind::Courtesy
            if !["tone", "file", "file_contents", "speech", "morse"]
                .iter()
                .any(|field| fields.contains_key(*field)) =>
        {
            if let Some(tone) = fields
                .get("input")
                .and_then(Value::as_str)
                .and_then(|input| catalog.courtesy().get(input))
            {
                fields.insert("tone".into(), json!({"sequence":tone}));
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpt_advanced_core::management::routes::{Target, inventory};

    #[test]
    fn catalog_read_is_bounded_and_tracks_package_replacement() {
        use std::{fs, os::unix::fs::DirBuilderExt};

        let root = std::env::temp_dir().join(format!(
            "rptadv-defaults-{}",
            rptadv_peer_support::working_files::transaction::new_identity().unwrap()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let file = root.join("factory-defaults-v1.json");
        assert!(Catalog::load_at(&file).is_none());
        for invalid in [
            "null",
            "{",
            r#"{"site":{},"site":{}}"#,
            r#"{"port":{}}"#,
            r#"{"site":{},"port":[],"new_identifier_interval_ms":1,"courtesy_tones":{}}"#,
            r#"{"site":{},"port":{},"new_identifier_interval_ms":null,"courtesy_tones":{}}"#,
            r#"{"site":{},"port":{},"new_identifier_interval_ms":1,"courtesy_tones":[]}"#,
        ] {
            fs::write(&file, invalid).unwrap();
            assert!(Catalog::load_at(&file).is_none());
        }
        fs::write(&file, vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert!(Catalog::load_at(&file).is_none());

        let old = Catalog::load().unwrap();
        fs::write(&file, serde_json::to_vec(&old.0).unwrap()).unwrap();
        let selected = Catalog::load_at(&file).unwrap();
        let mut update = old.0;
        update["new_identifier_interval_ms"] = json!(240_000);
        let next = root.join("next");
        fs::write(&next, serde_json::to_vec(&update).unwrap()).unwrap();
        fs::rename(next, &file).unwrap();
        assert_eq!(selected.identifier_interval(), &json!(300_000));
        assert_eq!(
            Catalog::load_at(&file).unwrap().identifier_interval(),
            &json!(240_000)
        );
    }

    #[test]
    fn schemas_retain_builtin_fields_without_advertising_packaged_defaults() {
        let routes = inventory();
        let check = |kind, create, parts: &[&str], fallback| {
            let route = routes
                .values()
                .find(|route| {
                    route.target
                        == if create {
                            Target::Collection(kind)
                        } else {
                            Target::Section(kind)
                        }
                        && route.path.starts_with("/configuration/site/")
                })
                .unwrap();
            let advertised = || {
                let document = super::super::schema::document(route, create);
                let mut value = &document["properties"]["configuration"];
                for part in parts {
                    value = &value[*part];
                }
                value.clone()
            };
            if kind == Kind::Identifier {
                assert_eq!(advertised(), json!(300_000));
            } else {
                assert!(!advertised().is_null(), "{kind:?}");
            }
            let absent = std::env::temp_dir().join(
                rptadv_peer_support::working_files::transaction::new_identity()
                    .unwrap()
                    .to_string(),
            );
            with_test_catalog_path(&absent, || assert_eq!(advertised(), fallback, "{kind:?}"));
        };
        check(
            Kind::Identifier,
            true,
            &[
                "properties",
                "timing",
                "properties",
                "interval_ms",
                "default",
            ],
            json!(600_000),
        );
        check(
            Kind::Courtesy,
            true,
            &["x-factory-courtesy-tones"],
            Value::Null,
        );
        check(Kind::TxAudio, false, &["x-factory-defaults"], Value::Null);
    }

    #[test]
    fn station_callsign_respects_site_and_port_metadata_overrides() {
        let fields = |v: Value| v.as_object().unwrap().clone();
        assert!(!has_station_callsign(&Map::new(), None));
        assert!(has_station_callsign(&Map::new(), Some("N0SITE")));
        assert!(!has_station_callsign(
            &fields(json!({"callsign":""})),
            Some("N0SITE")
        ));
        assert!(has_station_callsign(
            &fields(json!({"callsign":"K9PORT/R"})),
            None
        ));
        assert!(!has_station_callsign(
            &fields(json!({"callsign":" " })),
            Some("N0SITE")
        ));
        assert!(has_station_callsign(
            &fields(json!({"callsign":"A".repeat(64)})),
            Some("N0SITE")
        ));
    }

    #[test]
    fn commissioning_catalog_preserves_an_identifier_without_content() {
        let mut catalog = Catalog::load().unwrap();
        let identifier = catalog.0["station_identifier"]["identifier"]
            .as_object_mut()
            .unwrap();
        assert!(identifier.remove("content").is_some());
        let authored = identifier.clone();
        assert_eq!(catalog.station_identifier(), Some(authored));
    }

    #[test]
    fn setup_schema_and_seed_share_portable_defaults() {
        let catalog = Catalog::load().unwrap();
        let routes = inventory();
        let ports = &routes["/configuration/ports/"];
        let create = super::super::schema::document(ports, true);
        let field = &create["properties"]["configuration"]["properties"]["factory_profile"];
        assert_eq!(
            field["enum"],
            json!([
                "simplex",
                "repeater",
                "sa818-simplex",
                "usb-simplex",
                "usb-repeater",
                "network-hub"
            ])
        );
        assert_eq!(field["default"], "simplex");
        let metadata =
            super::super::schema::document(&routes["/configuration/ports/{port}/"], false);
        assert!(
            metadata["properties"]["configuration"]["properties"]
                .get("factory_profile")
                .is_none()
        );
        let site_radio = routes
            .values()
            .find(|route| {
                route.target == Target::Section(Kind::Radio)
                    && route.path.starts_with("/configuration/site/")
            })
            .unwrap();
        let schema = super::super::schema::document(site_radio, false);
        assert_eq!(
            &schema["properties"]["configuration"]["x-factory-defaults"],
            catalog.site(Kind::Radio).unwrap()
        );

        let mut id = Map::new();
        new_member(&catalog, Kind::Identifier, &mut id);
        assert_eq!(id["timing"]["interval_ms"], 300_000);
        for timing in [Value::Null, json!({"interval_ms":120_000})] {
            let mut authored = Map::from_iter([("timing".into(), timing.clone())]);
            new_member(&catalog, Kind::Identifier, &mut authored);
            assert_eq!(authored["timing"], timing);
        }

        let mut untargeted = Map::new();
        new_member(&catalog, Kind::Courtesy, &mut untargeted);
        assert!(untargeted.is_empty());
        let mut tone = json!({"input":"receiver"}).as_object().unwrap().clone();
        new_member(&catalog, Kind::Courtesy, &mut tone);
        assert_eq!(tone["tone"]["sequence"], "660Hz+880Hz / 150ms");
        let mut speech = json!({"input":"receiver","speech":{"text":"Ready"}})
            .as_object()
            .unwrap()
            .clone();
        new_member(&catalog, Kind::Courtesy, &mut speech);
        assert!(!speech.contains_key("tone"));
    }
}
