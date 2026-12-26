//! AllStarLink account authority and external directory format shared by both hosts.

use std::num::{NonZeroU16, NonZeroU64};

/// Exact local identity supplied by the authenticated product selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Authority {
    /// Registered local port UUID, independent of the operator's display key.
    pub station: [u8; 16],
    /// Registered account UUID. Deleting and recreating an account changes this.
    pub account: [u8; 16],
    /// Generation of this account authority, stable for retained peer media.
    pub generation: NonZeroU64,
    /// Numeric IAX called/calling number on the wire.
    pub wire: NonZeroU64,
    /// UDP port shared by accounts at this local endpoint.
    pub port: NonZeroU16,
}

/// Extract the first record for the exact remote node in an Asterisk `[extnodes]` section.
pub fn directory_record<'a>(contents: &'a str, remote: &str) -> Option<&'a str> {
    let mut extnodes = false;
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            extnodes = &line[1..line.len() - 1] == "extnodes";
            continue;
        }
        if !extnodes || line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        let Some((node, value)) = line.split_once('=') else {
            continue;
        };
        if node.trim() == remote {
            return Some(value.trim());
        }
    }
    None
}

#[cfg(target_os = "linux")]
pub mod group;

#[cfg(target_os = "linux")]
mod worker;

#[cfg(target_os = "linux")]
pub mod registration;
