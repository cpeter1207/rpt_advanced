//! Station-facing adaptation of the sole shared native PCM implementation.
//! The controller retains an offered grant and bounded callback sample spans,
//! not a separate transport or registration provider.
use rptadv_gateway_pcm_sdk as sdk;
use std::{io, os::fd::AsFd, path::Path, sync::OnceLock, time::Duration};
use uuid::Uuid;

pub use sdk::{Audio, Clock, Event, EventKind as Kind, Events, Registration};
pub type ScheduledReceiver = sdk::ScheduledReceive;

pub fn provider() -> io::Result<&'static sdk::Sdk> {
    static SDK: OnceLock<Result<sdk::Sdk, io::ErrorKind>> = OnceLock::new();
    SDK.get_or_init(|| {
        // SAFETY: fixed SONAME supplied by the installed neutral provider.
        let sdk = unsafe { sdk::Sdk::load_verified(Path::new("librptadv_gateway_pcm.so.1")) }
            .map_err(|error| error.kind())?;
        sdk.require_worker().map_err(|error| error.kind())?;
        Ok(sdk)
    })
    .as_ref()
    .map_err(|kind| (*kind).into())
}

pub(crate) use crate::frontend::monotonic_ns as now_ns;

#[derive(Clone)]
pub struct Grant {
    pub station: Uuid,
    pub worker: Uuid,
    pub endpoint: Uuid,
    pub generation: u64,
    pub downlink: u64,
    pub uplink: u64,
    pub rate: u32,
    pub expires: u64,
}

impl Grant {
    pub fn offer(&self, socket: &impl AsFd) -> io::Result<Offer> {
        provider()?
            .offer(
                socket.as_fd(),
                &sdk::PcmGrant {
                    station: self.station.into_bytes(),
                    worker: self.worker.into_bytes(),
                    endpoint: self.endpoint.into_bytes(),
                    generation: self.generation,
                    downlink: self.downlink,
                    uplink: self.uplink,
                    rate: self.rate,
                    expires: self.expires,
                },
            )
            .map(Offer)
    }
}

pub struct Offer(sdk::Offer);

impl Offer {
    pub fn confirm(self) -> io::Result<(Worker, Audio)> {
        self.0.confirm().map(|(pump, audio)| (Worker(pump), audio))
    }
}

pub struct Worker(sdk::Pump);

impl Worker {
    pub fn events(&mut self) -> io::Result<sdk::Events> {
        self.0.open_events()
    }

    pub fn scheduled_receiver(&mut self) -> io::Result<ScheduledReceiver> {
        self.0.open_scheduled_receive()
    }

    pub async fn run(mut self) -> io::Result<()> {
        loop {
            self.0.turn(now_ns())?;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

/// One bounded span retained only when Product grants partial credit.
pub struct Block {
    pub position: u64,
    pub expires: u64,
    frames: [f32; sdk::MAX_FRAMES],
    count: usize,
}

impl Block {
    pub fn copy(position: u64, expires: u64, input: &[f32]) -> io::Result<Self> {
        let mut frames = [0.0; sdk::MAX_FRAMES];
        frames
            .get_mut(..input.len())
            .ok_or(io::ErrorKind::InvalidData)?
            .copy_from_slice(input);
        Ok(Self {
            position,
            expires,
            frames,
            count: input.len(),
        })
    }

    pub fn samples(&self) -> &[f32] {
        &self.frames[..self.count]
    }
}

#[cfg(test)]
pub(crate) mod tests;
