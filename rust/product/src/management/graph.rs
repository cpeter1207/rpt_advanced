//! A disposable edit to the verified registry; the guarded transaction owns publication.
use super::Fault;
use crate::configuration_manifest::LoadedPublicManifest;
use rpt_advanced_core::config::resources::{
    PortKey,
    candidate::{
        CandidateProblem, CapturedResource, ModularCandidate, ResourceBinding as Binding,
        ResourceId as Id, ResourceKind as Kind, ResourceScope as Scope,
    },
    manifest::{ContentHash, ObjectReference, PublicManifest},
};
use rptadv_peer_support::working_files::{immutable::artifact_sha256, transaction::new_identity};
use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

pub(crate) fn fresh() -> Result<Id, Fault> {
    #[cfg(test)]
    if let Some(result) = NEXT_TEST_ID.take() {
        return result;
    }
    new_identity().map(Id::from).map_err(|_| Fault::Storage)
}

#[cfg(test)]
thread_local! {
    static NEXT_TEST_ID: std::cell::Cell<Option<Result<Id, Fault>>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(in crate::management) fn with_next_test_id<T>(id: Id, run: impl FnOnce() -> T) -> T {
    with_next_test_identity(Ok(id), run)
}

#[cfg(test)]
fn with_next_test_identity<T>(result: Result<Id, Fault>, run: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            NEXT_TEST_ID.set(None);
        }
    }
    assert!(NEXT_TEST_ID.get().is_none());
    NEXT_TEST_ID.set(Some(result));
    let _reset = Reset;
    run()
}

#[cfg(test)]
pub(crate) fn fail_next_test_identity() {
    assert!(NEXT_TEST_ID.replace(Some(Err(Fault::Storage))).is_none());
}

struct Row<'a> {
    binding: Binding,
    reference: Option<ObjectReference>,
    envelope: Option<Cow<'a, [u8]>>,
}

/// Internal staging bytes never cross the public representation boundary.
pub(crate) struct Graph<'a> {
    site: Id,
    ports: Vec<(Id, PortKey)>,
    members: Vec<(Id, PortKey)>,
    rows: BTreeMap<Id, Row<'a>>,
}

impl<'a> Graph<'a> {
    pub fn selected(loaded: &'a LoadedPublicManifest) -> Self {
        let manifest = loaded.manifest();
        let registry = manifest.registry();
        let bytes: BTreeMap<_, _> = loaded.verified_objects().collect();
        let rows = registry
            .bindings()
            .map(|b| {
                (
                    b.id,
                    Row {
                        binding: b,
                        reference: manifest.reference(b.id).cloned(),
                        envelope: bytes.get(&b.id).copied().map(Cow::Borrowed),
                    },
                )
            })
            .collect();
        Self {
            site: registry.site_id(),
            ports: registry
                .port_keys()
                .map(|(k, id)| (id, k.clone()))
                .collect(),
            members: registry
                .members()
                .iter()
                .map(|(b, k)| (b.id, k.clone()))
                .collect(),
            rows,
        }
    }

    pub fn import(
        draft: &'a crate::configuration_transaction::import::ReloadDraft,
        old: &'a LoadedPublicManifest,
    ) -> Result<Self, Fault> {
        let registry = draft.registry();
        let manifest = old.manifest();
        let mut rows = BTreeMap::new();
        for b in registry.bindings() {
            let bytes = draft.envelope(b.id);
            if let Some(bytes) = bytes
                && !crate::configuration_private::public_input_envelope(b, bytes)
            {
                return Err(Fault::Invalid);
            }
            let (reference, envelope) = match bytes {
                None => (None, None),
                Some(bytes) => {
                    let hash = ContentHash::from_bytes(artifact_sha256(bytes));
                    match manifest.reference(b.id).filter(|r| r.sha256() == &hash) {
                        Some(r) => (Some(r.clone()), Some(Cow::Borrowed(bytes))),
                        None => (
                            Some(ObjectReference::new(fresh()?.uuid().into(), hash)),
                            Some(Cow::Owned(bytes.to_vec())),
                        ),
                    }
                }
            };
            rows.insert(
                b.id,
                Row {
                    binding: b,
                    reference,
                    envelope,
                },
            );
        }
        Ok(Self {
            site: registry.site_id(),
            ports: registry
                .port_keys()
                .map(|(k, id)| (id, k.clone()))
                .collect(),
            members: registry
                .members()
                .iter()
                .map(|(b, k)| (b.id, k.clone()))
                .collect(),
            rows,
        })
    }

    pub fn members(&self, scope: Scope, kind: Kind) -> Vec<Id> {
        if kind == Kind::Metadata {
            return self.ports.iter().map(|(id, _)| *id).collect();
        }
        if kind.is_named() {
            return self
                .members
                .iter()
                .map(|(id, _)| *id)
                .filter(|id| {
                    self.rows[id].binding.scope == scope && self.rows[id].binding.kind == kind
                })
                .collect();
        }
        self.slot(scope, kind).map(|b| b.id).into_iter().collect()
    }

    pub(super) fn slot(&self, scope: Scope, kind: Kind) -> Option<Binding> {
        self.rows
            .values()
            .map(|row| row.binding)
            .find(|b| b.scope == scope && b.kind == kind)
    }

    fn insert(&mut self, binding: Binding) -> Result<Binding, Fault> {
        if self.rows.contains_key(&binding.id) {
            return Err(Fault::Conflict);
        }
        self.rows.insert(
            binding.id,
            Row {
                binding,
                reference: None,
                envelope: None,
            },
        );
        Ok(binding)
    }

    pub fn ensure_section(&mut self, scope: Scope, kind: Kind) -> Result<Binding, Fault> {
        if let Some(binding) = self.slot(scope, kind) {
            return Ok(binding);
        }
        self.insert(Binding {
            id: fresh()?,
            scope,
            kind,
        })
    }

    pub fn create(
        &mut self,
        scope: Scope,
        kind: Kind,
        key: Option<PortKey>,
    ) -> Result<Binding, Fault> {
        if matches!(scope, Scope::Port(_)) && kind.is_shared_equipment() {
            return Err(Fault::Conflict);
        }
        if kind == Kind::Metadata {
            let key = key.ok_or(Fault::Invalid)?;
            return self.create_port(key, None);
        }
        if kind.is_named() {
            let key = key.ok_or(Fault::Invalid)?;
            if self.members.iter().any(|(id, k)| {
                *k == key
                    && self.rows[id].binding.kind == kind
                    && self.rows[id].binding.scope == scope
            }) {
                return Err(Fault::Conflict);
            }
            let binding = self.insert(Binding {
                id: fresh()?,
                scope,
                kind,
            })?;
            self.members.push((binding.id, key));
            return Ok(binding);
        }
        if key.is_some() || self.slot(scope, kind).is_some() {
            return Err(Fault::Conflict);
        }
        let binding = self.ensure_section(scope, kind)?;
        if kind == Kind::Echolink {
            let proxy = self.ensure_section(scope, Kind::EcholinkProxy)?;
            self.replace(proxy, Map::new())?;
        }
        Ok(binding)
    }

