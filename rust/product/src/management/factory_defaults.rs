//! Portable first-install settings and setup presets. Hardware selections stay local.

use rpt_advanced_core::config::resources::candidate::ResourceKind as Kind;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("factory_defaults.json")).expect("canonical factory defaults")
});

/// Standalone settings staged when an empty site is provisioned.
pub(crate) fn site_sections() -> impl Iterator<Item = (Kind, &'static Value)> {
    Kind::catalog().filter_map(|kind| {
        CATALOG["site"]
            .get(kind.as_str())
            .map(|fields| (kind, fields))
    })
}

/// Values used by site-scoped Reset to Defaults alongside inherited settings.
pub(super) fn site(kind: Kind) -> Option<&'static Value> {
    CATALOG["site"].get(kind.as_str())
}

/// Radio behavior selected during creation. A selector never becomes port metadata.
#[derive(Clone, Copy, Default)]
pub(super) enum PortProfile {
    #[default]
    Simplex,
    Repeater,
    Sa818Simplex,
}

impl PortProfile {
    /// Stable request enum and factory catalog key order.
    pub(super) const ALL: [Self; 3] = [Self::Simplex, Self::Repeater, Self::Sa818Simplex];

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
        }
    }

    /// Authored section overrides keeping duplex and transmitter timing together.
    pub(super) fn sections(self) -> impl Iterator<Item = (Kind, Map<String, Value>)> {
        let values = &CATALOG["port"][self.as_str()];
        Kind::catalog().filter_map(move |kind| {
            values
                .get(kind.as_str())
                .map(|fields| (kind, fields.as_object().expect("factory section").clone()))
        })
    }
}

/// Seed optional fields only while creating a new identifier or generated courtesy.
pub(super) fn new_member(kind: Kind, fields: &mut Map<String, Value>) {
    match kind {
        Kind::Identifier => {
            let timing = fields.entry("timing").or_insert_with(|| json!({}));
            if let Some(timing) = timing.as_object_mut() {
                timing
                    .entry("interval_ms")
                    .or_insert_with(|| identifier_interval().clone());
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
                .and_then(|input| courtesy().get(input))
            {
                fields.insert("tone".into(), json!({"sequence":tone}));
            }
        }
        _ => {}
    }
}

/// Applicable AllStarLink runtime default, materialized only for new members.
pub(super) fn identifier_interval() -> &'static Value {
    &CATALOG["new_identifier_interval_ms"]
}

/// Stock tone shapes offered on creation. A preset grants no automatic route.
pub(super) fn courtesy() -> &'static Value {
    &CATALOG["courtesy_tones"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpt_advanced_core::management::routes::{Target, inventory};

    #[test]
    fn setup_schema_and_seed_share_portable_defaults() {
        let routes = inventory();
        let ports = &routes["/configuration/ports/"];
        let create = super::super::schema::document(ports, true);
        let field = &create["properties"]["configuration"]["properties"]["factory_profile"];
        assert_eq!(
            field["enum"],
            json!(["simplex", "repeater", "sa818-simplex"])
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
            site(Kind::Radio).unwrap()
        );

        let mut id = Map::new();
        new_member(Kind::Identifier, &mut id);
        assert_eq!(id["timing"]["interval_ms"], 300_000);
        for timing in [Value::Null, json!({"interval_ms":120_000})] {
            let mut authored = Map::from_iter([("timing".into(), timing.clone())]);
            new_member(Kind::Identifier, &mut authored);
            assert_eq!(authored["timing"], timing);
        }

        let mut untargeted = Map::new();
        new_member(Kind::Courtesy, &mut untargeted);
        assert!(untargeted.is_empty());
        let mut tone = json!({"input":"receiver"}).as_object().unwrap().clone();
        new_member(Kind::Courtesy, &mut tone);
        assert_eq!(tone["tone"]["sequence"], "660Hz+880Hz / 150ms");
        let mut speech = json!({"input":"receiver","speech":{"text":"Ready"}})
            .as_object()
            .unwrap()
            .clone();
        new_member(Kind::Courtesy, &mut speech);
        assert!(!speech.contains_key("tone"));
    }
}
