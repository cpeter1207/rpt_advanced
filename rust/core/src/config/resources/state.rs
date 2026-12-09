//! Small format-1 state selector and bounded immutable publication journal.
use super::{
    ResourceResolution, ResourceWarning,
    candidate::ResourceId,
    catalog::{self, CatalogPath},
    decode_object,
    manifest::{ContentHash, LogicalRevision, ManifestId, ObjectReference, ObjectVersion},
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, str::FromStr};

/// Value-free structural failure. Invalid selecting metadata cannot default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidState;

impl std::fmt::Display for InvalidState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid state selector or publication journal")
    }
}
impl std::error::Error for InvalidState {}

type Fields = Map<String, Value>;
type Result<T> = std::result::Result<T, InvalidState>;

fn object(value: Value) -> Result<Fields> {
    match value {
        Value::Object(fields) => Ok(fields),
        _ => Err(InvalidState),
    }
}
fn take(fields: &mut Fields, name: &str) -> Result<Value> {
    fields.remove(name).ok_or(InvalidState)
}
fn parse<T: FromStr>(value: Value) -> Result<T> {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or(InvalidState)
}
fn field<T: FromStr>(fields: &mut Fields, name: &str) -> Result<T> {
    parse(take(fields, name)?)
}
fn identity(value: Value) -> Result<ResourceId> {
    let s = value.as_str().ok_or(InvalidState)?;
    let id: ResourceId = s.parse().map_err(|_| InvalidState)?;
    if id.to_string() != s {
        return Err(InvalidState);
    }
    Ok(id)
}
fn nullable<T>(value: Value, decode: impl FnOnce(Value) -> Result<T>) -> Result<Option<T>> {
    if value.is_null() {
        Ok(None)
    } else {
        decode(value).map(Some)
    }
}
fn extra(fields: Fields, warnings: &mut Vec<ResourceWarning>) {
    warnings.extend(std::iter::repeat_n(
        ResourceWarning::UnknownField,
        fields.len(),
    ));
}
fn root(bytes: &[u8]) -> Result<Fields> {
    let mut fields = decode_object(bytes).map_err(|_| InvalidState)?;
    if take(&mut fields, "format_version")?.as_u64() != Some(1) {
        return Err(InvalidState);
    }
    Ok(fields)
}

/// Trusted selection of one exact immutable manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManifestRef {
    /// Immutable manifest identifier.
    pub manifest: ManifestId,
    /// Logical configuration revision.
    pub revision: LogicalRevision,
    /// SHA-256 over exact bytes.
    pub sha256: ContentHash,
}
impl ManifestRef {
    fn value(&self) -> Value {
        json!({"manifest":self.manifest.as_str(),"revision":self.revision.as_str(),"sha256":self.sha256.hex()})
    }
    fn decode(v: Value, w: &mut Vec<ResourceWarning>) -> Result<Self> {
        let mut f = object(v)?;
        let item = Self {
            manifest: field(&mut f, "manifest")?,
            revision: field(&mut f, "revision")?,
            sha256: field(&mut f, "sha256")?,
        };
        extra(f, w);
        Ok(item)
    }
}
/// Historical result of attempting this desired revision; never an active process claim.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Activation {
    /// Owner confirmation is outstanding.
    Pending,
    /// Owner confirmed adoption.
    Confirmed,
    /// Activation failed with confirmed rollback.
    Failed,
    /// Explicit recovery is required after uncertain rollback.
    RecoveryRequired,
}
impl Activation {
    fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
            Self::Failed => "failed",
            Self::RecoveryRequired => "recovery_required",
        }
    }
    fn decode(v: Value) -> Result<Self> {
        match v.as_str() {
            Some("pending") => Ok(Self::Pending),
            Some("confirmed") => Ok(Self::Confirmed),
            Some("failed") => Ok(Self::Failed),
            Some("recovery_required") => Ok(Self::RecoveryRequired),
            _ => Err(InvalidState),
        }
    }
}
/// Selected immutable journal in this store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JournalRef {
    /// Publication identity.
    pub id: ResourceId,
    /// SHA-256 over exact bytes.
    pub sha256: ContentHash,
}

/// Maximum explicit physical recovery roots in one state selector.
pub const MAX_RETAINED_RECOVERY: usize = 64;