    /// Reserve the same port identity in each draft and in final adoption.
    pub(super) fn create_port(
        &mut self,
        key: PortKey,
        reserved: Option<Id>,
    ) -> Result<Binding, Fault> {
        if self.ports.iter().any(|(_, existing)| *existing == key) {
            return Err(Fault::Conflict);
        }
        let id = reserved.map_or_else(fresh, Ok)?;
        let scope = Scope::Port(id);
        let binding = self.insert(Binding {
            id,
            scope,
            kind: Kind::Metadata,
        })?;
        self.ports.push((id, key));
        for ordinary in
            Kind::catalog().filter(|kind| *kind != Kind::Metadata && !kind.has_optional_presence())
        {
            self.ensure_section(scope, ordinary)?;
        }
        Ok(binding)
    }

    /// Seed portable settings and return the catalog when one was available.
    pub(super) fn seed_port(
        &mut self,
        scope: Scope,
        profile: super::factory_defaults::PortProfile,
        has_callsign: bool,
    ) -> Result<Option<super::factory_defaults::Catalog>, Fault> {
        use super::factory_defaults as defaults;
        let catalog = defaults::Catalog::load();
        if matches!(profile, defaults::PortProfile::NetworkHub) {
            // The virtual interface is required for this port type even with an older catalog.
            let binding = self.ensure_section(scope, Kind::Interface)?;
            let fields = Map::from_iter([("audio".into(), json!({"backend":"network_hub"}))]);
            self.replace(binding, fields)?;
        } else {
            for (kind, fields) in profile.sections(catalog.as_ref().ok_or(Fault::Unavailable)?) {
                let binding = self.ensure_section(scope, kind)?;
                self.replace(binding, fields)?;
            }
        }
        let site = Scope::Site(self.site);
        if has_callsign
            && self.members(site, Kind::Identifier).is_empty()
            && let Some(catalog) = &catalog
            && let Some(mut station) = catalog.station_identifier()
        {
            defaults::new_member(catalog, Kind::Identifier, &mut station);
            let binding = self.create(scope, Kind::Identifier, Some(PortKey::new("station-id")))?;
            self.replace(binding, station)?;
        }
        Ok(catalog)
    }

    /// Keep a legacy multiport site enabled when its port count stops implying the mode.
    pub fn preserve_legacy_multiport(
        &mut self,
        previous: &LoadedPublicManifest,
    ) -> Result<(), Fault> {
        if self.ports.len() > 1 || previous.manifest().registry().port_keys().nth(1).is_none() {
            return Ok(());
        }
        let original = previous
            .verified_objects()
            .find_map(|(id, bytes)| (id == self.site).then_some(bytes))
            .ok_or(Fault::Storage)?;
        let original = rptadv_json::decode_value(original).map_err(|_| Fault::Storage)?;
        if original["configuration"].get("multiport").is_some() {
            return Ok(());
        }

        let row = self.rows.get(&self.site).ok_or(Fault::Storage)?;
        let mut updated = rptadv_json::decode_value(row.envelope.as_deref().ok_or(Fault::Storage)?)
            .map_err(|_| Fault::Invalid)?;
        let fields = updated["configuration"]
            .as_object_mut()
            .ok_or(Fault::Invalid)?;
        if !fields.contains_key("multiport") {
            fields.insert("multiport".into(), json!(true));
            self.replace(row.binding, std::mem::take(fields))?;
        }
        Ok(())
    }

    pub fn rename_member(&mut self, binding: Binding, new_key: PortKey) -> Result<(), Fault> {
        if self.members.iter().any(|(id, key)| {
            *id != binding.id
                && *key == new_key
                && self.rows[id].binding.scope == binding.scope
                && self.rows[id].binding.kind == binding.kind
        }) {
            return Err(Fault::Conflict);
        }
        let entry = self
            .members
            .iter_mut()
            .find(|(id, _)| *id == binding.id)
            .ok_or(Fault::Missing)?;
        entry.1 = new_key;
        Ok(())
    }

    pub fn set_members(&mut self, scope: Scope, kind: Kind, requested: &[Id]) -> Result<(), Fault> {
        let existing = self.members(scope, kind);
        let allowed: BTreeSet<_> = existing.iter().copied().collect();
        let kept: BTreeSet<_> = requested.iter().copied().collect();
        if kept.len() != requested.len() || !kept.is_subset(&allowed) {
            return Err(Fault::Conflict);
        }
        let removed: BTreeSet<_> = allowed.difference(&kept).copied().collect();
        let retire_parent = kind == Kind::Echolink && !removed.is_empty();
        self.rows.retain(|id,row|{
            let removed_with_port=matches!(row.binding.scope,Scope::Port(owner) if kind==Kind::Metadata && removed.contains(&owner));
            let removed_with_account=retire_parent && row.binding.scope==scope && row.binding.kind==Kind::EcholinkProxy;
            !(removed.contains(id) || removed_with_port || removed_with_account)
        });
        self.members.retain(|(id, _)| self.rows.contains_key(id));
        if kind == Kind::Metadata {
            let mut keys: BTreeMap<_, _> = self.ports.drain(..).collect();
            self.ports = requested
                .iter()
                .map(|id| (*id, keys.remove(id).expect("validated port")))
                .collect();
        } else if kind.is_named() {
            let mut keys: BTreeMap<_, _> = self
                .members
                .iter()
                .filter(|(id, _)| allowed.contains(id))
                .cloned()
                .collect();
            let mut order = requested.iter();
            for entry in self
                .members
                .iter_mut()
                .filter(|(id, _)| allowed.contains(id))
            {
                let id = *order.next().expect("validated collection order");
                *entry = (id, keys.remove(&id).expect("validated named member"));
            }
        }
        Ok(())
    }

    pub fn replace(&mut self, binding: Binding, fields: Map<String, Value>) -> Result<(), Fault> {
        let mut envelope = if binding.kind == Kind::Event {
            Value::Object(fields)
        } else {
            json!({"configuration":fields})
        };
        envelope["id"] = json!(binding.id.to_string());
        envelope["kind"] = json!(binding.kind.as_str());
        let key = if binding.kind == Kind::Metadata {
            self.ports.iter()
        } else {
            self.members.iter()
        }
        .find(|(id, _)| *id == binding.id)
        .map(|(_, key)| key.as_str());
        if let Some(key) = key {
            envelope["key"] = json!(key);
        }
        let bytes = serde_json::to_vec(&envelope).map_err(|_| Fault::Invalid)?;
        let row = self.rows.get_mut(&binding.id).ok_or(Fault::Missing)?;
        if row.envelope.as_deref() != Some(&bytes) {
            let hash = ContentHash::from_bytes(artifact_sha256(&bytes));
            row.reference = Some(ObjectReference::new(fresh()?.uuid().into(), hash));
            row.envelope = Some(Cow::Owned(bytes));
        }
        Ok(())
    }

