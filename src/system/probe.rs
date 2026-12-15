//! Private station v1 framing. Each authority has its own fixed socket.
use super::path;
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    io::{self, Read, Write},
    os::unix::{fs::MetadataExt, net::UnixStream},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Health {
    ready: bool,
    active_revision: Option<Uuid>,
}

/// Use one deadline across partial replies, including the four-byte frame length.
fn fill(stream: &mut UnixStream, mut data: &mut [u8], deadline: Instant) -> io::Result<()> {
    while !data.is_empty() {
        stream.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        let n = stream.read(data)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        data = &mut data[n..];
    }
    Ok(())
}

/// Bound the reply before parsing. All outgoing fields are fixed or validated.
fn exchange<T: DeserializeOwned>(
    stream: &mut UnixStream,
    request: &[u8],
    deadline: Instant,
) -> io::Result<T> {
    stream.set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
    stream.write_all(&(request.len() as u32).to_be_bytes())?;
    stream.write_all(request)?;
    let mut header = [0; 4];
    fill(stream, &mut header, deadline)?;
    let mut data = [0; 1024];
    let bytes = data
        .get_mut(..u32::from_be_bytes(header) as usize)
        .ok_or(io::ErrorKind::InvalidData)?;
    fill(stream, bytes, deadline)?;
    Ok(serde_json::from_slice(bytes)?)
}

/// A full local accept queue must not stall backup or restart reconciliation.
/// The station's systemd state directory supplies its expected account identity.
pub(super) fn request<T: DeserializeOwned>(endpoint: &str, body: &[u8]) -> io::Result<T> {
    let deadline = Instant::now() + Duration::from_secs(1);
    let owner = path("var/lib/rpt-advanced").metadata()?.uid();
    let address = SocketAddrUnix::new(path(endpoint))?;
    let socket = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    net::connect(&socket, &address)?;
    crate::worker::peer(&socket, owner).map_err(|_| io::ErrorKind::PermissionDenied)?;
    let mut stream = UnixStream::from(socket);
    stream.set_nonblocking(false)?;
    let hello: Hello = exchange(&mut stream, br#"{"versions":[1]}"#, deadline)?;
    if hello.version != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    exchange(&mut stream, body, deadline)
}

/// The read-only endpoint cannot admit or replay a restore request.
pub(super) fn observe() -> io::Result<Uuid> {
    let state: Health = request("run/rpt-advanced/station-probe.sock", br#"{"op":"health"}"#)?;
    state
        .active_revision
        .filter(|id| state.ready && !id.is_nil())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}
