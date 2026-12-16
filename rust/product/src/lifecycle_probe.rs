//! Separate, optional station channels for the standalone controller's root job worker.
use super::{Engine, spawn_management_worker};
use crate::{management::StationWriter, station_ipc::Channel};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::UnixSocket, runtime::Builder, sync::watch, time::timeout};

enum Endpoint {
    Probe,
    Recovery(StationWriter),
}

/// Only a successful bind owns a path. Refuse existing entries, including other listeners.
struct BoundPath(PathBuf);

impl Drop for BoundPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Engine {
    /// The standalone systemd unit supplies the private runtime directory. An opt-in
    /// on another host must never bind this appliance endpoint.
    pub(in crate::lifecycle) fn start_station_channels(self: &Arc<Self>, writer: StationWriter) {
        let runtime = std::env::var_os("RUNTIME_DIRECTORY");
        for (endpoint, flag) in [
            (Endpoint::Probe, "RPT_ADVANCED_STATION_PROBE"),
            (Endpoint::Recovery(writer), "RPT_ADVANCED_STATION_RECOVERY"),
        ] {
            self.start_channel_at(
                endpoint,
                std::env::var_os(flag).as_deref(),
                runtime.as_deref(),
                Path::new("/run/rpt-advanced"),
                0,
            );
        }
    }

    fn start_channel_at(
        self: &Arc<Self>,
        endpoint: Endpoint,
        setting: Option<&OsStr>,
        runtime: Option<&OsStr>,
        directory: &Path,
        uid: u32,
    ) {
        if setting != Some(OsStr::new("1")) || runtime != Some(directory.as_os_str()) {
            return;
        }
        let (socket, name, notice) = match endpoint {
            Endpoint::Probe => (
                "station-probe.sock",
                "rpt-station-probe",
                "station readiness probe unavailable",
            ),
            Endpoint::Recovery(_) => (
                "station-recovery.sock",
                "rpt-station-recovery",
                "station recovery unavailable",
            ),
        };
        let path = directory.join(socket);
        let engine = Arc::clone(self);
        let shutdown = self.management_state.station_shutdown.subscribe();
        match spawn_management_worker(name, move || {
            if engine.serve_channel(endpoint, path, uid, shutdown).is_err() {
                engine.services.scheduler_notice(notice);
            }
        }) {
            Ok(job) => self
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(job),
            Err(_) => self.services.scheduler_notice(notice),
        }
    }

    /// Bind off the station executor. Limit outstanding connects and run just one
    /// exchange at a time on a dedicated, cancellable I/O thread.
    fn serve_channel(
        &self,
        endpoint: Endpoint,
        path: PathBuf,
        uid: u32,
        mut shutdown: watch::Receiver<()>,
    ) -> io::Result<()> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            let socket = UnixSocket::new_stream()?;
            socket.bind(&path)?;
            let _bound = BoundPath(path);
            let listener = socket.listen(4)?;
            loop {
                let next = async {
                    let (stream, _) = listener.accept().await?;
                    let exchange = self.exchange(&endpoint, stream, uid);
                    let _ = timeout(Duration::from_secs(1), exchange).await;
                    io::Result::Ok(())
                };
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => return Ok(()),
                    result = next => result?,
                }
            }
        })
    }

    async fn exchange(
        &self,
        endpoint: &Endpoint,
        stream: tokio::net::UnixStream,
        uid: u32,
    ) -> io::Result<()> {
        let mut peer = Channel::<1024>::negotiate(stream, uid).await?;
        let request = peer.receive().await?;
        let response = match endpoint {
            Endpoint::Probe => self.read_probe(request)?,
            Endpoint::Recovery(writer) => writer.recover(request).await?,
        };
        peer.send(&response).await
    }

    /// Read exactly one observation, without touching storage, grants, or interactive activity.
    fn read_probe(&self, request: Value) -> io::Result<Value> {
        if request != json!({"op":"health"}) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // Never wait behind publication or consult the host clock for a two-field read.
        let (ready, revision) = {
            let state = self
                .management_state
                .state
                .try_lock()
                .map_err(|_| io::ErrorKind::WouldBlock)?;
            (self.status_ready(), state.1.active_revision.clone())
        };
        Ok(crate::management::probe_status(ready, revision))
    }
}

#[cfg(test)]
#[path = "lifecycle_probe_tests.rs"]
mod tests;