    pub(super) fn section_fields(&self, binding: Binding) -> Result<Map<String, Value>, Fault> {
        let row = self.rows.get(&binding.id).ok_or(Fault::Missing)?;
        let Some(bytes) = row.envelope.as_deref() else {
            return Ok(Map::new());
        };
        let value = rptadv_json::decode_value(bytes).map_err(|_| Fault::Invalid)?;
        value["configuration"]
            .as_object()
            .cloned()
            .ok_or(Fault::Invalid)
    }

    /// Move pre-rename physical selectors into their new persisted vocabulary.
    pub fn migrate_radio_interface(&mut self) -> Result<bool, Fault> {
        let mut changes = Vec::new();
        for row in self.rows.values().filter(|row| {
            matches!(
                row.binding.kind,
                Kind::Interface
                    | Kind::RxSignaling
                    | Kind::TxSignaling
                    | Kind::Sensor
                    | Kind::Input
                    | Kind::Output
            )
        }) {
            let Some(envelope) = row.envelope.as_deref() else {
                continue;
            };
            let mut bytes = rptadv_json::decode_value(envelope).map_err(|_| Fault::Storage)?;
            let fields = bytes
                .get_mut("configuration")
                .and_then(Value::as_object_mut)
                .ok_or(Fault::Storage)?;
            if rename_radio_selectors(row.binding.kind, fields) {
                changes.push((row.binding, std::mem::take(fields)));
            }
        }
        let changed = !changes.is_empty();
        for (binding, fields) in changes {
            self.replace(binding, fields)?;
        }
        Ok(changed)
    }

    pub fn manifest(&self, revision: Id) -> Result<PublicManifest, Fault> {
        let name = revision.to_string();
        PublicManifest::with_members(
            name.parse().map_err(|_| Fault::Invalid)?,
            name.parse().map_err(|_| Fault::Invalid)?,
            self.site,
            &self.ports,
            self.rows.values().map(|r| (r.binding, r.reference.clone())),
            &self.members,
        )
        .map_err(|_| Fault::Conflict)
    }

    pub fn assemble<'m>(
        &self,
        manifest: &'m PublicManifest,
    ) -> Result<ModularCandidate<'m>, Fault> {
        let captures = self
            .rows
            .values()
            .filter_map(|r| {
                Some(CapturedResource {
                    binding: r.binding,
                    json: r.envelope.as_deref()?,
                })
            })
            .collect::<Vec<_>>();
        ModularCandidate::assemble(manifest.registry(), &captures).map_err(|error| {
            match error.problem {
                CandidateProblem::MultiplePortsDisabled => Fault::Conflict,
                _ => Fault::Invalid,
            }
        })
    }

    pub fn changed(&self) -> Vec<(Id, &[u8])> {
        self.rows
            .iter()
            .filter_map(|(id, r)| match &r.envelope {
                Some(Cow::Owned(bytes)) => Some((*id, bytes.as_slice())),
                _ => None,
            })
            .collect()
    }
}

fn rename_radio_selectors(kind: Kind, fields: &mut Map<String, Value>) -> bool {
    let paths: &[(&str, &str, &str)] = match kind {
        Kind::Interface => &[("/audio/backend", "sound_chip", "radio_interface")],
        Kind::RxSignaling => &[
            ("/squelch/source", "sound_chip_gpio", "radio_interface_gpio"),
            ("/ctcss/source", "sound_chip_gpio", "radio_interface_gpio"),
        ],
        Kind::TxSignaling => &[
            ("/ptt/source", "sound_chip_gpio", "radio_interface_gpio"),
            (
                "/ctcss/output/source",
                "sound_chip_gpio",
                "radio_interface_gpio",
            ),
            (
                "/dcs/output/source",
                "sound_chip_gpio",
                "radio_interface_gpio",
            ),
        ],
        Kind::Input | Kind::Output | Kind::Sensor => {
            &[("/source/type", "sound_chip_gpio", "radio_interface_gpio")]
        }
        _ => return false,
    };
    let mut value = Value::Object(std::mem::take(fields));
    let mut changed = false;
    for &(path, from, to) in paths {
        if let Some(field) = value.pointer_mut(path)
            && field.as_str() == Some(from)
        {
            *field = json!(to);
            changed = true;
        }
    }
    *fields = value
        .as_object_mut()
        .map(std::mem::take)
        .expect("configuration object");
    changed
}

#[cfg(test)]
mod radio_interface_migration {
    use super::*;

    #[test]
    fn radio_interface_migration_leaves_empty_registered_sections_unmaterialized() {
        let site: Id = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let id: Id = "00000000-0000-4000-8000-000000000002".parse().unwrap();
        let mut graph = Graph {
            site,
            ports: Vec::new(),
            members: Vec::new(),
            rows: BTreeMap::from([(
                id,
                Row {
                    binding: Binding {
                        id,
                        scope: Scope::Site(site),
                        kind: Kind::RxSignaling,
                    },
                    reference: None,
                    envelope: None,
                },
            )]),
        };
        assert!(!graph.migrate_radio_interface().unwrap());
        assert!(graph.changed().is_empty());
        assert!(graph.rows.contains_key(&id));
    }

    #[test]
    fn migrates_only_the_physical_schema_fields_once() {
        for (kind, mut fields, desired) in [
            (
                Kind::Interface,
                json!({"audio":{"backend":"sound_chip","device_identifier":"sound_chip"},"serial":{"device":"sound_chip"}}),
                json!({"audio":{"backend":"radio_interface","device_identifier":"sound_chip"},"serial":{"device":"sound_chip"}}),
            ),
            (
                Kind::RxSignaling,
                json!({"squelch":{"source":"sound_chip_gpio","pin":[1],"inverted":true},"ctcss":{"source":"dsp"}}),
                json!({"squelch":{"source":"radio_interface_gpio","pin":[1],"inverted":true},"ctcss":{"source":"dsp"}}),
            ),
            (
                Kind::TxSignaling,
                json!({"ptt":{"source":"sound_chip_gpio"},"ctcss":{"output":{"source":"sound_chip_gpio"}},"dcs":{"output":{"source":"parallel"}}}),
                json!({"ptt":{"source":"radio_interface_gpio"},"ctcss":{"output":{"source":"radio_interface_gpio"}},"dcs":{"output":{"source":"parallel"}}}),
            ),
            (
                Kind::Output,
                json!({"source":{"type":"sound_chip_gpio","device":"sound_chip_gpio"}}),
                json!({"source":{"type":"radio_interface_gpio","device":"sound_chip_gpio"}}),
            ),
        ] {
            assert!(rename_radio_selectors(
                kind,
                fields.as_object_mut().unwrap()
            ));
            assert_eq!(fields, desired);
            assert!(!rename_radio_selectors(
                kind,
                fields.as_object_mut().unwrap()
            ));
        }
        let mut announcement = json!({"content":"sound_chip_gpio"});
        assert!(!rename_radio_selectors(
            Kind::Announcement,
            announcement.as_object_mut().unwrap()
        ));
        assert_eq!(announcement["content"], "sound_chip_gpio");
    }
}

