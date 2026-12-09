//! Per-test native faults; ordinary calls forward directly to the real SpeexDSP DSO.
use super::abi;
use std::{cell::Cell, ffi::c_void, ptr};

thread_local! {
    static FAIL_INIT: Cell<bool> = const { Cell::new(false) };
    static FAIL_MARGIN: Cell<bool> = const { Cell::new(false) };
    static GET_RESPONSE: Cell<Option<(i32, u32)>> = const { Cell::new(None) };
}

pub(super) fn fail_init() {
    FAIL_INIT.set(true);
}

pub(super) fn fail_margin() {
    FAIL_MARGIN.set(true);
}

pub(super) fn get_response(kind: i32, span: u32) {
    GET_RESPONSE.set(Some((kind, span)));
}

pub(super) unsafe fn jitter_buffer_init(step: i32) -> *mut abi::JitterBuffer {
    if FAIL_INIT.replace(false) {
        ptr::null_mut()
    } else {
        unsafe { abi::jitter_buffer_init(step) }
    }
}

pub(super) unsafe fn jitter_buffer_ctl(
    context: *mut abi::JitterBuffer,
    request: i32,
    value: *mut c_void,
) -> i32 {
    if request == abi::JITTER_BUFFER_SET_MARGIN as i32 && FAIL_MARGIN.replace(false) {
        -1
    } else {
        unsafe { abi::jitter_buffer_ctl(context, request, value) }
    }
}

pub(super) unsafe fn jitter_buffer_get(
    context: *mut abi::JitterBuffer,
    packet: *mut abi::JitterBufferPacket,
    desired: i32,
    offset: *mut i32,
) -> i32 {
    if let Some((kind, span)) = GET_RESPONSE.replace(None) {
        unsafe { (*packet).span = span };
        kind
    } else {
        unsafe { abi::jitter_buffer_get(context, packet, desired, offset) }
    }
}
