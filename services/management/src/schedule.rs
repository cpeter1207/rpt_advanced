//! Borrow the released hron provider for one captured minute. The table,
//! validation and provider compatibility fixtures follow the controller.
use crate::Result;
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
};

#[link(name = "rptadvschedule")]
unsafe extern "C" {
    fn rptadv_recurrence_descriptor() -> *const Descriptor;
}
/// Inclusive lower bound of a provider Unix-second query.
pub const MIN_SECOND: i64 = -62_135_510_400;
/// Exclusive upper bound of a provider Unix-second query.
pub const END_SECOND: i64 = 253_402_128_000;
type Handle = *mut c_void;
type Query = unsafe extern "C" fn(*const c_void, i64, *mut i64) -> i32;
type Create = unsafe extern "C" fn(*const u8, u32, *const u8, u32, *mut Handle) -> i32;
#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    size: u32,
    version: u32,
    name: *const c_char,
    min_second: i64,
    end_second: i64,
    create: Option<Create>,
    destroy: Option<unsafe extern "C" fn(Handle)>,
    clone_handle: Option<unsafe extern "C" fn(*const c_void, *mut Handle) -> i32>,
    equal: Option<unsafe extern "C" fn(*const c_void, *const c_void, *mut u32) -> i32>,
    zone: Option<unsafe extern "C" fn(*const c_void) -> *const c_char>,
    match_minute: Option<Query>,
    next_after: Option<Query>,
    previous_before: Option<Query>,
}
unsafe fn validate(pointer: *const Descriptor) -> Result<&'static Descriptor> {
    // Read only the prefix until the provider proves the complete structure is available.
    if pointer.is_null()
        || unsafe { ptr::addr_of!((*pointer).size).read() } < size_of::<Descriptor>() as u32
        || unsafe { ptr::addr_of!((*pointer).version).read() } != 1
    {
        return Err("schedule_unavailable");
    }
    let d = unsafe { &*pointer };
    if d.name.is_null()
        || unsafe { CStr::from_ptr(d.name) } != c"rptadv.recurrence"
        || d.min_second != MIN_SECOND
        || d.end_second != END_SECOND
        || d.create.is_none()
        || d.destroy.is_none()
        || d.clone_handle.is_none()
        || d.equal.is_none()
        || d.zone.is_none()
        || d.match_minute.is_none()
        || d.next_after.is_none()
        || d.previous_before.is_none()
    {
        return Err("schedule_unavailable");
    }
    Ok(d)
}

/// Timezone and UTC seconds obtained from one compiled schedule.
#[derive(Debug)]
pub struct Occurrences {
    pub zone: String,
    pub due: Option<i64>,
    pub next: Option<i64>,
}

/// Only the current minute may be dispatched, including after downtime.
pub fn evaluate(at: &str, zone: Option<&str>, now: i64) -> Result<Occurrences> {
    // The provider owns this immutable table for the lifetime of the process.
    let descriptor = unsafe { validate(rptadv_recurrence_descriptor())? };
    let (tz, len) = zone.map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len()));
    let mut handle = ptr::null_mut();
    // All inputs borrow bounded service strings through this synchronous call.
    let code = unsafe {
        descriptor.create.unwrap()(
            at.as_ptr(),
            at.len().try_into().map_err(|_| "invalid_schedule")?,
            tz,
            len.try_into().map_err(|_| "invalid_schedule")?,
            &mut handle,
        )
    };
    if code != 0 {
        return Err("invalid_schedule");
    }
    let query = |op: Query| {
        let mut out = 0;
        // The returned handle stays owned until both queries finish.
        match unsafe { op(handle, now, &mut out) } {
            1 => Ok(Some(out)),
            0 => Ok(None),
            _ => Err("invalid_schedule"),
        }
    };
    // A successful ABI-1 create guarantees an owned handle and canonical zone.
    let zone = unsafe { CStr::from_ptr(descriptor.zone.unwrap()(handle)) }
        .to_string_lossy()
        .into_owned();
    let due = query(descriptor.match_minute.unwrap());
    let next = query(descriptor.next_after.unwrap());
    unsafe { descriptor.destroy.unwrap()(handle) };
    Ok(Occurrences {
        zone,
        due: due?,
        next: next?,
    })
}

#[cfg(test)]
mod tests;