/// Runtime-independent durable desired/LKG and publication evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatePointer {
    /// Provisioned store UUID.
    pub store: ResourceId,
    /// Desired manifest selection.
    pub desired: ManifestRef,
    /// Last manifest confirmed by the runtime owner.
    pub last_known_good: Option<ManifestRef>,
    /// Explicit physical recovery roots; ordinary transactions never prune these.
    pub retained_recovery: Vec<ManifestRef>,
    /// Historical activation outcome.
    pub activation: Activation,
    /// Outstanding publication journal.
    pub journal: Option<JournalRef>,
    /// Full verified working fingerprint after publication.
    pub clean_working: Option<ContentHash>,
}
impl StatePointer {
    fn validate(&self) -> Result<()> {
        if self.retained_recovery.len() > MAX_RETAINED_RECOVERY {
            return Err(InvalidState);
        }
        for (index, reference) in self.retained_recovery.iter().enumerate() {
            if self.retained_recovery[..index].contains(reference) {
                return Err(InvalidState);
            }
        }
        let mut identities = std::collections::BTreeMap::new();
        for reference in std::iter::once(&self.desired)
            .chain(self.last_known_good.iter())
            .chain(&self.retained_recovery)
        {
            if identities
                .insert(reference.manifest.as_str(), reference)
                .is_some_and(|prior| prior != reference)
            {
                return Err(InvalidState);
            }
        }
        if self.clean_working.is_some() == self.journal.is_some()
            || self.journal.is_some() && self.activation != Activation::Pending
            || self.activation == Activation::Confirmed
                && self.last_known_good.as_ref() != Some(&self.desired)
            || self.last_known_good.as_ref().is_some_and(|lkg| {
                (lkg.manifest == self.desired.manifest || lkg.revision == self.desired.revision)
                    && *lkg != self.desired
            })
        {
            return Err(InvalidState);
        }
        Ok(())
    }
    /// Encode the complete state without runtime generations or object bytes.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.encode_text().map(String::into_bytes)
    }

    /// Encode the validated state as compact JSON text.
    pub fn encode_text(&self) -> Result<String> {
        self.validate()?;
        Ok(json!({"format_version":1,"store_uuid":self.store.to_string(),"desired":self.desired.value(),
            "last_known_good":self.last_known_good.as_ref().map(ManifestRef::value),
            "retained_recovery":self.retained_recovery.iter().map(ManifestRef::value).collect::<Vec<_>>(),
            "activation":{"state":self.activation.name(),"target_revision":self.desired.revision.as_str()},
            "publication_journal":self.journal.as_ref().map(|r|json!({"id":r.id.to_string(),"sha256":r.sha256.hex()})),
            "clean_working_sha256":self.clean_working.map(|h|h.hex())
        }).to_string())
    }
    /// Decode exact field types; nullable selectors require an explicit JSON null.
    pub fn decode(bytes: &[u8]) -> Result<ResourceResolution<Self>> {
        let mut f = root(bytes)?;
        let mut w = Vec::new();
        let store = identity(take(&mut f, "store_uuid")?)?;
        let desired = ManifestRef::decode(take(&mut f, "desired")?, &mut w)?;
        let last_known_good = nullable(take(&mut f, "last_known_good")?, |v| {
            ManifestRef::decode(v, &mut w)
        })?;
        let retained_recovery = match f.remove("retained_recovery") {
            None => Vec::new(),
            Some(Value::Array(rows)) if rows.len() <= MAX_RETAINED_RECOVERY => rows
                .into_iter()
                .map(|row| ManifestRef::decode(row, &mut w))
                .collect::<Result<Vec<_>>>()?,
            Some(_) => return Err(InvalidState),
        };
        let mut a = object(take(&mut f, "activation")?)?;
        let activation = Activation::decode(take(&mut a, "state")?)?;
        if field::<LogicalRevision>(&mut a, "target_revision")? != desired.revision {
            return Err(InvalidState);
        }
        extra(a, &mut w);
        let journal = nullable(take(&mut f, "publication_journal")?, |v| {
            let mut j = object(v)?;
            let r = JournalRef {
                id: identity(take(&mut j, "id")?)?,
                sha256: field(&mut j, "sha256")?,
            };
            extra(j, &mut w);
            Ok(r)
        })?;
        let clean_working = nullable(take(&mut f, "clean_working_sha256")?, parse)?;
        extra(f, &mut w);
        let value = Self {
            store,
            desired,
            last_known_good,
            retained_recovery,
            activation,
            journal,
            clean_working,
        };
        value.validate()?;
        Ok(ResourceResolution { value, warnings: w })
    }
}

