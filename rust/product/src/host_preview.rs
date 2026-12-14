//! Volatile tuning on the selected native station. The confirmed configuration binding
//! stays owned by the lease until the normal durable adoption path replaces it.
use super::{Host, Lease};
use crate::services::{StationBinding, StationFinish, StationStage};
use rpt_advanced_core::{
    config::resources::{candidate::ResourceId, generation::RuntimeConfiguration},
    runtime::RuntimeError,
};
use std::{
    num::NonZeroU64,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(super) struct Preview {
    effective: Option<Transition>,
    pending: Option<Transition>,
}

struct Transition {
    proof: Arc<PreviewOwner>,
    binding: Arc<StationBinding>,
    restore: bool,
    staged: bool,
}

impl Preview {
    pub(super) fn occupied(&self) -> bool {
        self.effective.is_some() || self.pending.is_some()
    }
}

/// Identity captured before the first physical effect, also retained on the lease.
struct PreviewOwner {
    serial: NonZeroU64,
    port: ResourceId,
    revision: String,
    generation: u64,
    saved: Arc<StationBinding>,
}

/// The receipt can outlive a control pump without putting a strong cycle on the lease.
#[derive(Clone)]
pub(crate) struct PreviewTicket {
    proof: Arc<PreviewOwner>,
    lease: Arc<Mutex<Lease>>,
}

#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Progress {
    Pending,
    Complete,
    Handoff,
}

impl Host {
    #[cfg(test)]
    pub(crate) fn fixture_preview_revision(&mut self, revision: Option<String>) -> Option<String> {
        std::mem::replace(&mut self.radio_preparation.revision, revision)
    }

    fn preview_owner(&mut self, port: ResourceId, revision: &str, generation: u64) -> bool {
        self.modular_revision_matches(revision)
            && self
                .runtime
                .node(&port.to_string())
                .and_then(|n| n.command_work())
                .is_some_and(|work| work.id() == generation && work.is_current())
    }

    pub(crate) fn begin_radio_preview(
        &mut self,
        port: ResourceId,
        revision: String,
        generation: u64,
        candidate: Option<&RuntimeConfiguration>,
    ) -> Result<Option<PreviewTicket>, RuntimeError> {
        // The confirmed owner check also fences active adoption. A staged
        // reservation precedes the change to the confirmed revision.
        if !self.preview_owner(port, &revision, generation)
            || self
                .radio_preparation
                .staged
                .as_ref()
                .is_some_and(|(key, _)| key.upgrade().is_some())
        {
            return Err(RuntimeError::Busy);
        }
        let name = port.to_string();
        let lease = self
            .leases
            .iter()
            .rev()
            .find(|(key, _)| *key == name)
            .map(|(_, lease)| Arc::clone(lease))
            .ok_or(RuntimeError::MissingNode)?;
        let mut owner = lease.lock().unwrap_or_else(|e| e.into_inner());
        if owner.quiesced
            || owner.quiescing
            || owner.worker.is_none()
            || owner.maintenance.is_some()
            || owner.binding.preview.pending.is_some()
        {
            return Err(RuntimeError::Busy);
        }
        let saved = owner
            .binding
            .active
            .clone()
            .ok_or(RuntimeError::Unavailable)?;
        let serial = super::native::RadioTicket::next_serial()?;
        let target = if let Some(candidate) = candidate {
            let profile = candidate
                .radio
                .port(port)
                .ok_or(RuntimeError::MissingNode)?;
            let installed = self
                .runtime
                .modular_configuration()
                .and_then(|domain| domain.radio.port(port))
                .ok_or(RuntimeError::MissingNode)?;
            // Peer DSP, RF DTMF gain and controller admission policy require
            // a normal generation switch.
            if !profile.metadata.enabled
                || profile.processing.link != installed.processing.link
                || profile.signals.rx.dtmf_gain_db != installed.signals.rx.dtmf_gain_db
            {
                return Err(RuntimeError::Rejected);
            }
            let radio = &self.radio_preparation;
            let active = &radio
                .active
                .0
                .get(&port)
                .ok_or(RuntimeError::MissingNode)?
                .station;
            let station = radio
                .api
                .as_ref()
                .ok_or(RuntimeError::Unavailable)?
                .prepare_station(profile, "6")
                .map_err(|_| RuntimeError::Rejected)?;
            if station.is_network_hub() != active.is_network_hub()
                || station.controller_policy() != active.controller_policy()
            {
                return Err(RuntimeError::Rejected);
            }
            if station
                .equivalent(active)
                .map_err(|_| RuntimeError::Preparation)?
            {
                None
            } else {
                Some(Arc::new(
                    self.services
                        .prepare_station_binding(&station, serial)
                        .map_err(|_| RuntimeError::Preparation)?,
                ))
            }
        } else {
            None
        };
        if target.is_none() && owner.binding.preview.effective.is_none() {
            return Ok(None);
        }
        let proof = Arc::new(PreviewOwner {
            serial,
            port,
            revision,
            generation,
            saved,
        });
        owner.binding.preview.pending = Some(Transition {
            proof: Arc::clone(&proof),
            restore: target.is_none(),
            binding: target.unwrap_or_else(|| Arc::clone(&proof.saved)),
            staged: false,
        });
        drop(owner);
        Ok(Some(PreviewTicket { proof, lease }))
    }