#[cfg(test)]
mod factory_profile_tests {
    use super::super::factory_defaults::PortProfile;
    use super::*;

    #[test]
    fn commissioning_profiles_use_the_reserved_id_and_resolve_both_audio_paths() {
        use crate::commissioning::{
            CosSource, CtcssSource, Mode, Settings, ToneFamily, ToneOutput,
        };
        use rpt_advanced_core::config::resources::profiles::radio::{
            DuplexMode, OutputRoute, SignalSource,
        };
        let site = fresh().unwrap();
        let mut graph = Graph {
            site,
            ports: Vec::new(),
            members: Vec::new(),
            rows: BTreeMap::new(),
        };
        let metadata = graph
            .insert(Binding {
                id: site,
                scope: Scope::Site(site),
                kind: Kind::Metadata,
            })
            .unwrap();
        assert!(graph.section_fields(metadata).unwrap().is_empty());
        graph
            .replace(
                metadata,
                json!({"name":"Repeater","inherit_from":null})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        let id = fresh().unwrap();
        let hardware = crate::management::commissioning::fixture_hardware();
        let settings = Settings {
            name: "Hilltop repeater".into(),
            callsign: "n0call".into(),
            mode: Mode::Repeater,
            tone_family: ToneFamily::Ctcss,
            rx_tone_enabled: true,
            tx_tone_enabled: true,
            tone_output: ToneOutput::B,
            cos_source: CosSource::Hardware,
            cos_pin: Some("3".into()),
            cos_inverted: true,
            rx_ctcss_source: CtcssSource::External,
            rx_ctcss_inverted: false,
            deemphasis: false,
            squelch_level: 844,
            rx_gain_db: -2.0,
            dtmf_gain_db: 3.0,
            ctcss_gain_db: 4.0,
            ptt_pin: Some("4".into()),
            ..Settings::default()
        };
        crate::management::commissioning::stage_sections(
            &mut graph, id, &settings, &hardware, None,
        )
        .unwrap();
        let manifest = graph.manifest(fresh().unwrap()).unwrap();
        let candidate = graph.assemble(&manifest).unwrap();
        let profiles = candidate.resolve_radio_profiles().unwrap();
        let profile = profiles.port(id).unwrap();
        assert_eq!(profile.metadata.callsign, "N0CALL");
        assert_eq!(profile.interface.audio.device_identifier, "1-1");
        assert_eq!(profile.general.duplex_mode, DuplexMode::Full);
        assert_eq!(profile.signals.tx.ptt.source, SignalSource::SoundChipGpio);
        assert_eq!(
            profile.tx_audio.routes,
            [OutputRoute::Voice, OutputRoute::Tone]
        );
        assert!(!profile.rx_audio.deemphasis.enabled);
        assert_eq!(profile.rx_audio.input_gain_db, -2.0);
        assert_eq!(profile.signals.rx.squelch.level, 844);
        assert_eq!(profile.signals.rx.squelch.binding.pins.len(), 1);
        assert!(profile.signals.rx.squelch.binding.inverted);
        assert!(profile.signals.rx.ctcss.binding.pins.is_empty());
        assert!(!profile.signals.rx.ctcss.binding.inverted);
        assert_eq!(profile.signals.rx.dtmf_gain_db, 3.0);
        assert_eq!(profile.signals.rx.ctcss.gain_db, 4.0);
        assert!(profile.signals.tx.ctcss.enabled);
        assert!(!profile.signals.tx.dcs.enabled);
        assert!(profile.processing.voice_telemetry.is_some());
        let repeater =
            crate::management::commissioning::seed_existing(&mut Settings::default(), profile);
        assert_eq!(repeater.settings.mode, Mode::Repeater);
        assert_eq!(repeater.settings.tone_output, ToneOutput::B);
        assert!(
            candidate
                .registry()
                .port_keys()
                .any(|(key, port)| port == id && key.as_str().starts_with("hilltop-repeater-"))
        );

        let scope = Scope::Port(id);
        let general = graph.slot(scope, Kind::Radio).unwrap();
        let mut station = graph.section_fields(general).unwrap();
        station.remove("duplex_mode");
        station.insert(
            "parrot".into(),
            json!({"enabled":true,"unlinked_only":false}),
        );
        graph.replace(general, station.clone()).unwrap();

        let signal = graph.slot(scope, Kind::RxSignaling).unwrap();
        let mut rx = graph.section_fields(signal).unwrap();
        rx.insert("vad".into(), json!({"enabled":true}));
        graph.replace(signal, rx.clone()).unwrap();

        let audio = graph.slot(scope, Kind::TxAudio).unwrap();
        let mut tx = graph.section_fields(audio).unwrap();
        tx.insert("output_a_assignment".into(), json!("disabled"));
        tx.insert("output_b_assignment".into(), json!("voice"));
        tx.insert(
            "processing".into(),
            json!({"peak_limiter":{"enabled":false,"ceiling_dbfs":-7.0}}),
        );
        graph.replace(audio, tx.clone()).unwrap();

        let tx_signaling = graph.slot(scope, Kind::TxSignaling).unwrap();
        let mut signal_fields = graph.section_fields(tx_signaling).unwrap();
        signal_fields.get_mut("ctcss").unwrap()["enabled"] = json!(false);
        graph.replace(tx_signaling, signal_fields).unwrap();

        let interface = graph.slot(scope, Kind::Interface).unwrap();
        let mut binding = graph.section_fields(interface).unwrap();
        binding.get_mut("audio").unwrap()["device_identifier"] = json!("1-3");
        graph.replace(interface, binding.clone()).unwrap();

        let manifest = graph.manifest(fresh().unwrap()).unwrap();
        let candidate = graph.assemble(&manifest).unwrap();
        let profiles = candidate.resolve_radio_profiles().unwrap();
        let initial = crate::management::commissioning::seed_existing(
            &mut Settings::default(),
            profiles.port(id).unwrap(),
        );
        assert_eq!(initial.settings.mode, Mode::Simplex);
        assert_eq!(initial.settings.tone_output, ToneOutput::SharedB);
        let settings = Settings {
            rx_gain_db: -1.0,
            ..initial.settings.clone()
        };
        let mut hardware = hardware;
        hardware.interface.get_mut("audio").unwrap()["output_a_gain_db"] = json!(-3.0);
        let stage_mixer = |graph: &mut Graph<'_>| {
            crate::management::commissioning::stage_sections(
                graph,
                id,
                &settings,
                &hardware,
                Some(&initial),
            )
        };
        assert_eq!(
            with_next_test_identity(Err(Fault::Storage), || stage_mixer(&mut graph)),
            Err(Fault::Storage)
        );
        assert!(
            graph
                .manifest(fresh().unwrap())
                .unwrap()
                .same_configuration(&manifest)
        );
        assert_eq!(graph.section_fields(interface).unwrap(), binding);
        stage_mixer(&mut graph).unwrap();
        assert_eq!(graph.section_fields(general).unwrap(), station);
        assert_eq!(graph.section_fields(signal).unwrap(), rx);
        assert_eq!(graph.section_fields(audio).unwrap(), tx);
        binding.get_mut("audio").unwrap()["output_a_gain_db"] = json!(-3.0);
        assert_eq!(graph.section_fields(interface).unwrap(), binding);
        let mut incomplete_hardware = hardware.clone();
        incomplete_hardware
            .interface
            .insert("audio".into(), Value::Null);
        crate::management::commissioning::stage_sections(
            &mut graph,
            id,
            &settings,
            &incomplete_hardware,
            Some(&initial),
        )
        .unwrap();
        assert_eq!(graph.section_fields(interface).unwrap(), binding);
        let rx_audio = graph.slot(scope, Kind::RxAudio).unwrap();
        assert_eq!(
            graph.section_fields(rx_audio).unwrap()["input_gain_db"],
            -1.0
        );

        let mut settings = settings;
        settings.set_tone_families(settings.receive_tone_family(), ToneFamily::Ctcss);
        crate::management::commissioning::stage_sections(
            &mut graph,
            id,
            &settings,
            &hardware,
            Some(&initial),
        )
        .unwrap();
        tx.insert("output_b_assignment".into(), json!("composite"));
        assert_eq!(graph.section_fields(audio).unwrap(), tx);
        let shared_manifest = graph.manifest(fresh().unwrap()).unwrap();
        let shared = graph.assemble(&shared_manifest).unwrap();
        let profiles = shared.resolve_radio_profiles().unwrap();
        let reopened = crate::management::commissioning::seed_existing(
            &mut Settings::default(),
            profiles.port(id).unwrap(),
        );
        assert_eq!(reopened.settings.tone_output, ToneOutput::SharedB);
        assert_eq!(
            serde_json::to_value(reopened.settings.tone_output).unwrap(),
            "shared_b"
        );

        settings.mode = Mode::SimplexRepeater;
        settings.tone_output = ToneOutput::A;
        crate::management::commissioning::stage_sections(
            &mut graph,
            id,
            &settings,
            &hardware,
            Some(&initial),
        )
        .unwrap();
        station.insert(
            "parrot".into(),
            json!({"enabled":true,"unlinked_only":true}),
        );
        assert_eq!(graph.section_fields(general).unwrap(), station);
        tx.insert("output_a_assignment".into(), json!("tone"));
        tx.insert("output_b_assignment".into(), json!("voice"));
        assert_eq!(graph.section_fields(audio).unwrap(), tx);

        let manifest = graph.manifest(fresh().unwrap()).unwrap();
        let candidate = graph.assemble(&manifest).unwrap();
        let profiles = candidate.resolve_radio_profiles().unwrap();
        let simplex_repeater = crate::management::commissioning::seed_existing(
            &mut Settings::default(),
            profiles.port(id).unwrap(),
        );
        assert_eq!(simplex_repeater.settings.mode, Mode::SimplexRepeater);
        assert_eq!(simplex_repeater.settings.tone_output, ToneOutput::A);
        let mut settings = Settings {
            mode: Mode::Simplex,
            cos_pin: None,
            ptt_pin: None,
            tx_dcs_code: "023I".into(),
            tx_signaling_level_dbfs: -25.0,
            ..simplex_repeater.settings.clone()
        };
        settings.set_tone_families(settings.receive_tone_family(), ToneFamily::Dcs);
        crate::management::commissioning::stage_sections(
            &mut graph,
            id,
            &settings,
            &hardware,
            Some(&simplex_repeater),
        )
        .unwrap();
        let new_radio = graph.section_fields(general).unwrap();
        assert_eq!(
            new_radio["parrot"],
            json!({"enabled":false,"unlinked_only":false})
        );
        let new_rx = graph.section_fields(signal).unwrap();
        assert_eq!(new_rx["squelch"]["pin"], json!([]));
        let new_tx = graph.section_fields(tx_signaling).unwrap();
        assert_eq!(new_tx["ptt"]["pin"], json!([]));
        assert_eq!(new_tx["dcs"]["level_dbfs"], -25.0);
        assert_ne!(new_tx["ctcss"]["level_dbfs"], -25.0);

        let manifest = graph.manifest(fresh().unwrap()).unwrap();
        let candidate = graph.assemble(&manifest).unwrap();
        let profiles = candidate.resolve_radio_profiles().unwrap();
        let dcs = crate::management::commissioning::seed_existing(
            &mut Settings::default(),
            profiles.port(id).unwrap(),
        );
        assert_eq!(dcs.settings.transmit_tone_family(), ToneFamily::Dcs);
        assert_eq!(dcs.settings.tx_signaling_level_dbfs, -25.0);
        assert_eq!(dcs.settings.tx_dcs_code, "023I");
        let refined = Settings {
            tx_signaling_level_dbfs: -23.0,
            rx_ctcss_source: CtcssSource::Dsp,
            callsign: "W1XYZ".into(),
            ..dcs.settings.clone()
        };
        crate::management::commissioning::stage_sections(
            &mut graph,
            id,
            &refined,
            &hardware,
            Some(&dcs),
        )
        .unwrap();
        let refined_tx = graph.section_fields(tx_signaling).unwrap();
        assert_eq!(refined_tx["dcs"]["level_dbfs"], -23.0);
        assert_eq!(refined_tx["ctcss"], new_tx["ctcss"]);
        let refined_rx = graph.section_fields(signal).unwrap();
        assert_eq!(refined_rx["ctcss"]["source"], "dsp");
        assert_eq!(
            refined_rx["ctcss"]["tones_hz"],
            json!([refined.rx_ctcss_hz])
        );
        let metadata = graph.slot(scope, Kind::Metadata).unwrap();
        assert_eq!(graph.section_fields(metadata).unwrap()["callsign"], "W1XYZ");

        let duplex = Settings {
            mode: Mode::Repeater,
            ..dcs.settings.clone()
        };
        crate::management::commissioning::stage_sections(
            &mut graph,
            id,
            &duplex,
            &hardware,
            Some(&dcs),
        )
        .unwrap();
        assert_eq!(
            graph.section_fields(general).unwrap()["duplex_mode"],
            "full"
        );
        let simplex = Settings {
            mode: Mode::Simplex,
            ..repeater.settings.clone()
        };
        crate::management::commissioning::stage_sections(
            &mut graph,
            id,
            &simplex,
            &hardware,
            Some(&repeater),
        )
        .unwrap();
        assert_eq!(
            graph.section_fields(general).unwrap()["duplex_mode"],
            "half"
        );

        let fresh_port = fresh().unwrap();
        assert!(matches!(
            crate::management::commissioning::stage_sections(
                &mut graph,
                fresh_port,
                &settings,
                &hardware,
                Some(&repeater),
            ),
            Err(Fault::Conflict)
        ));
        let simplex_repeater = Settings {
            name: "".into(),
            mode: Mode::SimplexRepeater,
            ..settings
        };
        assert!(matches!(
            crate::management::commissioning::stage_sections(
                &mut graph,
                id,
                &simplex_repeater,
                &hardware,
                None,
            ),
            Err(Fault::Conflict)
        ));
        crate::management::commissioning::stage_sections(
            &mut graph,
            fresh_port,
            &simplex_repeater,
            &hardware,
            None,
        )
        .unwrap();
        let fresh_scope = Scope::Port(fresh_port);
        let general = graph.slot(fresh_scope, Kind::Radio).unwrap();
        let metadata = graph.slot(fresh_scope, Kind::Metadata).unwrap();
        assert_eq!(
            graph.section_fields(general).unwrap()["parrot"],
            json!({"enabled":true,"unlinked_only":true})
        );
        assert_eq!(
            graph.section_fields(metadata).unwrap()["name"],
            "Radio setup"
        );

        let missing_catalog = std::env::temp_dir().join(fresh().unwrap().to_string());
        let result =
            super::super::factory_defaults::with_test_catalog_path(&missing_catalog, || {
                crate::management::commissioning::stage_sections(
                    &mut graph,
                    fresh().unwrap(),
                    &simplex_repeater,
                    &hardware,
                    None,
                )
            });
        assert_eq!(result, Err(Fault::Unavailable));
    }

