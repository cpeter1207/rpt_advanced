//! Format-1 public working-tree catalog. Exact local keys never enter paths.
use super::candidate::{ResourceBinding, ResourceId, ResourceKind, ResourceScope};

use rptadv_controller_routes::resource::{Layout, PROFILES};

/// A dynamic path part is either a known canonical UUID or an explicit import token.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Member<'a> {
    /// Canonical existing member UUID.
    Existing(ResourceId),
    /// Explicit bounded request for a fresh identity.
    New(&'a str),
}

fn member(s: &str) -> Option<Member<'_>> {
    if let Some(token) = s.strip_prefix("new-") {
        return ((!token.is_empty() && token.len() <= 64)
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        .then_some(Member::New(token));
    }
    let id: ResourceId = s.parse().ok()?;
    (id.to_string() == s).then_some(Member::Existing(id))
}

/// Decoded file identity independent of all key strings and object contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CatalogFile<'a> {
    /// Owner directory, absent for the site.
    pub port: Option<Member<'a>>,
    /// Authoritative profile for this pathname.
    pub kind: ResourceKind,
    /// Member filename for repeatable resources.
    pub member: Option<Member<'a>>,
}

/// A valid catalog subdirectory or a fully classified resource leaf.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogPath<'a> {
    /// A permitted directory in the resource catalog.
    Directory,
    /// A recognized resource leaf.
    File(CatalogFile<'a>),
}

/// Interpret the exact slash-separated catalog path, excluding working/ itself.
pub fn classify(path: &str) -> Option<CatalogPath<'_>> {
    if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    if path == "ports" || path == "site" {
        return Some(CatalogPath::Directory);
    }
    let (port, tail) = if let Some(tail) = path.strip_prefix("site/") {
        (None, tail)
    } else {
        let rest = path.strip_prefix("ports/")?;
        let Some((part, tail)) = rest.split_once('/') else {
            member(rest)?;
            return Some(CatalogPath::Directory);
        };
        (Some(member(part)?), tail)
    };
    let protocols = if port.is_some() {
        "protocols"
    } else {
        "protocol-defaults"
    };
    for &(kind, name, layout) in PROFILES {
        if kind == ResourceKind::Device && port.is_some() {
            continue;
        }
        let body = match layout {
            Layout::File(file) => file.to_string(),
            Layout::Protocol => format!("{protocols}/{name}.json"),
            Layout::Collection(collection) => {
                if let Some(leaf) = tail
                    .strip_prefix(collection)
                    .and_then(|rest| rest.strip_prefix('/'))
                {
                    let member = member(leaf.strip_suffix(".json")?)?;
                    if kind.is_shared_equipment()
                        && port.is_some()
                        && matches!(member, Member::New(_))
                    {
                        return None;
                    }
                    return Some(CatalogPath::File(CatalogFile {
                        port,
                        kind,
                        member: Some(member),
                    }));
                }
                if collection == tail {
                    return Some(CatalogPath::Directory);
                }
                collection.to_owned()
            }
        };
        if body
            .strip_prefix(tail)
            .is_some_and(|suffix| suffix.starts_with('/'))
        {
            return Some(CatalogPath::Directory);
        }
        if body == tail {
            return Some(CatalogPath::File(CatalogFile {
                port,
                kind,
                member: None,
            }));
        }
    }
    None
}

/// Construct a canonical path using only fixed catalog names and assigned UUIDs.
pub fn relative_path(binding: ResourceBinding) -> String {
    let (scope, protocols) = match binding.scope {
        ResourceScope::Site(_) => ("site".to_owned(), "protocol-defaults"),
        ResourceScope::Port(id) => (format!("ports/{id}"), "protocols"),
    };
    match binding.kind.profile().1 {
        Layout::File(file) => format!("{scope}/{file}"),
        Layout::Protocol => format!("{scope}/{protocols}/{}.json", binding.kind.as_str()),
        Layout::Collection(dir) => format!("{scope}/{dir}/{}.json", binding.id),
    }
}
