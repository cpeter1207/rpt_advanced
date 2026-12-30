//! Controller API authoring policy.
use crate::patch;

use crate::patch::{PatchLimits, PatchPolicy, PrivateChange, PrivateEdit};
use rptadv_json::{BorrowedChildren, BorrowedValue};
use serde::Deserialize;
use serde_json::Value;
use std::{ffi::c_void, ptr, slice};

// Product management/authoring.rs. Keep exactly the HTTP staging limits.
const LIMITS: PatchLimits = PatchLimits {
    request_bytes: 1024 * 1024,
    operations: 512,
    pointer_bytes: 2048,
    pointer_tokens: 64,
    number_bytes: 128,
    stage_bytes: 1024 * 1024,
    stage_depth: 96,
};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Patch,
    Draft,
    Replace,
    AdminPatch,
    AdminReplace,
}

/// Supplied only by the authorized route owner. Never merge HTTP input into this policy.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Context {
    mode: Mode,
    prior: Value,
    writable: Vec<String>,
    server_owned: Vec<String>,
    secret_slots: Vec<String>,
}

fn has_admin_hash(value: &BorrowedValue<'_>) -> bool {
    match &value.children {
        BorrowedChildren::Object(fields) => {
            fields.contains_key("lock_hash")
                || fields.contains_key("unlock_hash")
                || fields.values().any(has_admin_hash)
        }
        BorrowedChildren::Array(items) => items.iter().any(has_admin_hash),
        BorrowedChildren::Scalar => false,
    }
}

fn allow_admin_array(path: &jsonptr::Pointer, value: &BorrowedValue<'_>) -> bool {
    path.as_str() == "/configuration/admin" && !has_admin_hash(value)
}

/// A borrowed companion to the public result. Null data means explicit removal.
#[repr(C)]
pub struct Edit {
    slot: usize,
    data: *const u8,
    len: usize,
}

struct Owner {
    public: Vec<u8>,
    edits: Vec<Edit>,
    // Keep edits in their original zeroizing owners until the descriptor releases them.
    _private: Vec<PrivateEdit>,
}

/// Caller-owned output slot. All returned byte ranges are read-only and expire at release.
#[repr(C)]
#[derive(Default)]
pub struct Output {
    owner: *mut c_void,
    data: *const u8,
    len: usize,
    edits: *const Edit,
    edit_count: usize,
    operation: usize,
}

/// Stable layout of the v1 entry points.
#[repr(C)]
pub struct Descriptor {
    struct_size: usize,
    abi_version: u32,
    stage: unsafe extern "C" fn(*const u8, usize, *const u8, usize, *mut Output) -> i32,
    release: unsafe extern "C" fn(*mut c_void),
    describe: unsafe extern "C" fn(*const u8, usize, *mut Output) -> i32,
}

fn paths(items: &[String]) -> Vec<&str> {
    items.iter().map(String::as_str).collect()
}

fn prepare(ctx: Context, body: &[u8]) -> Result<Owner, patch::PatchError> {
    let policy = PatchPolicy {
        writable: &paths(&ctx.writable),
        server_owned: &paths(&ctx.server_owned),
        secret_slots: &paths(&ctx.secret_slots),
    };
    let staged = match ctx.mode {
        Mode::Patch => patch::stage_patch(&ctx.prior, body, &policy, LIMITS),
        Mode::Draft => patch::stage_draft_patch(&ctx.prior, body, &policy, LIMITS),
        Mode::Replace => patch::stage_replacement(body, &policy, LIMITS),
        Mode::AdminPatch => {
            patch::stage_profile_patch(&ctx.prior, body, &policy, LIMITS, allow_admin_array)
        }
        Mode::AdminReplace => {
            patch::stage_profile_replacement(body, &policy, LIMITS, Some(allow_admin_array))
        }
    }?;
    let edits = staged
        .private_edits
        .iter()
        .map(|edit| {
            let (data, len) = match &edit.change {
                PrivateChange::Remove => (ptr::null(), 0),
                PrivateChange::Set(token) => (token.as_json().as_ptr(), token.as_json().len()),
            };
            Edit {
                slot: edit.slot,
                data,
                len,
            }
        })
        .collect();
    Ok(Owner {
        public: staged.authoring.to_string().into_bytes(),
        edits,
        _private: staged.private_edits,
    })
}