    #[test]
    fn commissioning_radioless_persists_gpio_microphone_and_speaker_audio() {
        use crate::commissioning::{
            AudioPair, Capabilities, CosSource, Interface, Mode, PortHardware, PresetId, Settings,
            ToneFamily, ToneOutput,
        };
        use crate::management::commissioning::stage_sections;
        use rpt_advanced_core::config::resources::profiles::radio::{
            AudioBackend, DuplexMode, OutputRoute, SignalSource,
        };

        for (preset, playback_channels, inverted, routes) in [
            (
                PresetId::AllScanRadioless,
                1,
                true,
                [OutputRoute::Voice, OutputRoute::Voice],
            ),
            (
                PresetId::ClearRls,
                2,
                false,
                [OutputRoute::Voice, OutputRoute::Disabled],
            ),
        ] {
            let site = fresh().unwrap();
            let id = fresh().unwrap();
            let mut graph = Graph {
                site,
                ports: Vec::new(),
                members: Vec::new(),
                rows: BTreeMap::new(),
            };
            let metadata = graph
                .insert(Binding {
                    id: site,
                    scope: Scope::Site(site),
                    kind: Kind::Metadata,
                })
                .unwrap();
            graph
                .replace(
                    metadata,
                    json!({"name":"Test site","inherit_from":null})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap();

            let topology = "1-2.3";
            let hardware = PortHardware {
                sa818_restore: None,
                selected: Interface {
                    id: format!("usb:{topology}"),
                    label: preset.describe().name.into(),
                    available: true,
                    device_identifier: topology.into(),
                    serial: None,
                    location: Some(topology.into()),
                    audio: Some(AudioPair {
                        alsa_card: 1,
                        capture_index: 3,
                        playback_index: 4,
                        capture_channels: 1,
                        playback_channels,
                    }),
                    // Generic USB GPIO detection must not make this preset an RF actuator.
                    capabilities: Capabilities {
                        cos: true,
                        ptt: true,
                        ..Capabilities::default()
                    },
                    control_pins: Vec::new(),
                    usb_identity: None,
                    presets: vec![preset.describe()],
                    recommended_preset: Some(preset),
                    selected_preset: Some(preset),
                    control_note: None,
                },
                interface: json!({
                    "audio": {
                        "backend":"radio_interface", "device_selection":"exact",
                        "device_identifier":topology, "input_device_channels":1,
                        "output_device_channels":playback_channels
                    },
                    "gpio": {"wiring_profile":preset.wiring()}
                })
                .as_object()
                .unwrap()
                .clone(),
            };
            let mut settings = Settings {
                name: "Local console".into(),
                ..Settings::default()
            };
            preset.seed(&mut settings);
            settings.ptt_pin = Some("3".into());
            let invalid_settings = [
                Settings {
                    mode: Mode::Repeater,
                    ..settings.clone()
                },
                Settings {
                    cos_source: CosSource::Dsp,
                    ..settings.clone()
                },
                Settings {
                    deemphasis: true,
                    ..settings.clone()
                },
                Settings {
                    tx_preemphasis: true,
                    ..settings.clone()
                },
                Settings {
                    tone_output: ToneOutput::B,
                    ..settings.clone()
                },
                Settings {
                    tone_family: ToneFamily::Ctcss,
                    rx_tone_enabled: true,
                    ..settings.clone()
                },
                Settings {
                    tone_family: ToneFamily::Dcs,
                    tx_tone_enabled: true,
                    ..settings.clone()
                },
            ];
            for invalid in &invalid_settings {
                assert_eq!(
                    stage_sections(&mut graph, id, invalid, &hardware, None),
                    Err(Fault::Invalid)
                );
                assert!(graph.ports.is_empty());
            }
            stage_sections(&mut graph, id, &settings, &hardware, None).unwrap();

            let manifest = graph.manifest(fresh().unwrap()).unwrap();
            let candidate = graph.assemble(&manifest).unwrap();
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let profile = profiles.port(id).unwrap();
            for kind in [
                Kind::Interface,
                Kind::RxAudio,
                Kind::RxSignaling,
                Kind::TxAudio,
                Kind::TxSignaling,
            ] {
                let binding = candidate.registry().binding(Scope::Port(id), kind).unwrap();
                assert!(manifest.reference(binding.id).is_some(), "{kind:?}");
            }
            assert_eq!(profile.interface.audio.backend, AudioBackend::SoundChip);
            assert_eq!(profile.interface.audio.device_identifier, topology);
            assert_eq!(
                profile.interface.audio.output_device_channels,
                playback_channels
            );
            assert_eq!(profile.general.duplex_mode, DuplexMode::Half);
            let rx = &profile.signals.rx;
            let tx = &profile.signals.tx;
            assert!(rx.squelch.enabled);
            assert_eq!(rx.squelch.binding.source, SignalSource::SoundChipGpio);
            assert_eq!(rx.squelch.binding.inverted, inverted);
            assert!(rx.squelch.binding.pins.is_empty());
            assert!(!rx.vad_enabled);
            assert_eq!(tx.ptt.source, SignalSource::NoActuator);
            assert!(tx.ptt.pins.is_empty());
            assert!(!tx.ptt.inverted);
            assert!(!rx.ctcss.enabled && !rx.dcs.enabled && !tx.ctcss.enabled && !tx.dcs.enabled);
            assert!(profile.rx_audio.enabled && profile.tx_audio.enabled);
            assert!(!profile.rx_audio.deemphasis.enabled && !profile.tx_audio.preemphasis.enabled);
            assert_eq!(profile.tx_audio.routes, routes);

            let saved =
                crate::management::commissioning::seed_existing(&mut Settings::default(), profile);
            for invalid in &invalid_settings {
                assert_eq!(
                    stage_sections(&mut graph, id, invalid, &hardware, Some(&saved)),
                    Err(Fault::Invalid)
                );
            }
            let calibrated = Settings {
                rx_gain_db: 3.0,
                ..saved.settings.clone()
            };
            stage_sections(&mut graph, id, &calibrated, &hardware, Some(&saved)).unwrap();
            let rx_audio = graph.slot(Scope::Port(id), Kind::RxAudio).unwrap();
            assert_eq!(
                graph.section_fields(rx_audio).unwrap()["input_gain_db"],
                3.0
            );
        }
    }

    #[test]
    fn network_hub_seeds_a_virtual_interface_without_the_factory_catalog() {
        use super::super::factory_defaults::{PortProfile, with_test_catalog_path};

        let site = fresh().unwrap();
        let mut graph = Graph {
            site,
            ports: Vec::new(),
            members: Vec::new(),
            rows: BTreeMap::new(),
        };
        let port = graph.create_port(PortKey::new("network"), None).unwrap();
        let absent = std::env::temp_dir().join(fresh().unwrap().to_string());
        with_test_catalog_path(&absent, || {
            graph
                .seed_port(port.scope, PortProfile::NetworkHub, true)
                .unwrap();
        });
        let binding = graph.slot(port.scope, Kind::Interface).unwrap();
        assert_eq!(
            graph.section_fields(binding).unwrap()["audio"]["backend"],
            "network_hub"
        );
        assert!(graph.members(port.scope, Kind::Identifier).is_empty());
    }

    #[test]
    fn first_port_profiles_resolve_without_a_copied_identity_or_output() {
        use rpt_advanced_core::config::resources::profiles::radio::{DuplexMode, SignalSource};

        let site = fresh().unwrap();
        let owner = Scope::Site(site);
        for (profile, duplex, hang_ms, settle_ms) in [
            (PortProfile::Simplex, DuplexMode::Half, 0, 0),
            (PortProfile::Repeater, DuplexMode::Full, 5_000, 0),
            (PortProfile::Sa818Simplex, DuplexMode::Half, 0, 750),
            (PortProfile::UsbSimplex, DuplexMode::Half, 0, 0),
            (PortProfile::UsbRepeater, DuplexMode::Full, 5_000, 0),
        ] {
            let mut graph = Graph {
                site,
                ports: Vec::new(),
                members: Vec::new(),
                rows: BTreeMap::new(),
            };
            let metadata = graph
                .insert(Binding {
                    id: site,
                    scope: owner,
                    kind: Kind::Metadata,
                })
                .unwrap();
            graph
                .replace(
                    metadata,
                    json!({"name":"Repeater","inherit_from":null})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap();
            let catalog = super::super::factory_defaults::Catalog::load().unwrap();
            for (kind, fields) in catalog.site_sections() {
                let binding = graph.ensure_section(owner, kind).unwrap();
                graph
                    .replace(binding, fields.as_object().unwrap().clone())
                    .unwrap();
            }
            let port = graph
                .create(owner, Kind::Metadata, Some(PortKey::new("radio")))
                .unwrap();
            graph
                .replace(
                    port,
                    json!({"name":"Radio","inherit_from":"site"})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap();
            graph.seed_port(port.scope, profile, false).unwrap();
            assert!(graph.members(port.scope, Kind::Identifier).is_empty());
            let manifest = graph.manifest(fresh().unwrap()).unwrap();

            assert_eq!(
                with_next_test_id(port.id, || {
                    graph.create(port.scope, Kind::Macro, Some(PortKey::new("macro")))
                }),
                Err(Fault::Conflict)
            );
            assert!(
                graph
                    .manifest(fresh().unwrap())
                    .unwrap()
                    .same_configuration(&manifest)
            );

            let candidate = graph.assemble(&manifest).unwrap();
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let effective = profiles.port(port.id).unwrap();
            assert_eq!(effective.general.duplex_mode, duplex);
            assert_eq!(effective.signals.tx.hang_ms, hang_ms);
            assert_eq!(effective.signals.tx.settle_ms, settle_ms);
            assert_eq!(effective.signals.tx.settle_grace_ms, 10000);
            assert_eq!(effective.signals.tx.ptt.source, SignalSource::NoActuator);
            let usb = matches!(profile, PortProfile::UsbSimplex | PortProfile::UsbRepeater);
            assert_eq!(
                effective.signals.rx.squelch.binding.source,
                if usb {
                    SignalSource::SoundChipGpio
                } else {
                    SignalSource::Dsp
                }
            );
            assert_eq!(effective.signals.rx.squelch.binding.inverted, usb);
            assert!(effective.signals.rx.squelch.binding.pins.is_empty());
            assert!(effective.signals.rx.squelch.enabled);
            if usb {
                assert!(!effective.signals.rx.vad_enabled);
            }
            assert!(!effective.signals.rx.ctcss.enabled);
            assert!(!effective.signals.tx.ctcss.enabled);
            assert!(!effective.signals.rx.dcs.enabled);
            assert!(!effective.signals.tx.dcs.enabled);
            assert!(effective.signals.rx.ctcss.binding.pins.is_empty());
            assert_eq!(effective.signals.rx.ctcss.binding.inverted, usb);
            assert_eq!(effective.rx_audio.deemphasis.enabled, !usb);
            assert_eq!(effective.tx_audio.preemphasis.enabled, !usb);
            let audio = &effective.interface.audio;
            assert!(audio.device_identifier.is_empty() && audio.usb_serial.is_empty());
            assert_eq!(
                (
                    audio.input_gain_db,
                    audio.output_a_gain_db,
                    audio.output_b_gain_db
                ),
                (None, None, None)
            );

            let roles = &effective.processing;
            let rx = roles.local.as_ref().unwrap().public_fields();
            let tx = roles.voice_telemetry.as_ref().unwrap().public_fields();
            let peer = roles.link.as_ref().unwrap().public_fields();
            assert_eq!(
                rx["bandpass"],
                json!({"enabled":true,"highpass_hz":50.0,"lowpass_hz":6000.0})
            );
            assert_eq!(
                tx["bandpass"],
                json!({"enabled":true,"highpass_hz":300.0,"lowpass_hz":3000.0})
            );
            assert_eq!(rx["ctcss_filter"]["mode"], "notch");
            for role in [&rx, &tx, &peer] {
                assert_eq!(role["input_gain_db"].as_f64(), Some(0.0));
                assert_eq!(role["output_gain_db"].as_f64(), Some(0.0));
                assert_eq!(role["agc"]["target_lufs"].as_f64(), Some(-23.0));
                assert_eq!(role["peak_limiter"]["enabled"], true);
                assert_eq!(role["peak_limiter"]["ceiling_dbfs"].as_f64(), Some(-10.5));
                assert_eq!(role["compressor"]["enabled"], false);
                assert_eq!(role["multiband_limiter"]["enabled"], false);
                for band in ["low", "mid", "high"] {
                    assert_eq!(role["equalizer"][band]["gain_db"].as_f64(), Some(0.0));
                    assert_eq!(
                        role["compressor"][band]["threshold_dbfs"].as_f64(),
                        Some(-24.0)
                    );
                    assert_eq!(
                        role["compressor"][band]["makeup_gain_db"].as_f64(),
                        Some(5.0)
                    );
                    assert_eq!(
                        role["multiband_limiter"][band]["threshold_dbfs"].as_f64(),
                        Some(-10.5)
                    );
                }
            }
            assert!(effective.metadata.callsign.is_empty());
            assert!(graph.slot(port.scope, Kind::Allstarlink).is_none());
            assert!(graph.slot(port.scope, Kind::Echolink).is_none());
            assert!(graph.slot(port.scope, Kind::PhonePatch).is_none());
        }
    }

    #[test]
    fn factory_identifier_has_one_callsign_and_preserves_existing_messages() {
        use super::super::factory_defaults::PortProfile;
        for (custom_kind, other_port, suppresses) in [
            (None, false, false),
            (Some(Kind::Identifier), false, true),
            (Some(Kind::Message), false, false),
            (Some(Kind::Courtesy), false, false),
            (Some(Kind::Message), true, false),
        ] {
            let site = fresh().unwrap();
            let scope = Scope::Site(site);
            let mut graph = Graph {
                site,
                ports: Vec::new(),
                members: Vec::new(),
                rows: BTreeMap::new(),
            };
            let custom_scope = if other_port {
                graph
                    .create(scope, Kind::Metadata, Some(PortKey::new("other-port")))
                    .unwrap()
                    .scope
            } else {
                scope
            };
            let custom = custom_kind.map(|kind| {
                let key = if kind == Kind::Identifier {
                    "custom"
                } else {
                    "factory-station-callsign-morse"
                };
                let extra = graph
                    .create(custom_scope, kind, Some(PortKey::new(key)))
                    .unwrap();
                graph
                    .replace(
                        extra,
                        json!({"content":"Custom"}).as_object().unwrap().clone(),
                    )
                    .unwrap();
                extra
            });
            let port = graph
                .create(scope, Kind::Metadata, Some(PortKey::new("port")))
                .unwrap();
            let authored = custom.map(|b| graph.rows[&b.id].envelope.clone());
            graph
                .seed_port(port.scope, PortProfile::Simplex, true)
                .unwrap();
            assert_eq!(
                graph.members(port.scope, Kind::Identifier).len(),
                usize::from(!suppresses)
            );
            assert!(graph.members(port.scope, Kind::Message).is_empty());
            if !suppresses {
                let id = graph.members(port.scope, Kind::Identifier)[0];
                let body: Value =
                    serde_json::from_slice(graph.rows[&id].envelope.as_deref().unwrap()).unwrap();
                assert_eq!(body["configuration"]["content"], "{ $node-callsign }");
            }
            if let Some(b) = custom {
                assert_eq!(Some(graph.rows[&b.id].envelope.clone()), authored);
            }
        }
    }
    #[test]
    fn commissioning_older_catalog_without_station_id_or_ptt_still_seeds_the_port() {
        use super::super::factory_defaults::{PortProfile, with_test_catalog_path};
        use crate::commissioning::Settings;
        use crate::management::commissioning::{fixture_hardware, stage_sections};
        use rpt_advanced_core::config::resources::profiles::radio::SignalSource;
        use std::{fs, os::unix::fs::DirBuilderExt};

        let site = fresh().unwrap();
        let scope = Scope::Site(site);
        let dir = std::env::temp_dir().join(format!("rptadv-legacy-catalog-{site}"));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let path = dir.join("factory-defaults-v1.json");
        let mut catalog: Value =
            serde_json::from_str(include_str!("factory_defaults.fixture.json")).unwrap();
        assert!(
            catalog
                .as_object_mut()
                .unwrap()
                .remove("station_identifier")
                .is_some()
        );
        assert!(
            catalog["port"]["simplex"]["tx-signaling"]
                .as_object_mut()
                .unwrap()
                .remove("ptt")
                .is_some()
        );
        fs::write(&path, catalog.to_string()).unwrap();

        let mut graph = Graph {
            site,
            ports: Vec::new(),
            members: Vec::new(),
            rows: BTreeMap::new(),
        };
        let port = graph
            .create(scope, Kind::Metadata, Some(PortKey::new("port")))
            .unwrap();
        with_test_catalog_path(&path, || {
            graph.seed_port(port.scope, PortProfile::UsbSimplex, true)
        })
        .unwrap();
        assert!(graph.slot(port.scope, Kind::Radio).is_some());
        assert!(graph.members(port.scope, Kind::Identifier).is_empty());
        assert!(graph.members(port.scope, Kind::Message).is_empty());

        let mut graph = Graph {
            site,
            ports: Vec::new(),
            members: Vec::new(),
            rows: BTreeMap::new(),
        };
        let metadata = graph
            .insert(Binding {
                id: site,
                scope,
                kind: Kind::Metadata,
            })
            .unwrap();
        graph
            .replace(
                metadata,
                json!({"name":"Older site", "inherit_from":null})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        let id = fresh().unwrap();
        let settings = Settings {
            name: "Ordinary simplex".into(),
            ptt_pin: Some("4".into()),
            ptt_inverted: true,
            ..Settings::default()
        };
        with_test_catalog_path(&path, || {
            stage_sections(&mut graph, id, &settings, &fixture_hardware(), None)
        })
        .unwrap();
        let manifest = graph.manifest(fresh().unwrap()).unwrap();
        let profiles = graph
            .assemble(&manifest)
            .unwrap()
            .resolve_radio_profiles()
            .unwrap();
        let ptt = &profiles.port(id).unwrap().signals.tx.ptt;
        assert_eq!(ptt.source, SignalSource::SoundChipGpio);
        assert_eq!(ptt.pins, [4]);
        assert!(ptt.inverted);
    }
}
