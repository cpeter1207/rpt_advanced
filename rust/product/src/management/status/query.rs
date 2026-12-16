//! Typed station view of the released status selector and discovery descriptor.
use crate::{
    abi::{self, rptadv_status_api_v1 as Descriptor, rptadv_status_document_v1 as Document},
    management::{Fault, Id},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeSet, ffi::c_void, ptr, slice};

#[cfg(test)]
#[path = "query_tests.rs"]
mod provider_tests;

/// Borrow the installed library for the lifetime of Product, without retaining its output.
struct Provider {
    render: unsafe extern "C" fn(u32, *const u8, usize, *mut Document) -> i32,
    release: unsafe extern "C" fn(*mut c_void),
}

impl Provider {
    /// The linked descriptor is null or points to at least its advertised readable prefix.
    unsafe fn checked(ptr: *const Descriptor) -> Result<Self, Fault> {
        // SAFETY: read only the size word before borrowing the v1 prefix.
        let size = unsafe { ptr.cast::<u32>().as_ref() }.ok_or(Fault::Unavailable)?;
        if (*size as usize) < size_of::<Descriptor>() {
            return Err(Fault::Unavailable);
        }
        // SAFETY: the immutable table covers this complete prefix.
        let table = unsafe { &*ptr };
        if table.abi_version != abi::RPTADV_STATUS_ABI {
            return Err(Fault::Unavailable);
        }
        Ok(Self {
            render: table.render.ok_or(Fault::Unavailable)?,
            release: table.release.ok_or(Fault::Unavailable)?,
        })
    }

    fn read<T: DeserializeOwned>(operation: u32, input: &str) -> Result<T, Fault> {
        // SAFETY: Product links the provider SONAME and its getter is immutable.
        let provider = unsafe { Self::checked(abi::rptadv_status_descriptor_v1()) }?;
        let mut output = Document {
            owner: ptr::null_mut(),
            data: ptr::null(),
            len: 0,
        };
        // SAFETY: input is borrowed for this call only and the output slot is exclusive.
        if unsafe { (provider.render)(operation, input.as_ptr(), input.len(), &mut output) } != 0 {
            return Err(Fault::Malformed);
        }
        // SAFETY: this successful output and release operation belong to the same provider.
        unsafe { decode(output, provider.release) }
    }
}

/// Consume one successful handle. Any in-bounds, non-null span must be readable until release.
unsafe fn decode<T: DeserializeOwned>(
    output: Document,
    release: unsafe extern "C" fn(*mut c_void),
) -> Result<T, Fault> {
    // A v1 selector contains at most 128 UUIDs twice, as ports and in its canonical query.
    let result = if output.data.is_null() || !(1..=16 * 1024).contains(&output.len) {
        Err(Fault::Unavailable)
    } else {
        // SAFETY: the provider lends this bounded span until release.
        let bytes = unsafe { slice::from_raw_parts(output.data, output.len) };
        serde_json::from_slice(bytes).map_err(|_| Fault::Unavailable)
    };
    // SAFETY: deserialization borrows nothing. A malformed response still owns a handle.
    unsafe { release(output.owner) };
    result
}

/// Use the same discovery contract for HAL and generated OpenAPI.
pub(in crate::management) fn profile(stream: bool) -> Result<Value, Fault> {
    let operation = if stream {
        abi::rptadv_status_operation_RPTADV_STATUS_STREAM_PROFILE
    } else {
        abi::rptadv_status_operation_RPTADV_STATUS_SNAPSHOT_PROFILE
    };
    Provider::read(operation, "")
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Topic {
    Radio,
    Links,
    PhonePatch,
    Telemetry,
    Equipment,
    Resources,
    Diagnostics,
    Meters,
}

/// Only typed identities enter the station's record and subscriber indexes.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub(super) struct Selection {
    pub(super) site: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) all_ports: bool,
    #[serde(deserialize_with = "read_ports", serialize_with = "write_ports")]
    pub(super) ports: BTreeSet<Id>,
    pub(super) topics: BTreeSet<Topic>,
    /// Canonical provider query without the reader's cursor or meter cadence.
    #[serde(skip)]
    pub(super) selector: String,
}

fn read_ports<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<BTreeSet<Id>, D::Error> {
    Vec::<String>::deserialize(reader)?
        .into_iter()
        .map(|port| port.parse().map_err(serde::de::Error::custom))
        .collect()
}

fn write_ports<S: serde::Serializer>(ports: &BTreeSet<Id>, writer: S) -> Result<S::Ok, S::Error> {
    writer.collect_seq(ports.iter().map(ToString::to_string))
}

#[derive(Debug)]
pub(super) struct Query {
    pub(super) selection: Selection,
    pub(super) page: Option<(Id, usize)>,
    pub(super) meter_hz: Option<u8>,
}

impl Query {
    pub(super) fn parse(query: Option<&str>, stream: bool) -> Result<Self, Fault> {
        #[derive(Deserialize)]
        struct Parsed {
            selection: Selection,
            query: String,
            page: Option<(String, usize)>,
            meter_hz: Option<u8>,
        }
        let operation = if stream {
            abi::rptadv_status_operation_RPTADV_STATUS_STREAM
        } else {
            abi::rptadv_status_operation_RPTADV_STATUS_SNAPSHOT
        };
        let parsed: Parsed = Provider::read(operation, query.unwrap_or_default())?;
        Ok(Self {
            selection: Selection {
                selector: parsed.query,
                ..parsed.selection
            },
            page: parsed
                .page
                .map(|(id, index)| id.parse().map(|cursor| (cursor, index)))
                .transpose()
                .map_err(|_| Fault::Unavailable)?,
            meter_hz: parsed.meter_hz,
        })
    }
}
