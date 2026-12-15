//! Private station channels negotiate a version only after checking the kernel peer UID.
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, ErrorKind};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    versions: Vec<u32>,
}

/// One authenticated Unix stream. Each endpoint chooses its own hard frame bound.
pub(crate) struct Channel<const LIMIT: u32>(UnixStream);

impl<const LIMIT: u32> Channel<LIMIT> {
    /// Reject unsupported versions and mismatched credentials before accepting operations.
    pub(crate) async fn negotiate(stream: UnixStream, uid: u32) -> io::Result<Self> {
        if stream.peer_cred()?.uid() != uid {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mut channel = Self(stream);
        let hello: Hello = serde_json::from_value(channel.receive().await?)?;
        if !hello.versions.contains(&1) {
            return Err(ErrorKind::Unsupported.into());
        }
        channel.send(&json!({"version":1})).await?;
        Ok(channel)
    }

    /// Check the big-endian length before allocation and reject duplicate JSON members.
    pub(crate) async fn receive(&mut self) -> io::Result<Value> {
        let length = self.0.read_u32().await?;
        if !(1..=LIMIT).contains(&length) {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![0; length as usize];
        self.0.read_exact(&mut bytes).await?;
        let value = rptadv_json::decode_value(&bytes).map_err(|_| ErrorKind::InvalidData)?;
        if !value.is_object() {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(value)
    }

    /// Check the complete encoded size before committing even a header to the peer.
    pub(crate) async fn send(&mut self, value: &Value) -> io::Result<()> {
        let bytes = serde_json::to_vec(value)?;
        if bytes.len() > LIMIT as usize {
            return Err(ErrorKind::InvalidData.into());
        }
        self.0.write_u32(bytes.len() as u32).await?;
        self.0.write_all(&bytes).await
    }
}
