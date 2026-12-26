//! Private station channels negotiate a version only after checking the kernel peer UID.
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType, recvmsg,
    sendmsg, socketpair, sockopt,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, ErrorKind, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::AsFd,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use zeroize::Zeroizing;

/// PID 1 disables this socket at more than six dispatches in a
/// minute. Retain the last five attempts across successful rejoins and
/// leave headroom for a separate station activation.
#[derive(Default)]
pub struct Activations([Option<tokio::time::Instant>; 5]);

impl Activations {
    /// Earliest safe next connection given a proposed retry time.
    pub fn earliest(&self, now: tokio::time::Instant) -> tokio::time::Instant {
        self.0[0].map_or(now, |oldest| {
            now.max(oldest + std::time::Duration::from_secs(61))
        })
    }

    /// Account for a connection before attempting it, including initial activation.
    pub fn record(&mut self, now: tokio::time::Instant) {
        self.0.rotate_left(1);
        self.0[4] = Some(now);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    versions: Vec<u32>,
}

/// Effective UID of the dedicated service running this endpoint.
pub fn service_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Resolve an installed, dedicated service account at startup without making
/// station initialization depend on a remote name or identity provider.
pub fn local_service_uid(account: &str) -> io::Result<u32> {
    lookup_uid(&std::fs::read_to_string("/etc/passwd")?, account)
}

fn lookup_uid(users: &str, account: &str) -> io::Result<u32> {
    let records = users.lines().map(|row| {
        let mut fields = row.split(':');
        let name = fields.next().unwrap_or_default();
        let uid = fields.nth(1).and_then(|field| field.parse::<u32>().ok());
        (name, uid)
    });
    let mut matches = records.clone().filter(|(name, _)| *name == account);
    let uid = matches
        .next()
        .and_then(|(_, uid)| uid)
        .filter(|uid| (1..u32::MAX).contains(uid))
        .ok_or(ErrorKind::NotFound)?;
    if matches.next().is_some() || records.filter(|(_, id)| *id == Some(uid)).count() != 1 {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(uid)
}

/// One authenticated Unix stream. Each endpoint chooses its own hard frame bound.
pub struct Channel<const LIMIT: u32>(UnixStream);

/// One previously authenticated channel temporarily detached from its old reactor.
pub struct DetachedChannel<const LIMIT: u32>(std::os::unix::net::UnixStream);

impl<const LIMIT: u32> DetachedChannel<LIMIT> {
    /// Register the same descriptor with the currently entered Tokio runtime.
    pub fn bind(self) -> io::Result<Channel<LIMIT>> {
        UnixStream::from_std(self.0).map(Channel)
    }
}

/// Borrow the authenticated stream for a negotiated descriptor transfer.
/// Finish the ancillary message before resuming framed JSON reads or writes.
impl<const LIMIT: u32> AsRef<UnixStream> for Channel<LIMIT> {
    fn as_ref(&self) -> &UnixStream {
        &self.0
    }
}

/// The byte and its rights are indivisible on both ends of the handoff.
fn marker_length(count: usize) -> io::Result<()> {
    if count != 1 {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(())
}

/// A failed control-buffer reservation must not send a bare marker.
fn send_child_marker(
    parent: &UnixStream,
    marker: u8,
    remote: &impl AsFd,
    bytes: &mut [MaybeUninit<u8>],
) -> io::Result<()> {
    let mut ancillary = SendAncillaryBuffer::new(bytes);
    let descriptor = [remote.as_fd()];
    if !ancillary.push(SendAncillaryMessage::ScmRights(&descriptor)) {
        return Err(ErrorKind::InvalidData.into());
    }
    marker_length(sendmsg(
        parent,
        &[IoSlice::new(&[marker])],
        &mut ancillary,
        SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
    )?)
}

/// Require a known child process and exactly the identity of its parent peer.
fn child_identity(expected: (u32, Option<i32>), actual: (u32, Option<i32>)) -> io::Result<()> {
    if actual.0 != expected.0 || actual.1.is_none() || actual.1 != expected.1 {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

/// Only an immediate EOF can confirm that a reset ended at a frame boundary.
async fn confirm_reset(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    error: io::Error,
) -> io::Result<usize> {
    if error.kind() == ErrorKind::ConnectionReset && matches!(reader.read(&mut [0]).await, Ok(0)) {
        return Ok(0);
    }
    Err(error)
}

impl<const LIMIT: u32> Channel<LIMIT> {
    /// Consume the authenticated channel at a frame boundary before another
    /// reactor takes ownership. This preserves the descriptor and wire state
    /// without a second hello or dependence on the former runtime.
    pub fn detach(self) -> io::Result<DetachedChannel<LIMIT>> {
        self.0.into_std().map(DetachedChannel)
    }

    /// Offer an anonymous, bounded child stream on an already authenticated
    /// parent at the agreed ancillary-frame boundary. No second handshake is
    /// performed; the caller must match the parent attachment receipt before
    /// sending on this returned endpoint.
    pub fn offer_child_stream(parent: &UnixStream, marker: u8) -> io::Result<Self> {
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (local, remote) = socketpair(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
        let local = UnixStream::from_std(std::os::unix::net::UnixStream::from(local))?;
        let mut bytes = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        send_child_marker(parent, marker, &remote, &mut bytes)?;
        Ok(Self(local))
    }

    /// Receive exactly one matching child marker at the agreed boundary.
    /// Only a pre-marker WouldBlock is retryable. The child must be an
    /// anonymous Unix stream from this authenticated parent process.
    /// An exact consumed marker with invalid child type or credentials is
    /// PermissionDenied; malformed ancillary framing is terminal InvalidData.
    pub fn accept_child_stream(parent: &UnixStream, marker: u8) -> io::Result<Self> {
        let expected = parent.peer_cred()?;
        let mut bytes = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = RecvAncillaryBuffer::new(&mut bytes);
        let mut frame = [0];
        let read = recvmsg(
            parent,
            &mut [IoSliceMut::new(&mut frame)],
            &mut ancillary,
            RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC,
        )?;
        marker_length(read.bytes)?;
        if frame != [marker] || read.flags.contains(ReturnFlags::CTRUNC) {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut messages = ancillary.drain();
        let (Some(RecvAncillaryMessage::ScmRights(mut rights)), None) =
            (messages.next(), messages.next())
        else {
            return Err(ErrorKind::InvalidData.into());
        };
        let socket = rights.next().ok_or(ErrorKind::InvalidData)?;
        if rights.next().is_some() {
            return Err(ErrorKind::InvalidData.into());
        }
        if sockopt::socket_type(&socket).ok() != Some(SocketType::STREAM)
            || sockopt::socket_domain(&socket).ok() != Some(AddressFamily::UNIX)
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let stream: std::os::unix::net::UnixStream = socket.into();
        stream.set_nonblocking(true)?;
        let stream = UnixStream::from_std(stream)?;
        let actual = stream
            .peer_cred()
            .map_err(|_| ErrorKind::PermissionDenied)?;
        child_identity(
            (expected.uid(), expected.pid()),
            (actual.uid(), actual.pid()),
        )?;
        Ok(Self(stream))
    }

    fn authenticated(stream: UnixStream, uid: u32, pid: Option<i32>) -> io::Result<Self> {
        let peer = stream.peer_cred()?;
        if peer.uid() != uid || pid.is_some() && peer.pid() != pid {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(Self(stream))
    }

    /// Verify the expected server identity before proposing the supported protocol.
    pub async fn connect(stream: UnixStream, uid: u32, pid: Option<i32>) -> io::Result<Self> {
        let mut channel = Self::authenticated(stream, uid, pid)?;
        channel.send(&json!({"versions":[1]})).await?;
        if channel.receive().await? != json!({"version":1}) {
            return Err(ErrorKind::Unsupported.into());
        }
        Ok(channel)
    }

    /// Reject unsupported versions and mismatched credentials before accepting operations.
    pub async fn negotiate(stream: UnixStream, uid: u32) -> io::Result<Self> {
        let mut channel = Self::authenticated(stream, uid, None)?;
        let hello: Hello = serde_json::from_value(channel.receive().await?)?;
        if !hello.versions.contains(&1) {
            return Err(ErrorKind::Unsupported.into());
        }
        channel.send(&json!({"version":1})).await?;
        Ok(channel)
    }

    /// Bound before allocation and wipe even a partial frame on cancellation or error.
    /// Callers borrowing private fields must validate their own schema and duplicates.
    pub async fn receive_bytes(&mut self) -> io::Result<Zeroizing<Vec<u8>>> {
        self.receive_frame()
            .await?
            .ok_or_else(|| ErrorKind::UnexpectedEof.into())
    }

    /// Only EOF before the first header byte is a clean frame-boundary close.
    /// A short header or payload is still an error.
    pub async fn receive_frame(&mut self) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        self.read_frame(false).await
    }

    /// For a read-only poll, a reset before the first reply byte can be
    /// followed by a confirmed EOF. The caller must still retire the stream.
    pub async fn receive_frame_or_reset(&mut self) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        self.read_frame(true).await
    }

    async fn read_frame(&mut self, allow_reset: bool) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        let mut header = [0; 4];
        let received = match self.0.read(&mut header).await {
            Err(error) if allow_reset => confirm_reset(&mut self.0, error).await?,
            result => result?,
        };
        if received == 0 {
            return Ok(None);
        }
        if received < header.len() {
            self.0.read_exact(&mut header[received..]).await?;
        }
        let length = u32::from_be_bytes(header);
        if !(1..=LIMIT).contains(&length) {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut bytes = Zeroizing::new(vec![0; length as usize]);
        self.0.read_exact(&mut bytes).await?;
        Ok(Some(bytes))
    }

    /// Decode one public object and reject duplicate JSON members.
    pub async fn receive(&mut self) -> io::Result<Value> {
        let bytes = self.receive_bytes().await?;
        let value = rptadv_json::decode_value(&bytes).map_err(|_| ErrorKind::InvalidData)?;
        if !value.is_object() {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(value)
    }

    /// Check the complete encoded size before committing even a header to the peer.
    pub async fn send(&mut self, value: &impl serde::Serialize) -> io::Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(value)?);
        self.send_bytes(&bytes).await
    }

    /// Write one pre-encoded frame without copying a caller-owned private buffer.
    pub async fn send_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !(1..=LIMIT as usize).contains(&bytes.len()) {
            return Err(ErrorKind::InvalidData.into());
        }
        self.0.write_u32(bytes.len() as u32).await?;
        self.0.write_all(bytes).await
    }

    /// Wait for disconnection or unexpected pipelining during a single outstanding
    /// operation. The caller must retire this channel if the wait completes.
    pub async fn interrupted(&mut self) {
        let _ = self.0.read_u8().await;
    }
}

#[cfg(test)]
mod tests;