/// A replacement selects the manifest's verified immutable version for this resource.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkingTarget {
    /// Immutable public object owner.
    pub resource: ResourceId,
    /// Verified object version and digest.
    pub reference: ObjectReference,
}
/// One catalog-relative change. None denotes absence, distinct from empty bytes.
#[derive(Clone, Eq, PartialEq)]
pub struct WorkingChange {
    /// Catalog-relative working path.
    pub path: String,
    /// Expected source hash or absence.
    pub source: Option<ContentHash>,
    /// Replacement object or removal.
    pub target: Option<WorkingTarget>,
}
/// Immutable intent without a circular digest reference to the new state selector.
pub struct PublicationJournal {
    /// Publication identity.
    pub id: ResourceId,
    /// Provisioned store UUID.
    pub store: ResourceId,
    /// Expected prior pointer hash or explicit provisioning absence.
    pub prior: Option<ContentHash>,
    /// Desired manifest selection.
    pub desired: ManifestRef,
    /// Complete source inventory fingerprint.
    pub source_working: ContentHash,
    /// Complete target inventory fingerprint.
    pub target_working: ContentHash,
    /// Protected directories of retired ports, in child-before-parent removal order.
    pub prune_directories: Vec<String>,
    /// Bounded working changes.
    pub changes: Vec<WorkingChange>,
}
impl PublicationJournal {
    fn validate(&self, max_paths: usize, max_path_bytes: usize) -> Result<()> {
        if self
            .changes
            .len()
            .saturating_add(self.prune_directories.len())
            > max_paths.saturating_mul(2)
            || self.prune_directories.len() > max_paths
        {
            return Err(InvalidState);
        }
        let mut paths = BTreeSet::new();
        for dir in &self.prune_directories {
            if dir.len() > max_path_bytes
                || !dir.starts_with("ports/")
                || !matches!(catalog::classify(dir), Some(CatalogPath::Directory))
                || !paths.insert(dir)
            {
                return Err(InvalidState);
            }
        }
        if self
            .prune_directories
            .windows(2)
            .any(|pair| std::path::Path::new(&pair[0]) <= std::path::Path::new(&pair[1]))
        {
            return Err(InvalidState);
        }
        for change in &self.changes {
            if change.path.len() > max_path_bytes
                || !matches!(catalog::classify(&change.path), Some(CatalogPath::File(_)))
                || !paths.insert(&change.path)
                || change.source.as_ref() == change.target.as_ref().map(|t| t.reference.sha256())
            {
                return Err(InvalidState);
            }
        }
        Ok(())
    }
    /// Encode only bounded changes to recognized working paths.
    pub fn encode(&self, max_paths: usize, max_path_bytes: usize) -> Result<Vec<u8>> {
        self.validate(max_paths, max_path_bytes)?;
        let changes=self.changes.iter().map(|c|json!({"path":c.path,"source_sha256":c.source.map(|h|h.hex()),
            "target":c.target.as_ref().map(|t|json!({"resource_uuid":t.resource.to_string(),"version":t.reference.version().as_str(),"sha256":t.reference.sha256().hex()}))
        })).collect::<Vec<_>>();
        Ok(json!({"format_version":1,"id":self.id.to_string(),"store_uuid":self.store.to_string(),
            "prior_state_sha256":self.prior.map(|h|h.hex()),"desired":self.desired.value(),"source_working_sha256":self.source_working.hex(),
            "target_working_sha256":self.target_working.hex(),"changes":changes,"prune_directories":self.prune_directories}).to_string().into_bytes())
    }
    /// Decode with path and count bounds before any changes may be attempted.
    pub fn decode(
        bytes: &[u8],
        max_paths: usize,
        max_path_bytes: usize,
    ) -> Result<ResourceResolution<Self>> {
        let mut f = root(bytes)?;
        let mut w = Vec::new();
        let id = identity(take(&mut f, "id")?)?;
        let store = identity(take(&mut f, "store_uuid")?)?;
        let prior = nullable(take(&mut f, "prior_state_sha256")?, parse)?;
        let desired = ManifestRef::decode(take(&mut f, "desired")?, &mut w)?;
        let source_working = field(&mut f, "source_working_sha256")?;
        let target_working = field(&mut f, "target_working_sha256")?;
        let Value::Array(rows) = take(&mut f, "changes")? else {
            return Err(InvalidState);
        };
        let Value::Array(dirs) = take(&mut f, "prune_directories")? else {
            return Err(InvalidState);
        };
        if rows.len().saturating_add(dirs.len()) > max_paths.saturating_mul(2)
            || dirs.len() > max_paths
        {
            return Err(InvalidState);
        }
        let prune_directories = dirs
            .into_iter()
            .map(|v| match v {
                Value::String(s) => Ok(s),
                _ => Err(InvalidState),
            })
            .collect::<Result<Vec<_>>>()?;
        let mut changes = Vec::with_capacity(rows.len());
        for row in rows {
            let mut c = object(row)?;
            let Value::String(path) = take(&mut c, "path")? else {
                return Err(InvalidState);
            };
            let source = nullable(take(&mut c, "source_sha256")?, parse)?;
            let target = nullable(take(&mut c, "target")?, |v| {
                let mut t = object(v)?;
                let resource = identity(take(&mut t, "resource_uuid")?)?;
                let version: ObjectVersion = field(&mut t, "version")?;
                let reference = ObjectReference::new(version, field(&mut t, "sha256")?);
                extra(t, &mut w);
                Ok(WorkingTarget {
                    resource,
                    reference,
                })
            })?;
            extra(c, &mut w);
            changes.push(WorkingChange {
                path,
                source,
                target,
            });
        }
        extra(f, &mut w);
        let value = Self {
            id,
            store,
            prior,
            desired,
            source_working,
            target_working,
            changes,
            prune_directories,
        };
        value.validate(max_paths, max_path_bytes)?;
        Ok(ResourceResolution { value, warnings: w })
    }
}

