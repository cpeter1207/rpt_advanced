//! Optional private health reader for the standalone controller's root job worker.
use super::{Engine, spawn_management_worker};
use crate::station_ipc::Channel;
use serde_json::json;
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::UnixSocket, runtime::Builder, time::timeout};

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
    pub(in crate::lifecycle) fn start_station_probe(self: &Arc<Self>) {
        self.start_probe_at(
            std::env::var_os("RPT_ADVANCED_STATION_PROBE").as_deref(),
            std::env::var_os("RUNTIME_DIRECTORY").as_deref(),
            Path::new("/run/rpt-advanced"),
            0,
        );
    }

    fn start_probe_at(
        self: &Arc<Self>,
        setting: Option<&OsStr>,
        runtime: Option<&OsStr>,
        directory: &Path,
        uid: u32,
    ) {
        if setting != Some(OsStr::new("1")) || runtime != Some(directory.as_os_str()) {
            return;
        }
        let path = directory.join("station-probe.sock");
        let engine = Arc::clone(self);
        match spawn_management_worker("rpt-station-probe", move || {
            if engine.serve_probe(path, uid).is_err() {
                engine.probe_unavailable();
            }
        }) {
            Ok(job) => self
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(job),
            Err(_) => self.probe_unavailable(),
        }
    }

    fn probe_unavailable(&self) {
        self.services
            .scheduler_notice("station readiness probe unavailable");
    }

    /// Bind off the station executor. Limit outstanding connects and run just one
    /// exchange at a time on a dedicated, cancellable I/O thread.
    fn serve_probe(&self, path: PathBuf, uid: u32) -> io::Result<()> {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            let socket = UnixSocket::new_stream()?;
            socket.bind(&path)?;
            let _bound = BoundPath(path);
            let listener = socket.listen(4)?;
            loop {
                let next = async {
                    let (stream, _) = listener.accept().await?;
                    let exchange = self.probe_exchange(stream, uid);
                    let _ = timeout(Duration::from_secs(1), exchange).await;
                    io::Result::Ok(())
                };
                tokio::select! {
                    biased;
                    _ = self.management_state.probe_shutdown.notified() => return Ok(()),
                    result = next => result?,
                }
            }
        })
    }

    /// Read exactly one observation, without touching storage, grants, or interactive activity.
    async fn probe_exchange(&self, stream: tokio::net::UnixStream, uid: u32) -> io::Result<()> {
        let mut peer = Channel::<1024>::negotiate(stream, uid).await?;
        if peer.receive().await? != json!({"op":"health"}) {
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
        peer.send(&crate::management::probe_status(ready, revision))
            .await
    }
}

#[cfg(test)]
#[path = "lifecycle_probe_tests.rs"]
mod tests;
