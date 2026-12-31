//! Supervise the public API independently of the station writer and endpoints.
use rptadv_peer_support::{
    https::{Listener, TransportEvent, TransportProfile},
    sealed_records::{KeyId, load_systemd_tls},
};
use rptadv_station_ipc::local_service_uid;
use std::{
    ffi::OsStr,
    fs, io,
    os::{
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            fs::MetadataExt,
            net::{SocketAddr, UnixDatagram},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

const STATION: &str = "/run/rpt-advanced-control/api.sock";

fn notify(name: &OsStr, body: &[u8]) -> io::Result<()> {
    let destination = match name.as_bytes().strip_prefix(b"@") {
        Some(bytes) => SocketAddr::from_abstract_name(bytes)?,
        None => SocketAddr::from_pathname(name)?,
    };
    let socket = UnixDatagram::unbound()?;
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    socket.send_to_addr(body, &destination)?;
    Ok(())
}

fn watch(
    notify_socket: &OsStr,
    mut poll: impl FnMut() -> (bool, Vec<TransportEvent>),
) -> Result<(), ()> {
    let mut message = b"READY=1".as_slice();
    loop {
        let (responsive, events) = poll();
        for event in events {
            eprintln!("API transport {event:?}");
        }
        if !responsive {
            return Err(());
        }
        notify(notify_socket, message).map_err(|_| ())?;
        message = b"WATCHDOG=1";
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn supervise(station: PathBuf, uid: u32) -> Result<(), ()> {
    let notify_socket = std::env::var_os("NOTIFY_SOCKET").ok_or(())?;
    let profile_id = KeyId::new("api-profile").map_err(|_| ())?;
    let bytes = load_systemd_tls(&profile_id).map_err(|_| ())?;
    let config = TransportProfile::decode(&bytes).map_err(|_| ())?;
    drop(bytes);
    let (identity, trust, policy) = config.transport().map_err(|_| ())?;
    // Keep the admission owner alive. No station writer or local operation
    // executor is constructed in the frontend.
    let (listener, _owner) = Listener::start(
        config.listen(),
        identity,
        trust,
        policy
            .with_station(station, uid)
            .with_presenter(rptadv_controller_api_client::present),
    )
    .map_err(|_| ())?;
    watch(&notify_socket, || {
        (
            listener.responsive(Duration::from_secs(2)),
            listener.take_diagnostics().events().collect(),
        )
    })
}

fn station_socket(directory: Option<&OsStr>, uid: u32) -> Result<PathBuf, ()> {
    let Some(directory) = directory else {
        return Ok(STATION.into());
    };
    let bytes = directory.as_bytes();
    let suffix = bytes.strip_prefix(b"/").ok_or(())?;
    if suffix
        .split(|&byte| byte == b'/')
        .any(|part| matches!(part, b"" | b"." | b".."))
    {
        return Err(());
    }
    let path = Path::new(directory);
    let metadata = fs::symlink_metadata(path).map_err(|_| ())?;
    if !metadata.is_dir()
        || metadata.uid() != uid
        || (metadata.mode() & 0o022) != 0
        || fs::canonicalize(path).map_err(|_| ())? != path
    {
        return Err(());
    }
    Ok(path.join("api.sock"))
}

fn station_account(value: Option<&OsStr>) -> Result<&'static str, ()> {
    match value.map(OsStr::as_bytes) {
        None | Some(b"rpt-advanced") => Ok("rpt-advanced"),
        Some(b"asterisk") => Ok("asterisk"),
        Some(_) => Err(()),
    }
}

fn main() -> Result<(), &'static str> {
    let account = std::env::var_os("RPT_ADVANCED_STATION_ACCOUNT");
    station_account(account.as_deref())
        .and_then(|account| local_service_uid(account).map_err(|_| ()))
        .and_then(|uid| {
            let directory = std::env::var_os("RPT_ADVANCED_STATION_RUNTIME_DIRECTORY");
            supervise(station_socket(directory.as_deref(), uid)?, uid)
        })
        .map_err(|_| "Controller API startup or health check failed")
}

#[cfg(test)]
mod tests;
