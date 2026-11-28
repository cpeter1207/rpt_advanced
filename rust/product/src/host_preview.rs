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
    effective: Option<Arc<StationBinding>>,
    pending: Option<Transition>,
}

struct Transition {
    serial: NonZeroU64,
    binding: Arc<StationBinding>,
    restore: bool,
    staged: bool,
}

impl Preview {
    pub(super) fn occupied(&self) -> bool {
        self.effective.is_some() || self.pending.is_some()
    }
}

/// The exact retained lease and saved binding that began this update.
#[derive(Clone)]
pub(crate) struct PreviewTicket {
    serial: NonZeroU64,
    port: ResourceId,
    revision: String,
    generation: u64,
    lease: Arc<Mutex<Lease>>,
    saved: Arc<StationBinding>,
}

#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Progress {
    Pending,
    Complete,
    Handoff,
}

impl Host {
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
        if !self.preview_owner(port, &revision, generation)
            || self
                .radio_preparation
                .staged
                .as_ref()
                .is_some_and(|(key, _)| key.upgrade().is_some())
            || self.radio_preparation.adopting.is_some()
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
            || owner.binding.next.is_some()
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
            // Link DSP runs on separate per-peer callbacks. Controller admission policy
            // also requires a normal generation switch rather than a physical-only edit.
            if !profile.metadata.enabled || profile.processing.link != installed.processing.link {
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
            if station.controller_policy() != active.controller_policy() {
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
        owner.binding.preview.pending = Some(Transition {
            serial,
            restore: target.is_none(),
            binding: target.unwrap_or_else(|| Arc::clone(&saved)),
            staged: false,
        });
        drop(owner);
        Ok(Some(PreviewTicket {
            serial,
            port,
            revision,
            generation,
            lease,
            saved,
        }))
    }

    pub(crate) fn poll_radio_preview(
        &mut self,
        ticket: &PreviewTicket,
        reverse: bool,
    ) -> Result<Progress, RuntimeError> {
        if !reverse && !self.preview_owner(ticket.port, &ticket.revision, ticket.generation) {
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
                .is_some_and(|saved| Arc::ptr_eq(saved, &ticket.saved))
        {
            return Err(RuntimeError::Restore);
        }
        let worker = worker.as_mut().ok_or(RuntimeError::Restore)?;
        let transition = binding
            .preview
            .pending
            .as_mut()
            .ok_or(RuntimeError::Restore)?;
        if transition.serial != ticket.serial {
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
                    binding.preview.effective = (!transition.restore).then_some(transition.binding);
                }
                Ok(Progress::Complete)
            }
        }
    }
}