/// The caller lends two bounded buffers and an exclusive output slot. No input is retained.
unsafe extern "C" fn stage(
    context: *const u8,
    context_len: usize,
    body: *const u8,
    len: usize,
    out: *mut Output,
) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return -1;
    }
    // SAFETY: The caller reserves one aligned slot that cannot overlap either input.
    unsafe {
        out.write(Output {
            operation: usize::MAX,
            ..Output::default()
        })
    };
    if context.is_null()
        || body.is_null()
        || context_len > 2 * LIMITS.stage_bytes
        || len > LIMITS.request_bytes
    {
        return -1;
    }
    // SAFETY: Both lengths fit isize and point to caller-owned readable ranges.
    let (trusted, input) = unsafe {
        (
            slice::from_raw_parts(context, context_len),
            slice::from_raw_parts(body, len),
        )
    };
    let Ok(ctx) = serde_json::from_slice(trusted) else {
        return -1;
    };
    let owner = match prepare(ctx, input) {
        Ok(result) => Box::new(result),
        Err(error) => {
            // SAFETY: The output slot was initialized above.
            unsafe {
                (*out).operation = error.operation.unwrap_or(usize::MAX);
            }
            return error.kind as i32;
        }
    };
    // SAFETY: the caller exclusively owns the initialized slot.
    unsafe { publish(owner, out) }
}

/// Render a public document from trusted host capabilities, without any authoring authority.
unsafe extern "C" fn describe(context: *const u8, len: usize, out: *mut Output) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return -1;
    }
    // SAFETY: an aligned output slot is exclusively reserved by the caller.
    unsafe {
        out.write(Output {
            operation: usize::MAX,
            ..Output::default()
        })
    };
    if context.is_null() || len > LIMITS.request_bytes {
        return -1;
    }
    // SAFETY: the caller lends this bounded readable buffer for one call.
    let bytes = unsafe { slice::from_raw_parts(context, len) };
    let Ok(input) = serde_json::from_slice::<crate::schema::Description>(bytes) else {
        return -1;
    };
    let document = crate::openapi::document(&input.mount, &input.routes(), input.stream_profile);
    let owner = Box::new(Owner {
        public: document.to_string().into_bytes(),
        edits: Vec::new(),
        _private: Vec::new(),
    });
    // SAFETY: the successful caller owns the result until the matching release.
    unsafe { publish(owner, out) }
}

/// Return the common v1 result layout for both edits and public documents.
unsafe fn publish(owner: Box<Owner>, out: *mut Output) -> i32 {
    // SAFETY: The heap allocations remain alive until the matching release.
    unsafe {
        out.write(Output {
            data: owner.public.as_ptr(),
            len: owner.public.len(),
            edits: owner.edits.as_ptr(),
            edit_count: owner.edits.len(),
            owner: Box::into_raw(owner).cast(),
            operation: usize::MAX,
        });
    }
    0
}

/// Consume a successful result exactly once. Null denotes no result.
unsafe extern "C" fn release(owner: *mut c_void) {
    if !owner.is_null() {
        // SAFETY: The caller returns only a live pointer created by this descriptor.
        drop(unsafe { Box::from_raw(owner.cast::<Owner>()) });
    }
}

static API: Descriptor = Descriptor {
    struct_size: size_of::<Descriptor>(),
    abi_version: 1,
    stage,
    release,
    describe,
};

/// Borrow this immutable descriptor while the dynamic library remains loaded.
#[unsafe(no_mangle)]
pub extern "C" fn rptadv_controller_api_descriptor_v1() -> *const Descriptor {
    &API
}

#[cfg(test)]
#[path = "tests/abi.rs"]
mod tests;