#[cfg(test)]
mod maintenance_tests {
    use super::*;
    fn selected() -> Value {
        json!({
            "format_version":1,"store_uuid":"31271e86-b1d8-490a-b576-008d69fa0428",
            "desired":{"manifest":"current","revision":"r2","sha256":"11".repeat(32)},
            "last_known_good":null,
            "activation":{"target_revision":"r2","state":"failed"},
            "publication_journal":null,"clean_working_sha256":"22".repeat(32)
        })
    }
    #[test]
    fn retained_recovery_roundtrips_without_changing_existing_selectors() {
        let mut v = selected();
        let history = json!([{"manifest":"old","revision":"r1","sha256":"33".repeat(32)}]);
        v["retained_recovery"] = history.clone();
        let state = StatePointer::decode(&serde_json::to_vec(&v).unwrap())
            .unwrap()
            .value;
        let encoded: Value = serde_json::from_slice(&state.encode().unwrap()).unwrap();
        assert_eq!(encoded["retained_recovery"], history);
        assert_eq!(encoded["desired"], v["desired"]);
        let legacy = StatePointer::decode(&serde_json::to_vec(&selected()).unwrap())
            .unwrap()
            .value;
        let encoded: Value = serde_json::from_slice(&legacy.encode().unwrap()).unwrap();
        assert!(
            encoded
                .get("retained_recovery")
                .is_none_or(|v| v == &json!([]))
        );
    }
    #[test]
    fn selector_rejects_a_store_alias_and_an_incomplete_reference_without_echoing_values() {
        let input = selected();
        let bytes = serde_json::to_vec(&input).unwrap();
        let store = StatePointer::decode(&bytes).unwrap().value.store;
        let alias = store.to_string().to_ascii_uppercase();
        assert_ne!(alias, store.to_string());
        assert_eq!(alias.parse::<ResourceId>().unwrap(), store);

        let diagnostic = |field: &str, value: &str| {
            let mut document = input.clone();
            document[field] = json!(value);
            StatePointer::decode(&serde_json::to_vec(&document).unwrap())
                .expect_err("invalid selector")
                .to_string()
        };
        let message = diagnostic("store_uuid", &alias);
        let label = "offline recovery revision";
        assert_eq!(diagnostic("desired", label), message);
        assert!(!message.is_empty() && !message.contains(&alias) && !message.contains(label));
    }

