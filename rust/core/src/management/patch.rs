//! Trusted authoring policy and the typed result adopted from the shared provider.

use rptadv_json::BorrowedValue;
use serde_json::Value;
use std::fmt;
use zeroize::Zeroizing;

/// Configuration for one resource's sparse authoring projection.
#[derive(serde::Serialize)]
pub struct PatchPolicy<'a> {
    /// RFC 6901 pointers granting access to authoring subtrees.
    pub writable: &'a [&'a str],
    /// RFC 6901 pointers for excluded server-owned object members.
    ///
    /// Protected paths use stable object members, without array ancestors.
    pub server_owned: &'a [&'a str],
    /// RFC 6901 object-member pointers for existing credential owners' slots.
    ///
    /// Slots must be distinct and their parent objects must exist in the
    /// initial authoring body. Derive them from public ownership alone.
    pub secret_slots: &'a [&'a str],
}

/// Disposable public authoring stage and its companion private edits.
pub struct StagedPatch {
    /// Final sparse authoring body with write-only slots omitted.
    pub authoring: Value,
    /// Last explicit change to each touched slot, in policy slot order.
    pub private_edits: Vec<PrivateEdit>,
}

impl fmt::Debug for StagedPatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StagedPatch")
            .field("private_edit_count", &self.private_edits.len())
            .finish_non_exhaustive()
    }
}

/// A companion credential edit for a known owner.
#[derive(Debug)]
pub struct PrivateEdit {
    /// Index in the resource policy's secret-slot list.
    pub slot: usize,
    /// Final explicit edit for the selected credential handler.
    pub change: PrivateChange,
}

/// Explicit intent for the selected credential handler.
#[derive(Debug)]
pub enum PrivateChange {
    /// Supplied JSON, pending handler validation and interpretation.
    Set(PrivateValue),
    /// Explicit slot removal.
    Remove,
}

/// Opaque JSON token with zeroizing ownership and redacted diagnostics.
pub struct PrivateValue(Zeroizing<Vec<u8>>);

impl PrivateValue {
    /// Retain a private token from a bounded, duplicate-checked create or replacement request.
    pub fn from_token(token: &BorrowedValue<'_>) -> Self {
        Self(Zeroizing::new(token.raw().as_bytes().to_vec()))
    }

    /// Encode a string produced by a private handler without entering the public stage.
    pub fn from_string(value: &str) -> Result<Self, serde_json::Error> {
        Ok(Self(Zeroizing::new(serde_json::to_vec(value)?)))
    }

    /// Borrow the supplied JSON for credential validation after profile resolution.
    pub fn as_json(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for PrivateValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PrivateValue(..)")
    }
}
