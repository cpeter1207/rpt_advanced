//! Private station channels negotiate a version only after checking the kernel peer UID.
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, ErrorKind};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    versions: Vec<u32>,
}

/// Effective UID of the dedicated service running this endpoint.
pub fn service_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// One authenticated Unix stream. Each endpoint chooses its own hard frame bound.
pub struct Channel<const LIMIT: u32>(UnixStream);

impl<const LIMIT: u32> Channel<LIMIT> {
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
        let length = self.0.read_u32().await?;
        if !(1..=LIMIT).contains(&length) {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut bytes = Zeroizing::new(vec![0; length as usize]);
        self.0.read_exact(&mut bytes).await?;
        Ok(bytes)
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
    pub async fn send(&mut self, value: &Value) -> io::Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(value)?);
        if bytes.len() > LIMIT as usize {
            return Err(ErrorKind::InvalidData.into());
        }
        self.0.write_u32(bytes.len() as u32).await?;
        self.0.write_all(&bytes).await
    }
}

#[cfg(test)]
mod tests;