    #[test]
    fn malformed_or_ambiguous_recovery_roots_cannot_default_to_empty() {
        for roots in [
            json!(null),
            json!({}),
            json!([{"manifest":"../escape","revision":"r1","sha256":"33".repeat(32)}]),
            json!([
                {"manifest":"old","revision":"r1","sha256":"33".repeat(32)},
                {"manifest":"old","revision":"r1","sha256":"44".repeat(32)}
            ]),
        ] {
            let mut v = selected();
            v["retained_recovery"] = roots;
            assert!(StatePointer::decode(&serde_json::to_vec(&v).unwrap()).is_err());
        }
    }

    #[test]
    fn retained_history_and_pending_publication_preserve_exact_recovery_roots() {
        let mut state = StatePointer::decode(&serde_json::to_vec(&selected()).unwrap())
            .unwrap()
            .value;
        // An old logical revision can retain different immutable copies after rotation.
        let mut history = (0..=MAX_RETAINED_RECOVERY)
            .map(|index| ManifestRef {
                manifest: format!("retained-{index}").parse().unwrap(),
                revision: "r1".parse().unwrap(),
                sha256: ContentHash::from_bytes([index as u8; 32]),
            })
            .collect::<Vec<_>>();
        let extra = history.pop().unwrap();
        state.retained_recovery = history;
        state.activation = Activation::Pending;
        state.clean_working = None;
        state.journal = Some(JournalRef {
            id: "11231232-0055-4675-a3c2-4e843b5192ef".parse().unwrap(),
            sha256: ContentHash::from_bytes([81; 32]),
        });

        let encoded = state.encode().unwrap();
        let decoded = StatePointer::decode(&encoded).unwrap();
        assert!(decoded.warnings.is_empty());
        assert_eq!(decoded.value, state);
        assert_eq!(decoded.value.retained_recovery.len(), MAX_RETAINED_RECOVERY);

        let mut handoff: Value = serde_json::from_slice(&encoded).unwrap();
        handoff["retained_recovery"]
            .as_array_mut()
            .unwrap()
            .push(extra.value());
        assert!(matches!(
            StatePointer::decode(&serde_json::to_vec(&handoff).unwrap()),
            Err(InvalidState)
        ));
        let mut overflow = state.clone();
        overflow.retained_recovery.push(extra);
        assert!(matches!(overflow.encode(), Err(InvalidState)));

        let mut duplicate = state.clone();
        duplicate.retained_recovery[1] = duplicate.retained_recovery[0].clone();
        assert!(matches!(duplicate.encode(), Err(InvalidState)));

        let mut wrong_phase = state.clone();
        wrong_phase.activation = Activation::Failed;
        assert!(matches!(wrong_phase.encode(), Err(InvalidState)));

        let mut ambiguous = state;
        ambiguous.last_known_good = Some(ManifestRef {
            manifest: "different-physical-manifest".parse().unwrap(),
            ..ambiguous.desired.clone()
        });
        assert!(matches!(ambiguous.encode(), Err(InvalidState)));
    }

    #[test]
    fn publication_journal_replays_only_distinct_changes_in_the_authorized_catalog() {
        let port = "ports/27f0346b-a6c6-483a-a91e-b01ea8875d51";
        let member = "20655f40-6524-4150-a912-e1e456f1268c";
        let token = "A_3-".repeat(16);
        let removed =
            |path: String| json!({"path":path,"source_sha256":"44".repeat(32),"target":null});
        let pointer = selected();
        let mut wire = json!({
            "format_version":1, "id":"11231232-0055-4675-a3c2-4e843b5192ef",
            "store_uuid":pointer["store_uuid"], "desired":pointer["desired"],
            "prior_state_sha256":"11".repeat(32), "source_working_sha256":"22".repeat(32),
            "target_working_sha256":"33".repeat(32), "prune_directories":[],
            "changes":[
                removed(format!("site/inputs/new-{token}.json")),
                removed(format!("{port}/inputs/{member}.json")),
                removed(format!("{port}/alarms/new-temperature.json"))
            ]
        });
        let decode =
            |wire: &Value| PublicationJournal::decode(&serde_json::to_vec(wire).unwrap(), 3, 160);
        let journal = decode(&wire).unwrap().value;
        let encoded: Value = serde_json::from_slice(&journal.encode(3, 160).unwrap()).unwrap();
        assert_eq!(encoded, wire);

        for path in [
            "site/inputs/new-.json".to_owned(),
            format!("site/inputs/new-{token}x.json"),
            "site/inputs/new-room.2.json".to_owned(),
            "site//inputs/new-room.json".to_owned(),
            format!("{port}/inputs/new-room.json"),
            format!("{port}/inputs/{member}.json"),
        ] {
            let mut invalid = wire.clone();
            invalid["changes"][0] = removed(path);
            assert!(matches!(decode(&invalid), Err(InvalidState)));
        }

        wire["prune_directories"] = json!(["site/inputs"]);
        assert!(matches!(decode(&wire), Err(InvalidState)));
    }

