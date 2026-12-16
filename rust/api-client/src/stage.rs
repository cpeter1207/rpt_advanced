//! Translate trusted route context and borrow the released authoring provider for one edit.
use super::Fault;
#[cfg(feature = "authoring")]
use crate::abi::rptadv_edit_v1 as Edit;
use crate::abi::{self, rptadv_controller_api_v1 as Descriptor, rptadv_stage_v1 as Output};
#[cfg(feature = "authoring")]
use rpt_advanced_core::management::patch::{
    PatchPolicy, PrivateChange, PrivateEdit, PrivateValue, StagedPatch,
};
#[cfg(feature = "authoring")]
use serde::Serialize;
use serde_json::Value;
use std::{ffi::c_void, ptr, slice};

#[cfg(all(test, feature = "authoring"))]
#[path = "stage_tests.rs"]
mod tests;

const BODY_LIMIT: usize = 1024 * 1024;
type Release = unsafe extern "C" fn(*mut c_void);

#[cfg(feature = "authoring")]
/// Only the authenticated route selects an operation and supplies its public prior.
pub enum Mode<'a> {
    Patch(&'a Value),
    Draft(&'a Value),
    Replace,
    AdminPatch(&'a Value),
    AdminReplace,
}

#[cfg(feature = "authoring")]
impl Mode<'_> {
    /// Preserve the route's existing mapping of a staging limit to an HTTP fault.
    pub fn stage(
        self,
        policy: &PatchPolicy<'_>,
        body: &[u8],
        limit: Fault,
    ) -> Result<StagedPatch, Fault> {
        #[derive(Serialize)]
        struct Context<'a> {
            mode: &'static str,
            prior: &'a Value,
            #[serde(flatten)]
            policy: &'a PatchPolicy<'a>,
        }
        let (mode, prior) = match self {
            Self::Patch(value) => ("patch", value),
            Self::Draft(value) => ("draft", value),
            Self::Replace => ("replace", &Value::Null),
            Self::AdminPatch(value) => ("admin_patch", value),
            Self::AdminReplace => ("admin_replace", &Value::Null),
        };
        let context = serde_json::to_vec(&Context {
            mode,
            prior,
            policy,
        })
        .map_err(|_| Fault::Unavailable)?;
        if body.len() > BODY_LIMIT || context.len() > 2 * BODY_LIMIT {
            return Err(limit);
        }
        // SAFETY: the linked getter returns an immutable descriptor for this process.
        let provider = unsafe { Provider::checked(abi::rptadv_controller_api_descriptor_v1()) }?;
        let mut output = empty_output();
        // SAFETY: context and request are distinct and live throughout the call.
        // HTTP retains and wipes the original request including all private tokens.
        let status = unsafe {
            (provider.stage)(
                context.as_ptr(),
                context.len(),
                body.as_ptr(),
                body.len(),
                &mut output,
            )
        };
        if status != 0 {
            return Err(fault(status, limit));
        }
        // SAFETY: the same provider owns every successful span and its release function.
        unsafe { adopt(output, policy.secret_slots.len(), provider.release) }
    }
}

#[cfg(feature = "authoring")]
/// The public HTTP contract reports a category only, never supplied operation data.
fn fault(status: i32, limit: Fault) -> Fault {
    match status {
        1 => Fault::Malformed,
        2 => limit,
        3..=5 => Fault::Invalid,
        6 => Fault::Conflict,
        _ => Fault::Unavailable,
    }
}

fn empty_output() -> Output {
    Output {
        owner: ptr::null_mut(),
        data: ptr::null(),
        len: 0,
        edits: ptr::null(),
        edit_count: 0,
        operation: usize::MAX,
    }
}

/// Generate the public document once, using only trusted owner availability and status metadata.
pub fn describe(input: &rptadv_controller_routes::schema::Description) -> Result<Value, Fault> {
    let context = serde_json::to_vec(input).map_err(|_| Fault::Unavailable)?;
    // SAFETY: the linked library supplies a process-lifetime table with a size prefix.
    let provider = unsafe { Provider::checked(abi::rptadv_controller_api_descriptor_v1()) }?;
    let mut output = empty_output();
    // SAFETY: the serialized description stays alive for the call and the output is exclusive.
    let code = unsafe { (provider.describe)(context.as_ptr(), context.len(), &mut output) };
    if code != 0 {
        return Err(Fault::Unavailable);
    }
    // SAFETY: this entry point uses the same owned public result with zero private slots.
    let body = unsafe { public(&output) };
    // SAFETY: retire the borrowed spans even on a malformed result.
    unsafe { (provider.release)(output.owner) };
    body
}

