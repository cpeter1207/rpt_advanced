//! Portable v1 status query and capability contract shared by snapshot and stream callers.
//! Only URI parsing, canonical selection and profile rendering happen here.
use serde_json::{Value, json};
use std::{ffi::c_void, ptr, slice, str};
use uuid::Uuid as Id;
mod query;

#[cfg(test)]
#[path = "tests/descriptor.rs"]
mod tests;

#[derive(Debug)]
enum Fault {
    Malformed,
}

/// Transport meter policy, in updates per second.
const STATUS_MAX_HZ: u8 = 15;
/// Supported meter publication cadences in updates per second.
const STATUS_METER_RATES: [u8; 5] = [1, 2, 5, 10, STATUS_MAX_HZ];

/// Capability descriptor for HAL and generated OpenAPI discovery.
fn profile(stream: bool) -> Value {
    let mut fields = json!({
        "default_scope":"site",
        "site_value":true,
        "all_ports_value":true,
        "repeatable_parameters":["port"],
        "topics":query::Topic::ALL,
        "default_topics":query::Topic::STATE,
        "meters_opt_in":true,
    });
    if stream {
        fields["subprotocol"] = json!("rptadv.status.v1");
        fields["frame_types"] = json!(["snapshot", "event", "meters", "resync_required"]);
        fields["default_meter_hz"] = json!(STATUS_MAX_HZ);
        fields["meter_hz"] = json!(STATUS_METER_RATES);
        fields["connection"] = json!({"authentication":"mutual_tls","browser_origin":"allow_list",
            "read_only":true,"idle_ping_seconds":15,"pong_timeout_seconds":15});
    }
    fields
}

/// Immutable JSON and its allocation owner. The bytes do not include a NUL terminator.
#[repr(C)]
#[derive(Default)]
pub struct Document {
    /// Pass this handle once to the descriptor's release operation.
    pub owner: *mut c_void,
    /// Borrowed until release, never a caller-owned buffer.
    pub data: *const u8,
    /// Number of UTF-8 bytes in data.
    pub len: usize,
}

/// Versioned entry points, immutable for the lifetime of the loaded object.
#[repr(C)]
pub struct Descriptor {
    /// Caller checks this before reading function pointers.
    pub struct_size: u32,
    /// Major ABI revision.
    pub abi_version: u32,
    /// Parse a snapshot (0) or stream (1) query, or request its capability profile (2, 3).
    pub render: unsafe extern "C" fn(u32, *const u8, usize, *mut Document) -> i32,
    /// Retire a successful output before unloading the library.
    pub release: unsafe extern "C" fn(*mut c_void),
}

/// Match the controller's maximum total HTTP header size. The public HTTP budget
/// additionally includes the route, request fields and headers.
const MAX_QUERY: usize = 16 * 1024;

fn render_value(kind: u32, bytes: &[u8]) -> Result<Value, Fault> {
    match kind {
        0 | 1 => {
            let text = str::from_utf8(bytes).map_err(|_| Fault::Malformed)?;
            let query = query::Query::parse(Some(text), kind == 1)?;
            Ok(json!({
                "selection":query.selection.document(),
                "query":query.selection.query(),
                "page":query.page.map(|(cursor,index)| (cursor.to_string(),index)),
                "meter_hz":query.meter_hz,
            }))
        }
        2 | 3 if bytes.is_empty() => Ok(profile(kind == 3)),
        _ => Err(Fault::Malformed),
    }
}

/// Caller lends readable bytes and one aligned, writable output slot with no live owner.
unsafe extern "C" fn render(kind: u32, input: *const u8, len: usize, out: *mut Document) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return -1;
    }
    // SAFETY: the caller supplies an exclusive output slot, valid for this call.
    unsafe { out.write(Document::default()) };
    if len > MAX_QUERY || (len != 0 && input.is_null()) {
        return -1;
    }
    let bytes = if len == 0 {
        &[]
    } else {
        // SAFETY: input is nonnull and points to len borrowed bytes by contract.
        unsafe { slice::from_raw_parts(input, len) }
    };
    let Ok(value) = render_value(kind, bytes) else {
        return -1;
    };
    let encoded = Box::new(value.to_string().into_bytes());
    let document = Document {
        data: encoded.as_ptr(),
        len: encoded.len(),
        owner: Box::into_raw(encoded).cast(),
    };
    // SAFETY: same output slot, after all reads of the caller's input.
    unsafe { out.write(document) };
    0
}

/// A null owner is inert. A live owner must come from this library exactly once.
unsafe extern "C" fn release(owner: *mut c_void) {
    if !owner.is_null() {
        // SAFETY: the caller returns the unique live handle allocated in render.
        drop(unsafe { Box::from_raw(owner.cast::<Vec<u8>>()) });
    }
}

static API: Descriptor = Descriptor {
    struct_size: size_of::<Descriptor>() as u32,
    abi_version: 1,
    render,
    release,
};

/// Return the static v1 descriptor. Callers borrow it until the library unloads.
#[unsafe(no_mangle)]
pub extern "C" fn rptadv_status_descriptor_v1() -> *const Descriptor {
    ptr::addr_of!(API)
}