    /// Explicit recovery runs on the same serialized writer. Discover even a first
    /// preview that failed after native begin but before the HAL resource was created.
    pub(crate) fn next_preview_recovery(
        &mut self,
    ) -> Result<Option<(PreviewTicket, bool)>, RuntimeError> {
        let retained = self.leases.iter().find_map(|(_, lease)| {
            let owner = lease.lock().unwrap_or_else(|e| e.into_inner());
            let preview = &owner.binding.preview;
            let transition = preview.pending.as_ref().or(preview.effective.as_ref())?;
            Some((
                PreviewTicket {
                    proof: Arc::clone(&transition.proof),
                    lease: Arc::clone(lease),
                },
                preview.pending.is_some(),
            ))
        });
        let Some((ticket, reverse)) = retained else {
            return Ok(None);
        };
        // An occupied preview prevents durable staging from replacing its binding.
        // Check that the command owner still exists before preparing any recovery.
        let proof = &ticket.proof;
        if !self.preview_owner(proof.port, &proof.revision, proof.generation) {
            return Err(RuntimeError::Restore);
        }
        if reverse {
            return Ok(Some((ticket, true)));
        }
        let restore = self
            .begin_radio_preview(proof.port, proof.revision.clone(), proof.generation, None)?
            .ok_or(RuntimeError::Restore)?;
        Ok(Some((restore, false)))
    }

    pub(crate) fn poll_radio_preview(
        &mut self,
        ticket: &PreviewTicket,
        reverse: bool,
    ) -> Result<Progress, RuntimeError> {
        if !reverse
            && !self.preview_owner(
                ticket.proof.port,
                &ticket.proof.revision,
                ticket.proof.generation,
            )
        {
            return Err(RuntimeError::Busy);
        }
        let mut owner = ticket.lease.lock().unwrap_or_else(|e| e.into_inner());
        let Lease {
            binding,
            worker,
            quiescing,
            quiesced,
            ..
        } = &mut *owner;
        if *quiescing
            || *quiesced
            || !binding
                .active
                .as_ref()
                .is_some_and(|saved| Arc::ptr_eq(saved, &ticket.proof.saved))
        {
            return Err(RuntimeError::Restore);
        }
        let worker = worker.as_mut().ok_or(RuntimeError::Restore)?;
        let transition = binding
            .preview
            .pending
            .as_mut()
            .ok_or(RuntimeError::Restore)?;
        if transition.proof.serial != ticket.proof.serial {
            return Err(RuntimeError::Busy);
        }
        if !reverse && !transition.staged {
            match worker
                .stage_station_binding(&transition.binding)
                .map_err(|_| RuntimeError::Device)?
            {
                StationStage::Pending => return Ok(Progress::Pending),
                StationStage::Handoff => {
                    binding.preview.pending = None;
                    return Ok(Progress::Handoff);
                }
                StationStage::Staged => transition.staged = true,
            }
        }
        match worker
            .finish_station_binding(!reverse)
            .map_err(|_| RuntimeError::Restore)?
        {
            StationFinish::Pending => Ok(Progress::Pending),
            StationFinish::Complete => {
                let transition = binding
                    .preview
                    .pending
                    .take()
                    .expect("retained preview update");
                if !reverse {
                    binding.preview.effective = (!transition.restore).then_some(transition);
                }
                Ok(Progress::Complete)
            }
        }
    }
}
