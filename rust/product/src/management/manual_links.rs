//! Durable controller-owned manual permanent link intent.

use super::{Fault, ManagedStore, lock_error};
use rpt_advanced_core::{
    config::resources::candidate::ResourceId,
    link::{Mode, PeerIdentity},
};
use rptadv_peer_support::working_files::immutable::{InstallError, artifact_sha256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Canonical outgoing permanent links grouped by actual radio port.
pub(crate) type ManualLinks = BTreeMap<ResourceId, BTreeMap<String, Mode>>;

#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum SavedMode {
    Transceive,
    Monitor,
    LocalMonitor,
}

impl SavedMode {
    fn checked(mode: Mode) -> Result<Self, Fault> {
        match mode {
            Mode::TRANSCEIVE => Ok(Self::Transceive),
            Mode::MONITOR => Ok(Self::Monitor),
            Mode::LOCAL_MONITOR => Ok(Self::LocalMonitor),
            _ => Err(Fault::Invalid),
        }
    }
}

impl From<SavedMode> for Mode {
    fn from(value: SavedMode) -> Self {
        match value {
            SavedMode::Transceive => Self::TRANSCEIVE,
            SavedMode::Monitor => Self::MONITOR,
            SavedMode::LocalMonitor => Self::LOCAL_MONITOR,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    ports: BTreeMap<String, BTreeMap<String, SavedMode>>,
}

fn valid_peer(peer: &str) -> bool {
    PeerIdentity::canonical_operator(peer).is_ok_and(|canonical| canonical == peer)
}

fn read(bytes: &[u8]) -> Result<ManualLinks, Fault> {
    let value = rptadv_json::decode_value(bytes).map_err(|_| Fault::Invalid)?;
    let Record { version, ports } = serde_json::from_value(value).map_err(|_| Fault::Invalid)?;
    if version != 1 {
        return Err(Fault::Invalid);
    }
    ports
        .into_iter()
        .map(|(owner, peers)| {
            let port = owner.parse::<ResourceId>().map_err(|_| Fault::Invalid)?;
            if port.to_string() != owner || peers.is_empty() {
                return Err(Fault::Invalid);
            }
            let links = peers
                .into_iter()
                .map(|(peer, mode)| {
                    if !valid_peer(&peer) {
                        return Err(Fault::Invalid);
                    }
                    Ok((peer, mode.into()))
                })
                .collect::<Result<_, Fault>>()?;
            Ok((port, links))
        })
        .collect()
}

fn write(targets: &ManualLinks) -> Result<Vec<u8>, Fault> {
    let ports = targets
        .iter()
        .filter(|(_, peers)| !peers.is_empty())
        .map(|(port, peers)| {
            let links = peers
                .iter()
                .map(|(peer, &mode)| {
                    if !valid_peer(peer) {
                        return Err(Fault::Invalid);
                    }
                    Ok((peer.clone(), SavedMode::checked(mode)?))
                })
                .collect::<Result<_, Fault>>()?;
            Ok((port.to_string(), links))
        })
        .collect::<Result<_, Fault>>()?;
    serde_json::to_vec(&Record { version: 1, ports }).map_err(|_| Fault::Invalid)
}

fn write_fault(error: InstallError) -> Fault {
    match super::install_fault(error) {
        Fault::TooLarge => Fault::Storage,
        fault => fault,
    }
}

impl ManagedStore {
    /// Read previously accepted manual link intent without opening any transport.
    pub(crate) fn read_manual_links(&self) -> Result<ManualLinks, Fault> {
        let guard = self.files.try_edit().map_err(lock_error)?;
        self.check_writer(&guard, None)?;
        guard
            .read_permanent_links(self.limits.max_file_bytes)
            .map_err(lock_error)?
            .map_or_else(|| Ok(ManualLinks::new()), |bytes| read(&bytes))
    }

    /// Synchronize the complete desired manual set atomically after runtime admission.
    pub(crate) fn save_manual_links(&self, targets: &ManualLinks) -> Result<(), Fault> {
        let bytes = write(targets)?;
        let guard = self.files.try_edit().map_err(lock_error)?;
        self.check_writer(&guard, None)?;
        let writer = self.writer.read().expect("store writer lifetime");
        let lease = &writer.as_ref().ok_or(Fault::Conflict)?.lease;
        let limit = self.limits.max_file_bytes;
        let prior = guard.read_permanent_links(limit).map_err(lock_error)?;
        if let Some(prior) = &prior {
            read(prior)?;
        }
        guard
            .replace_permanent_links(
                lease,
                prior.as_deref().map(artifact_sha256).as_ref(),
                &bytes,
                limit,
            )
            .map_err(write_fault)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_link_write_preserves_conflict_and_uncertain_durability() {
        assert_eq!(write_fault(InstallError::Limits), Fault::Storage);
        assert_eq!(write_fault(InstallError::Conflict), Fault::Conflict);
        assert_eq!(
            write_fault(InstallError::DurabilityUnknown),
            Fault::DurabilityUnknown,
        );
    }

    #[test]
    fn link_intent_round_trips_all_manual_modes_and_rejects_ambiguous_data() {
        let port = "1a277b74-40db-4db6-ac8a-9bc50217a7af".parse().unwrap();
        let mut targets = ManualLinks::from([(
            port,
            BTreeMap::from([
                ("0200".to_owned(), Mode::TRANSCEIVE),
                ("3009999".to_owned(), Mode::MONITOR),
                ("51018".to_owned(), Mode::LOCAL_MONITOR),
            ]),
        )]);
        assert_eq!(read(&write(&targets).unwrap()).unwrap(), targets);
        assert!(read(b"{\"version\":2,\"ports\":{}}").is_err());
        assert!(read(b"{\"version\":1,\"ports\":{},\"ports\":{}}").is_err());
        for (owner, peers) in [
            (
                port.to_string().to_uppercase(),
                serde_json::json!({"51018":"transceive"}),
            ),
            (port.to_string(), serde_json::json!({})),
            (
                port.to_string(),
                serde_json::json!({"not-a-node":"transceive"}),
            ),
        ] {
            let record = serde_json::json!({"version":1,"ports":{(owner):peers}});
            assert!(matches!(
                read(&serde_json::to_vec(&record).unwrap()),
                Err(Fault::Invalid)
            ));
        }
        for (peer, mode) in [("512", Mode::LISTEN), ("not-a-node", Mode::TRANSCEIVE)] {
            targets.insert(port, BTreeMap::from([(peer.to_owned(), mode)]));
            assert!(matches!(write(&targets), Err(Fault::Invalid)));
        }
        targets.get_mut(&port).unwrap().clear();
        assert!(read(&write(&targets).unwrap()).unwrap().is_empty());
    }
}