struct Provider {
    describe: unsafe extern "C" fn(*const u8, usize, *mut Output) -> i32,
    #[cfg(feature = "authoring")]
    stage: unsafe extern "C" fn(*const u8, usize, *const u8, usize, *mut Output) -> i32,
    release: Release,
}

impl Provider {
    /// The getter may return null or a table with a shorter advertised prefix.
    unsafe fn checked(ptr: *const Descriptor) -> Result<Self, Fault> {
        // SAFETY: borrow only the initial size word until the v1 prefix is available.
        let size = unsafe { ptr.cast::<usize>().as_ref() }.ok_or(Fault::Unavailable)?;
        if *size < size_of::<Descriptor>() {
            return Err(Fault::Unavailable);
        }
        // SAFETY: the immutable descriptor covers the required prefix.
        let table = unsafe { &*ptr };
        if table.abi_version != abi::RPTADV_CONTROLLER_API_ABI {
            return Err(Fault::Unavailable);
        }
        Ok(Self {
            #[cfg(feature = "authoring")]
            stage: table.stage.ok_or(Fault::Unavailable)?,
            describe: table.describe.ok_or(Fault::Unavailable)?,
            release: table.release.ok_or(Fault::Unavailable)?,
        })
    }
}

/// The provider guarantees readable storage for every aligned, non-empty bounded span.
unsafe fn span<'a, T>(data: *const T, len: usize, limit: usize) -> Result<&'a [T], Fault> {
    if data.is_null() || !data.is_aligned() || !(1..=limit).contains(&len) {
        return Err(Fault::Unavailable);
    }
    // SAFETY: caller holds the output owner and supplies the byte or policy-slot bound.
    Ok(unsafe { slice::from_raw_parts(data, len) })
}

#[cfg(feature = "authoring")]
/// Retire one successful output even when a later slot invalidates the whole stage.
unsafe fn adopt(output: Output, slots: usize, release: Release) -> Result<StagedPatch, Fault> {
    // SAFETY: output spans belong to the still-live owner. Only owned data can escape.
    let staged = unsafe { unpack(&output, slots) };
    // SAFETY: the provider wipes its copy of all private edits at this sole release.
    unsafe { release(output.owner) };
    staged
}

#[cfg(feature = "authoring")]
/// Copy private tokens directly into their existing zeroizing station owners.
unsafe fn unpack(output: &Output, slots: usize) -> Result<StagedPatch, Fault> {
    // SAFETY: the original owner still holds the borrowed bytes.
    let authoring = unsafe { public(output) }?;
    let edits = if output.edit_count == 0 {
        &[][..]
    } else {
        // SAFETY: there is at most one record per trusted slot.
        unsafe { span(output.edits, output.edit_count, slots) }?
    };
    let mut private_edits = Vec::with_capacity(edits.len());
    let mut next = 0;
    for &Edit { slot, data, len } in edits {
        if !(next..slots).contains(&slot) {
            return Err(Fault::Unavailable);
        }
        next = slot + 1;
        let change = if data.is_null() && len == 0 {
            PrivateChange::Remove
        } else {
            // SAFETY: tokens borrow the provider until the copy into PrivateValue.
            let bytes = unsafe { span(data, len, BODY_LIMIT) }?;
            let token = rptadv_json::decode_borrowed(bytes).map_err(|_| Fault::Unavailable)?;
            PrivateChange::Set(PrivateValue::from_token(&token))
        };
        private_edits.push(PrivateEdit { slot, change });
    }
    Ok(StagedPatch {
        authoring,
        private_edits,
    })
}

/// Copy one bounded object from the installed provider while its owner is live.
unsafe fn public(output: &Output) -> Result<Value, Fault> {
    // SAFETY: the public authoring body is bounded independently of the private edits.
    let public = unsafe { span(output.data, output.len, BODY_LIMIT) }?;
    let authoring: Value = serde_json::from_slice(public).map_err(|_| Fault::Unavailable)?;
    if !authoring.is_object() {
        return Err(Fault::Unavailable);
    }
    Ok(authoring)
}