    #[test]
    fn publication_journal_validates_retired_port_order_and_replay_bounds() {
        let port = "ports/27f0346b-a6c6-483a-a91e-b01ea8875d51";
        let rx = format!("{port}/rx");
        let path = format!("{rx}/audio.json");
        let file_hash = "44".repeat(32);
        let selected = selected();
        let wire = json!({
            "format_version": 1,
            "id": "11231232-0055-4675-a3c2-4e843b5192ef",
            "store_uuid": selected["store_uuid"],
            "prior_state_sha256": "11".repeat(32),
            "desired": selected["desired"],
            "source_working_sha256": "22".repeat(32),
            "target_working_sha256": "33".repeat(32),
            "prune_directories": [&rx, port],
            "changes": [{"path": &path, "source_sha256": &file_hash, "target": null}]
        });
        let decode = |wire: &Value, max_paths, max_path_bytes| {
            PublicationJournal::decode(
                &serde_json::to_vec(wire).unwrap(),
                max_paths,
                max_path_bytes,
            )
        };
        let decoded = decode(&wire, 2, path.len()).unwrap();
        assert!(decoded.warnings.is_empty());
        let mut journal = decoded.value;
        assert_eq!(journal.prune_directories, [rx.clone(), port.to_owned()]);
        assert_eq!(journal.changes[0].path, path);
        assert!(journal.changes[0].source.is_some() && journal.changes[0].target.is_none());
        let encoded: Value =
            serde_json::from_slice(&journal.encode(2, path.len()).unwrap()).unwrap();
        assert_eq!(encoded, wire);

        // Retiring empty directories consumes the directory quota even without file changes.
        let mut empty = wire.clone();
        empty["changes"] = json!([]);
        empty["target_working_sha256"] = empty["source_working_sha256"].clone();
        let retirement = decode(&empty, 2, rx.len()).unwrap().value;
        let bytes = retirement.encode(2, rx.len()).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), empty);
        assert_eq!(retirement.encode(1, rx.len()), Err(InvalidState));
        assert!(matches!(decode(&empty, 1, rx.len()), Err(InvalidState)));

        for (max_paths, max_path_bytes) in [(1, path.len()), (2, rx.len() - 1), (2, rx.len())] {
            assert!(matches!(
                decode(&wire, max_paths, max_path_bytes),
                Err(InvalidState)
            ));
            assert!(matches!(
                journal.encode(max_paths, max_path_bytes),
                Err(InvalidState)
            ));
        }
        journal.prune_directories.reverse();
        assert!(matches!(journal.encode(2, path.len()), Err(InvalidState)));

        for (field, value, limit) in [
            ("changes", json!({}), 2),
            ("changes", json!([]), 1),
            ("prune_directories", json!(null), 2),
            ("prune_directories", json!([1, port]), 2),
            ("prune_directories", json!([&rx, &rx]), 2),
            ("prune_directories", json!([&path, port]), 2),
        ] {
            let mut invalid = wire.clone();
            invalid[field] = value;
            assert!(matches!(
                decode(&invalid, limit, path.len()),
                Err(InvalidState)
            ));
        }
        let mut invalid = wire.clone();
        invalid["changes"][0]["path"] = json!(false);
        assert!(matches!(decode(&invalid, 2, path.len()), Err(InvalidState)));
        invalid["changes"][0]["path"] = json!(&rx);
        assert!(matches!(decode(&invalid, 2, path.len()), Err(InvalidState)));
        invalid["changes"][0]["path"] = json!(&path);
        invalid["changes"][0]["target"] = json!({
            "resource_uuid": "20655f40-6524-4150-a912-e1e456f1268c",
            "version": "v1",
            "sha256": file_hash,
        });
        assert!(matches!(decode(&invalid, 2, path.len()), Err(InvalidState)));
    }
}
