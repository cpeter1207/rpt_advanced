//! Public-Asterisk implementation of the portable product host-services table.

use crate::bindings as abi;
type EchoHostContext = HostContext;
mod managed_asl;
#[path = "../../peer-support/frontend/managed_echo.rs"]
mod managed_echo;
mod station_binding;
pub(crate) use managed_asl::Handoff;

#[cfg(test)]
#[path = "services/echo_tests.rs"]
pub(crate) mod echo_tests;

use crate::{
    bindings as ffi,
    connection::Connection,
    link::{
        directory,
        peer_io::{Input, PeerIo},
    },
    radio::Radio,
};
use rptadv_peer_support::echolink::{
    abi as echo,
    host::{HostPeer, Registration},
};
use std::{
    ffi::{CString, c_char, c_void},
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::Arc,
};

pub(crate) unsafe fn text<'a>(pointer: *const c_char, length: usize) -> Option<&'a str> {
    if length > isize::MAX as usize || (pointer.is_null() && length != 0) {
        return None;
    }
    let bytes = if length == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(pointer.cast(), length) }
    };
    std::str::from_utf8(bytes).ok()
}

pub(crate) fn boundary<T>(fallback: T, operation: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(operation)).unwrap_or(fallback)
}

unsafe extern "C" fn local_time(
    _context: *mut c_void,
    seconds: i64,
    result: *mut ffi::rptadv_local_time_v1,
) -> i32 {
    boundary(-1, || {
        let Some(result) = (unsafe { result.as_mut() }) else {
            return -1;
        };
        if result.struct_size < size_of::<ffi::rptadv_local_time_v1>() as u32 {
            return -1;
        }
        let seconds: ffi::time_t = seconds;
        let mut local = std::mem::MaybeUninit::<ffi::tm>::uninit();
        if unsafe { ffi::localtime_r(&seconds, local.as_mut_ptr()) }.is_null() {
            result.valid = 0;
            return 0;
        }
        let local = unsafe { local.assume_init() };
        let Ok(year) = u16::try_from(i64::from(local.tm_year) + 1900) else {
            result.valid = 0;
            return 0;
        };
        result.valid = 1;
        result.year = year;
        result.month = (local.tm_mon + 1) as u8;
        result.day = local.tm_mday as u8;
        result.weekday = local.tm_wday as u8;
        result.hour = local.tm_hour as u8;
        result.minute = local.tm_min as u8;
        result.second = local.tm_sec as u8;
        0
    })
}
unsafe extern "C" fn command_notice(
    _context: *mut c_void,
    local: *const c_char,
    length: usize,
    completed: u32,
) {
    boundary((), || {
        let Some(local) =
            (unsafe { text(local, length) }).and_then(|value| CString::new(value).ok())
        else {
            return;
        };
        unsafe {
            ffi::ast_log(
                ffi::__LOG_NOTICE as i32,
                c"rust/asterisk/services.rs".as_ptr(),
                0,
                c"command".as_ptr(),
                c"rpt_advanced: node %s link command %s\n".as_ptr(),
                local.as_ptr(),
                if completed != 0 {
                    c"completed"
                } else {
                    c"failed"
                }
                .as_ptr(),
            );
        }
    });
}
unsafe extern "C" fn scheduler_notice(_: *mut c_void, pointer: *const c_char, length: usize) {
    boundary((), || {
        let Some(text) =
            (unsafe { text(pointer, length) }).and_then(|value| CString::new(value).ok())
        else {
            return;
        };
        unsafe {
            ffi::ast_log(
                ffi::__LOG_WARNING as i32,
                c"rust/asterisk/services.rs".as_ptr(),
                0,
                c"scheduler".as_ptr(),
                c"rpt_advanced: %s\n".as_ptr(),
                text.as_ptr(),
            );
        }
    });
}
/// Metadata-only account failures on the existing host control owner.
pub(crate) fn echo_notice(message: &str) {
    boundary((), || {
        let Ok(message) = CString::new(message) else {
            return;
        };
        unsafe {
            ffi::ast_log(
                ffi::__LOG_ERROR as i32,
                c"rust/asterisk/services.rs".as_ptr(),
                0,
                c"echolink".as_ptr(),
                c"rpt_advanced: EchoLink: %s\n".as_ptr(),
                message.as_ptr(),
            )
        };
    });
}
struct ReservedRadio {
    binding: Option<Arc<station_binding::Plan>>,
    radio: Option<Radio>,
    name: CString,
    metadata: ffi::rptadv_radio_metadata_v1,
}
#[cfg(test)]
unsafe extern "C" fn radio_open(
    _context: *mut c_void,
    name: *const c_char,
    length: usize,
    maximum: usize,
    output: *mut *mut c_void,
) -> i32 {
    boundary(-1, || {
        let Some(output) = (unsafe { output.as_mut() }) else {
            return -1;
        };
        *output = ptr::null_mut();
        let Some(identity) = (unsafe { text(name, length) }) else {
            return -1;
        };
        let channel = match identity.split_once('\0') {
            Some((node, channel)) if !node.is_empty() && !channel.is_empty() => channel,
            Some(_) => return -1,
            None => identity,
        };
        let Some(channel) = CString::new(channel).ok() else {
            return -1;
        };
        let radio =
            Connection::open(&channel).and_then(|connection| connection.into_radio(maximum));
        match radio {
            Ok(radio) => {
                *output = Box::into_raw(Box::new(ReservedRadio {
                    binding: None,
                    radio: Some(radio),
                    name: channel,
                    metadata: None,
                }))
                .cast();
                0
            }
            Err(_) => -1,
        }
    })
}
unsafe extern "C" fn radio_control(
    _context: *mut c_void,
    radio: *mut c_void,
    request: *mut ffi::rptadv_radio_control_v1,
    _sink: ffi::rptadv_text_sink_v1,
    _sink_context: *mut c_void,
) -> i32 {
    boundary(-1, || {
        if request.is_null() {
            return -1;
        }
        // SAFETY: this control ABI supplies a readable size/version prefix.
        let header = unsafe { request.cast::<[u32; 2]>().read_unaligned() };
        if (header[0] as usize) < size_of::<ffi::rptadv_radio_control_v1>() || header[1] != 1 {
            return -1;
        }
        // SAFETY: the caller lends this unique reservation and complete request prefix.
        let Some(reserved) = (unsafe { radio.cast::<ReservedRadio>().as_mut() }) else {
            return -1;
        };
        let operation = unsafe { ptr::addr_of!((*request).operation).read_unaligned() };
        if operation == ffi::RPTADV_RADIO_CONTROL_BIND_FEEDBACK {
            type Request = ffi::rptadv_radio_feedback_binding_v1;
            if header[0] as usize != size_of::<Request>() {
                return -1;
            }
            // SAFETY: the checked size/version advertises the complete feedback wrapper.
            let wrapped = unsafe { &mut *request.cast::<Request>() };
            if wrapped.reserved != 0
                || wrapped.accepted_abi_version != 0
                || wrapped.port.struct_size as usize != size_of_val(&wrapped.port)
                || wrapped.port.abi_version != ffi::URP_RADIO_FEEDBACK_ABI_VERSION
            {
                return -1;
            }
            let Some(radio) = reserved.radio.as_mut() else {
                return -7;
            };
            // SAFETY: Product retains the copied port's callback context through channel hangup.
            let result = unsafe { radio.attach_feedback(wrapped.port) };
            if result == 0 {
                wrapped.accepted_abi_version = 1;
            }
            return result;
        }
        if operation == ffi::RPTADV_RADIO_CONTROL_PHYSICAL_STATUS {
            // The released channel descriptor's status function takes its private provider
            // handle, not this public Asterisk channel. No acknowledged typed option exists.
            return -7;
        }
        if header[0] as usize != size_of::<ffi::rptadv_radio_control_v1>() {
            return -1;
        }
        // SAFETY: ordinary operations access only the validated base record.
        let request = unsafe { &mut *request };
        if request.operation != 7 {
            return -7;
        }
        if request.command.struct_size as usize != size_of::<ffi::UrpAstChannelCommand>()
            || request.command.abi_version != 1
            || request.command.command != ffi::URP_AST_COMMAND_GET_RECEIVE_POLICY
            || request.command.target != 0
        {
            return -1;
        }
        let Some(radio) = reserved.radio.as_mut() else {
            return -1;
        };
        radio.receive_policy(&mut request.command)
    })
}

unsafe extern "C" fn radio_activate(
    _context: *mut c_void,
    radio: *mut c_void,
    receive: ffi::rptadv_radio_receive_v3,
    receive_context: *mut c_void,
    transmit: ffi::rptadv_radio_transmit_v3,
    transmit_context: *mut c_void,
) -> i32 {
    boundary(-1, || {
        let Some(reserved) = (unsafe { radio.cast::<ReservedRadio>().as_mut() }) else {
            return -1;
        };
        let Some(radio) = reserved.radio.as_mut() else {
            return -1;
        };
        if receive.is_none() || transmit.is_none() {
            drop(reserved.radio.take());
            return -1;
        }
        let mut direct = ffi::UrpAstDirectCallbacks {
            struct_size: size_of::<ffi::UrpAstDirectCallbacks>() as u32,
            abi_version: ffi::URP_AST_DIRECT_CALLBACKS_ABI_VERSION,
            receive_context,
            receive,
            transmit_context,
            transmit,
            accepted_abi_version: 0,
            metadata: reserved.metadata,
        };
        if unsafe { radio.attach_direct(&mut direct) }.is_ok()
            && radio.start(&reserved.name).is_ok()
        {
            return 0;
        }
        // Keep a possibly partially started channel and both callback contexts.
        // The product polls safe retirement before releasing its complete worker.
        -1
    })
}
unsafe extern "C" fn radio_metadata_bind(
    _: *mut c_void,
    radio: *mut c_void,
    metadata: ffi::rptadv_radio_metadata_v1,
) -> i32 {
    boundary(-1, || {
        // SAFETY: the serialized host lends its retained reservation.
        let Some(reserved) = (unsafe { radio.cast::<ReservedRadio>().as_mut() }) else {
            return -1;
        };
        if reserved.radio.is_none() {
            return -1;
        }
        reserved.metadata = metadata;
        0
    })
}
unsafe extern "C" fn radio_destroy(_context: *mut c_void, radio: *mut c_void) {
    boundary((), || {
        if !radio.is_null() {
            unsafe { drop(Box::from_raw(radio.cast::<ReservedRadio>())) };
        }
    });
}

unsafe fn remote_control(radio: *mut c_void, request: &mut ffi::UrpAstRemoteControl) -> i32 {
    // SAFETY: the product retains this serialized reservation through dispatch.
    let Some(reserved) = (unsafe { radio.cast::<ReservedRadio>().as_mut() }) else {
        return -1;
    };
    let Some(radio) = reserved.radio.as_mut() else {
        return if request.operation == ffi::URP_AST_REMOTE_QUIESCE {
            0
        } else {
            -7
        };
    };
    radio.remote_control(request)
}
fn remote_envelope(operation: u32) -> ffi::UrpAstRemoteControl {
    // SAFETY: the envelope is a flat record of scalar values and nullable output pointers.
    let mut request: ffi::UrpAstRemoteControl = unsafe { std::mem::zeroed() };
    request.struct_size = size_of::<ffi::UrpAstRemoteControl>() as u32;
    request.abi_version = ffi::URP_AST_REMOTE_OPTION_ABI_VERSION;
    request.operation = operation;
    request
}
unsafe extern "C" fn radio_service(_: *mut c_void, radio: *mut c_void) -> i32 {
    boundary(-1, || {
        // SAFETY: the serialized host retains this reservation throughout the option.
        unsafe { remote_control(radio, &mut remote_envelope(ffi::URP_AST_REMOTE_SERVICE)) }
    })
}
unsafe extern "C" fn radio_quiesce(_: *mut c_void, radio: *mut c_void) -> i32 {
    boundary(-1, || {
        // SAFETY: pending results retain channel and callback ownership in the caller.
        unsafe { remote_control(radio, &mut remote_envelope(ffi::URP_AST_REMOTE_QUIESCE)) }
    })
}

unsafe extern "C" fn radio_ready(_: *mut c_void, radio: *mut c_void) -> i32 {
    boundary(-1, || {
        // SAFETY: the existing channel owner serializes this copied query.
        unsafe { remote_control(radio, &mut remote_envelope(ffi::URP_AST_REMOTE_READY)) }
    })
}
unsafe extern "C" fn radio_remote_submit(
    _: *mut c_void,
    radio: *mut c_void,
    operation: *const ffi::UrpRemoteOperation,
    flags: u32,
    output: *mut ffi::rptadv_remote_ticket_v1,
) -> i32 {
    boundary(-1, || {
        // SAFETY: the caller lends complete exclusive output storage.
        let Some(output) = (unsafe { output.as_mut() }) else {
            return -1;
        };
        // SAFETY: a zero ticket is an empty, non-owning output record.
        *output = unsafe { std::mem::zeroed() };
        // SAFETY: the input is borrowed for this synchronous option only.
        let Some(operation) = (unsafe { operation.as_ref() }) else {
            return -1;
        };
        let mut request = remote_envelope(ffi::URP_AST_REMOTE_SUBMIT);
        request.request = *operation;
        request.source_flags = flags;
        // SAFETY: input and output remain valid through serialized dispatch.
        let code = unsafe { remote_control(radio, &mut request) };
        if code == 0 {
            let ticket = request.ticket;
            let Some(destroy) = ticket.destroy else {
                return -7;
            };
            if ticket.context.is_null() {
                return -7;
            }
            let (Some(source), Some(take)) = (ticket.source, ticket.take) else {
                // SAFETY: a partial transfer still supplied its own matching destructor.
                unsafe { destroy(ticket.context) };
                return -7;
            };
            let mut callbacks = rptadv_peer_support::remote_ticket::Ticket {
                context: ticket.context,
                source,
                take,
                destroy,
            };
            // SAFETY: the remote operation succeeded on this still-live serialized reservation.
            let reserved = unsafe { &*radio.cast::<ReservedRadio>() };
            if let Some(plan) = &reserved.binding {
                callbacks = callbacks.retaining(plan.clone());
            }
            *output = ffi::rptadv_remote_ticket_v1 {
                struct_size: size_of::<ffi::rptadv_remote_ticket_v1>() as u32,
                abi_version: ticket.abi_version,
                context: callbacks.context,
                source: Some(callbacks.source),
                take: Some(callbacks.take),
                destroy: Some(callbacks.destroy),
            };
        }
        code
    })
}
/// Serialize one site option through the already-reserved channel; never open hardware here.
unsafe fn site_control(radio: *mut c_void, request: &mut ffi::UrpAstSiteControl) -> i32 {
    let Some(reserved) = (unsafe { radio.cast::<ReservedRadio>().as_mut() }) else {
        return -1;
    };
    reserved
        .radio
        .as_mut()
        .map_or(-1, |radio| radio.site_control(request))
}

fn site_request(operation: u32, bank: u32) -> ffi::UrpAstSiteControl {
    // SAFETY: this C record contains only integers and nested integer records.
    let mut request: ffi::UrpAstSiteControl = unsafe { std::mem::zeroed() };
    request.struct_size = size_of::<ffi::UrpAstSiteControl>() as u32;
    request.abi_version = ffi::URP_AST_SITE_OPTION_ABI_VERSION;
    request.operation = operation;
    request.bank = bank;
    request
}

unsafe extern "C" fn radio_site_bind(
    _: *mut c_void,
    radio: *mut c_void,
    bank: u32,
    binding: *const ffi::UrpAstSiteBinding,
) -> i32 {
    boundary(-1, || {
        let Some(binding) = (unsafe { binding.as_ref() }) else {
            return -1;
        };
        let mut request = site_request(ffi::URP_AST_SITE_BIND, bank);
        request.binding = *binding;
        unsafe { site_control(radio, &mut request) }
    })
}

unsafe extern "C" fn radio_site_publish(
    _: *mut c_void,
    radio: *mut c_void,
    bank: u32,
    output: *const ffi::UrpAstSiteRequest,
) -> i32 {
    boundary(-1, || {
        let Some(output) = (unsafe { output.as_ref() }) else {
            return -1;
        };
        let mut request = site_request(ffi::URP_AST_SITE_PUBLISH, bank);
        request.request = *output;
        unsafe { site_control(radio, &mut request) }
    })
}

unsafe extern "C" fn radio_site_snapshot(
    _: *mut c_void,
    radio: *mut c_void,
    bank: u32,
    output: *mut ffi::UrpAstSiteSnapshot,
) -> i32 {
    boundary(-1, || {
        let Some(output) = (unsafe { output.as_mut() }) else {
            return -1;
        };
        let mut request = site_request(ffi::URP_AST_SITE_SNAPSHOT, bank);
        request.snapshot = *output;
        let result = unsafe { site_control(radio, &mut request) };
        if result == 0 {
            *output = request.snapshot;
        }
        result
    })
}

unsafe extern "C" fn peer_dial(
    context: *mut c_void,
    destination: *const c_char,
    destination_length: usize,
    local: *const c_char,
    local_length: usize,
    maximum: usize,
    current: ffi::rptadv_current_v1,
    current_context: *mut c_void,
    output: *mut *mut c_void,
) -> i32 {
    boundary(-1, || {
        let Some(output) = (unsafe { output.as_mut() }) else {
            return -1;
        };
        *output = ptr::null_mut();
        let values = unsafe {
            (
                text(destination, destination_length),
                text(local, local_length),
            )
        };
        let (Some(destination), Some(local), Some(current)) = (values.0, values.1, current) else {
            return -1;
        };
        if let Some(remote) = destination.strip_prefix("EchoLink/") {
            if unsafe { current(current_context) } == 0 {
                return -1;
            }
            let Some(context) = (unsafe { context.cast::<HostContext>().as_ref() }) else {
                return -1;
            };
            let peer = remote
                .parse::<u32>()
                .ok()
                .and_then(|node| context.managed_echo.as_ref()?.dial(local, node));
            let Some(peer) = peer else {
                return -1;
            };
            if unsafe { current(current_context) } == 0 {
                return -1;
            }
            *output = Box::into_raw(Box::new(PeerHandle::Echo(peer))).cast();
            return 0;
        }
        let (Ok(destination), Ok(local)) = (CString::new(destination), CString::new(local)) else {
            return -1;
        };
        match PeerIo::dial(&destination, &local, maximum, || unsafe {
            current(current_context) != 0
        }) {
            Ok(peer) => {
                let remote = destination
                    .to_str()
                    .ok()
                    .and_then(|value| value.rsplit_once('/'))
                    .map(|(_, node)| node)
                    .unwrap_or("");
                *output = into_raw(peer, local.to_str().unwrap_or(""), remote);
                0
            }
            Err(_) => -1,
        }
    })
}
unsafe extern "C" fn peer_rate(_context: *mut c_void, peer: *const c_void) -> u32 {
    boundary(0, || match unsafe { peer.cast::<PeerHandle>().as_ref() } {
        Some(HostPeer::Phone(call)) => call.rate(),
        Some(HostPeer::Echo(_)) => 8000,
        Some(HostPeer::Iax(peer)) => peer.io.rate(),
        None => 0,
    })
}
unsafe extern "C" fn peer_bind_radio(
    context: *mut c_void,
    peer: *mut c_void,
    radio: *mut c_void,
) -> i32 {
    boundary(-1, || {
        if let Some(HostPeer::Echo(peer)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
            if !echo_current(context, peer) {
                return -1;
            }
            return unsafe { radio.cast::<ReservedRadio>().as_ref() }
                .map_or(-1, |radio| if radio.radio.is_some() { 0 } else { -1 });
        }
        // SAFETY: the product lends uniquely owned peer/radio handles on control.
        let (Some(peer), Some(reserved)) = (unsafe {
            (
                iax_peer_mut(peer).map(|peer| &mut peer.io),
                radio.cast::<ReservedRadio>().as_ref(),
            )
        }) else {
            return -1;
        };
        reserved
            .radio
            .as_ref()
            .map_or(-1, |radio| radio.bind_peer(peer).map_or(-1, |()| 0))
    })
}
unsafe extern "C" fn peer_ready(_context: *mut c_void, peer: *mut c_void) -> i32 {
    if let Some(HostPeer::Phone(call)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
        return i32::from(call.established());
    }
    boundary(-1, || {
        let Some(peer) = (unsafe { iax_peer_mut(peer).map(|peer| &mut peer.io) }) else {
            return -1;
        };
        match peer.ready() {
            Ok(ready) => i32::from(ready),
            Err(crate::Error::RemoteHangup) => ffi::RPTADV_PEER_REMOTE_HANGUP,
            Err(_) => -1,
        }
    })
}
unsafe extern "C" fn peer_read(
    _context: *mut c_void,
    peer: *mut c_void,
    event: ffi::rptadv_peer_event_v1,
    event_context: *mut c_void,
) -> i32 {
    boundary(-1, || {
        let (Some(peer), Some(event)) = (
            unsafe { iax_peer_mut(peer).map(|peer| &mut peer.io) },
            event,
        ) else {
            return -1;
        };
        let result = peer.read(|input| unsafe {
            match input {
                Input::Text(bytes) => event(event_context, 1, bytes.as_ptr().cast(), bytes.len()),
                Input::Digit(digit) => {
                    let digit = digit as u8;
                    event(event_context, 2, ptr::from_ref(&digit).cast(), 1);
                }
                Input::Audio(samples) => {
                    event(event_context, 3, samples.as_ptr().cast(), samples.len());
                }
            }
        });
        match result {
            Ok(()) => 0,
            Err(crate::Error::RemoteHangup) => ffi::RPTADV_PEER_REMOTE_HANGUP,
            Err(_) => -1,
        }
    })
}
unsafe extern "C" fn peer_send_text(
    _context: *mut c_void,
    peer: *mut c_void,
    text_pointer: *const c_char,
    length: usize,
) -> i32 {
    boundary(-1, || {
        let Some(peer) = (unsafe { iax_peer_mut(peer).map(|peer| &mut peer.io) }) else {
            return -1;
        };
        let Some(text) = (unsafe { text(text_pointer, length) }) else {
            return -1;
        };
        let Ok(text) = CString::new(text) else {
            return -1;
        };
        peer.send_text(&text).map_or(-1, |()| 0)
    })
}
unsafe extern "C" fn peer_send_digit(_context: *mut c_void, peer: *mut c_void, digit: u8) -> i32 {
    if let Some(HostPeer::Phone(call)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
        return call.send_digit(digit).unwrap_or(-1);
    }
    boundary(-1, || {
        unsafe { iax_peer_mut(peer).map(|peer| &mut peer.io) }
            .ok_or(())
            .and_then(|peer| peer.send_digit(digit as char).map_err(|_| ()))
            .map_or(-1, |()| 0)
    })
}
unsafe extern "C" fn peer_write(
    _context: *mut c_void,
    peer: *mut c_void,
    samples: *const f32,
    count: usize,
) -> i32 {
    boundary(-1, || {
        let Some(peer) = (unsafe { iax_peer_mut(peer).map(|peer| &mut peer.io) }) else {
            return -1;
        };
        if samples.is_null() && count != 0 {
            return -1;
        }
        let samples = if count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(samples, count) }
        };
        peer.write(samples).map_or(-1, |()| 0)
    })
}
unsafe extern "C" fn peer_destroy(_context: *mut c_void, peer: *mut c_void) {
    boundary((), || {
        if !peer.is_null() {
            unsafe { drop(Box::from_raw(peer.cast::<PeerHandle>())) };
        }
    });
}

// Only Echo QSOs use provider serial/prepared callbacks here. Native Asterisk
// channels retain their existing PCM worker and never receive these capabilities.
unsafe fn echo_peer<'a>(
    peer: *const c_void,
) -> Option<&'a std::sync::Arc<rptadv_peer_support::echolink::host::Peer>> {
    match unsafe { peer.cast::<PeerHandle>().as_ref() }? {
        HostPeer::Echo(peer) => Some(peer),
        HostPeer::Iax(_) | HostPeer::Phone(_) => None,
    }
}

enum SourceRegistration {
    Echo(Registration),
    Phone(rptadv_private_phone_host::calls::Registration),
}
fn echo_current(context: *mut c_void, peer: &rptadv_peer_support::echolink::host::Peer) -> bool {
    unsafe { context.cast::<HostContext>().as_ref() }.is_none_or(|host| {
        host.managed_echo
            .as_ref()
            .is_some_and(|managed| managed.current(peer))
    })
}
unsafe extern "C" fn peer_step_attach(
    context: *mut c_void,
    peer: *mut c_void,
    step: ffi::rptadv_peer_step_v1,
    step_context: *mut c_void,
    output: *mut *mut c_void,
) -> i32 {
    boundary(-1, || {
        let Some(output) = (unsafe { output.as_mut() }) else {
            return -1;
        };
        *output = ptr::null_mut();
        if let Some(HostPeer::Phone(call)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
            let Some(step) = step else {
                return -1;
            };
            return match unsafe { call.attach(step, step_context) } {
                Ok(token) => {
                    *output = Box::into_raw(Box::new(SourceRegistration::Phone(token))).cast();
                    0
                }
                Err(_) => -1,
            };
        }
        let Some(peer) = (unsafe { echo_peer(peer) }).cloned() else {
            return -1;
        };
        if !echo_current(context, &peer) {
            return -1;
        }
        match unsafe { peer.attach(step, step_context) } {
            Ok(token) if echo_current(context, &peer) => {
                *output = Box::into_raw(Box::new(SourceRegistration::Echo(token))).cast();
                0
            }
            Ok(token) => {
                token.stop();
                drop(token);
                -1
            }
            Err(_) => -1,
        }
    })
}
unsafe extern "C" fn peer_step_stop(_: *mut c_void, token: *mut c_void) {
    match unsafe { token.cast::<SourceRegistration>().as_ref() } {
        Some(SourceRegistration::Echo(token)) => token.stop(),
        Some(SourceRegistration::Phone(token)) => token.request_stop(),
        None => {}
    }
}
unsafe extern "C" fn peer_step_wake(_: *mut c_void, token: *mut c_void) {
    match unsafe { token.cast::<SourceRegistration>().as_ref() } {
        Some(SourceRegistration::Echo(token)) => token.wake(),
        Some(SourceRegistration::Phone(token)) => token.wake(),
        None => {}
    }
}
unsafe extern "C" fn peer_step_detach(_: *mut c_void, token: *mut c_void) {
    if !token.is_null() {
        unsafe { drop(Box::from_raw(token.cast::<SourceRegistration>())) };
    }
}
unsafe extern "C" fn peer_set_deadline(_: *mut c_void, peer: *mut c_void, after: u64) -> i32 {
    if let Some(HostPeer::Phone(call)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
        return call.set_deadline(after).map_or(-1, |()| 0);
    }
    unsafe { echo_peer(peer) }.map_or(-1, |peer| {
        unsafe { peer.set_deadline(after) }.map_or(-1, |()| 0)
    })
}
unsafe extern "C" fn peer_prepare_audio(
    _: *mut c_void,
    peer: *mut c_void,
    pcm: *const f32,
    count: usize,
    output: *mut u8,
    capacity: usize,
    flush: u32,
    result: *mut ffi::rptadv_codec_encode_result_v1,
) -> i32 {
    if let Some(HostPeer::Phone(call)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
        return unsafe {
            rptadv_private_phone_host::frontend::prepare_audio(
                call,
                pcm,
                count,
                output,
                capacity,
                flush,
                result.cast(),
            )
        };
    }
    boundary(-1, || {
        let Some(peer) = (unsafe { echo_peer(peer) }) else {
            return -1;
        };
        if result.is_null()
            || unsafe { ptr::addr_of!((*result).struct_size).read() }
                < size_of::<ffi::rptadv_codec_encode_result_v1>() as u32
            || count > isize::MAX as usize / size_of::<f32>()
            || capacity > isize::MAX as usize
            || (count != 0 && pcm.is_null())
            || (capacity != 0 && output.is_null())
        {
            return -1;
        }
        let pcm = if count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(pcm, count) }
        };
        let output = if capacity == 0 {
            &mut []
        } else {
            unsafe { std::slice::from_raw_parts_mut(output, capacity) }
        };
        unsafe { peer.prepare_audio(pcm, output, flush, result.cast()) }
            .map_or(-1, |()| unsafe { (*result).status as i32 })
    })
}
unsafe extern "C" fn peer_reset_encoder(_: *mut c_void, peer: *mut c_void) -> i32 {
    if let Some(HostPeer::Phone(call)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
        return call.reset_encoder().map_or(-1, |()| 0);
    }
    unsafe { echo_peer(peer) }.map_or(-1, |peer| {
        unsafe { peer.reset_encoder() }.map_or(-1, |()| 0)
    })
}
unsafe extern "C" fn peer_send_prepared(
    _: *mut c_void,
    peer: *mut c_void,
    bytes: *const u8,
    count: usize,
    frames: u32,
    timestamp: u32,
) -> i32 {
    if let Some(HostPeer::Phone(_)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
        return -1;
    }
    boundary(-1, || {
        let Some(peer) = (unsafe { echo_peer(peer) }) else {
            return -1;
        };
        if count > isize::MAX as usize || (bytes.is_null() && count != 0) {
            return -1;
        }
        let bytes = if count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(bytes, count) }
        };
        match unsafe { peer.send_prepared(bytes, frames, timestamp) } {
            Ok(true) => 0,
            Ok(false) => 1,
            Err(_) => -1,
        }
    })
}
unsafe extern "C" fn peer_elapsed_ms(_: *mut c_void, peer: *mut c_void) -> u32 {
    if let Some(HostPeer::Phone(call)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
        return call.elapsed_ms().unwrap_or(u32::MAX);
    }
    unsafe { echo_peer(peer) }
        .and_then(|peer| peer.elapsed_ms().ok())
        .map_or(0, |value| value.min(u64::from(u32::MAX)) as u32)
}

unsafe extern "C" fn peer_observe(
    _: *mut c_void,
    peer: *mut c_void,
    output: *mut ffi::rptadv_peer_observation_v1,
) -> i32 {
    boundary(-1, || {
        if output.is_null()
            || unsafe { ptr::addr_of!((*output).struct_size).read() }
                < size_of::<ffi::rptadv_peer_observation_v1>() as u32
            || unsafe { ptr::addr_of!((*output).abi_version).read() } != 1
        {
            return -1;
        }
        let Some(peer) = (unsafe { echo_peer(peer) }) else {
            return -1;
        };
        let raw = match unsafe { peer.observe() } {
            Ok(raw) => raw,
            Err(_) => return -1,
        };
        let mut result: ffi::rptadv_peer_observation_v1 = unsafe { std::mem::zeroed() };
        result.struct_size = size_of::<ffi::rptadv_peer_observation_v1>() as u32;
        result.abi_version = 1;
        result.echo_valid = 1;
        result.ingress_overflow_drops = raw.ingress_full_packets;
        result.ingress_queued_packets = raw.ingress_queued_packets;
        result.ingress_capacity_packets = raw.ingress_capacity_packets;
        result.echo_ingress_bytes = raw.ingress_retained_bytes;
        result.jitter_queued_packets = raw.jitter.queued_packets;
        result.jitter_delay_samples = raw.jitter.delay_samples;
        result.jitter_buffered_span_samples = raw.jitter.buffered_samples;
        result.jitter_duplicate_drops = raw.jitter.duplicate_drops;
        result.jitter_late_drops = raw.jitter.late_drops;
        result.jitter_full_drops = raw.jitter.full_drops;
        result.jitter_missing_samples = raw.jitter.missing_samples;
        result.jitter_insertion_samples = raw.jitter.insertion_samples;
        result.jitter_skipped_samples = raw.jitter.skipped_samples;
        result.jitter_limit_resets = raw.jitter.limit_resets;
        result.jitter_overload_drops = raw.jitter.overload_drops;
        result.jitter_overload_span_samples = raw.jitter.overload_samples;
        result.egress_datagrams = raw.direct_datagrams;
        result.egress_would_block = raw.blocked_sends;
        result.echo_state = raw.state;
        result.echo_first_cause = raw.first_cause;
        result.echo_codec = raw.codec;
        result.echo_raw_receiving = raw.raw_receiving;
        result.echo_selected = raw.selected;
        result.echo_transport = raw.transport;
        result.echo_last_valid_age_ms = raw.last_valid_age_ms;
        result.echo_heartbeat_due_ms = raw.heartbeat_due_ms;
        result.echo_liveness_due_ms = raw.liveness_due_ms;
        result.echo_retained_age_ms = raw.retained_age_ms;
        result.echo_stale_packets = raw.stale_packets;
        result.echo_malformed_packets = raw.malformed_packets;
        result.echo_out_of_order_packets = raw.out_of_order_packets;
        result.echo_codec_plc_samples = raw.codec_plc_samples;
        result.echo_fallback_gap_samples = raw.fallback_gap_samples;
        result.echo_proxy_admitted = raw.proxy_admitted;
        result.echo_text_admitted = raw.text_admitted;
        result.echo_text_rejected = raw.text_rejected;
        result.echo_cause_detail = raw.cause_detail;
        unsafe { ptr::write(output, result) };
        0
    })
}

unsafe extern "C" fn peer_read_source(
    _: *mut c_void,
    peer: *mut c_void,
    completion: u32,
    sink: *const ffi::rptadv_peer_source_sink_v1,
    text: ffi::rptadv_peer_source_text_v1,
    text_context: *mut c_void,
    output: *mut ffi::rptadv_peer_source_result_v1,
) -> i32 {
    if let Some(HostPeer::Phone(call)) = unsafe { peer.cast::<PeerHandle>().as_ref() } {
        return unsafe {
            rptadv_private_phone_host::frontend::read(call, completion, sink.cast(), output.cast())
        };
    }
    boundary(-1, || {
        if output.is_null()
            || unsafe { ptr::addr_of!((*output).struct_size).read() }
                < size_of::<ffi::rptadv_peer_source_result_v1>() as u32
            || unsafe { ptr::addr_of!((*output).abi_version).read() } != 1
        {
            return -1;
        }
        let Some(peer) = (unsafe { echo_peer(peer) }) else {
            return -1;
        };
        let output = unsafe { &mut *output };
        // Echo consumes only the original 32-byte source prefix, including when
        // the sender can also provide ordered private-phone digits and timing.
        let Ok(sink) = (unsafe { echo::PcmSink::from_host_prefix(sink.cast()) }) else {
            return -1;
        };
        struct Text {
            callback: ffi::rptadv_peer_source_text_v1,
            context: *mut c_void,
        }
        unsafe extern "C" fn forward(
            context: *mut c_void,
            sender: echo::ByteSpan,
            body: echo::ByteSpan,
        ) {
            let text = unsafe { &*context.cast::<Text>() };
            if let Some(callback) = text.callback {
                unsafe {
                    callback(
                        text.context,
                        ffi::rptadv_peer_bytes_v1 {
                            data: sender.data,
                            length: sender.length,
                        },
                        ffi::rptadv_peer_bytes_v1 {
                            data: body.data,
                            length: body.length,
                        },
                    )
                };
            }
        }
        let mut text = Text {
            callback: text,
            context: text_context,
        };
        match unsafe {
            peer.read(
                completion,
                sink.as_ref(),
                Some(forward),
                ptr::from_mut(&mut text).cast(),
            )
        } {
            Ok(result) => {
                output.progress = result.progress;
                output.activity = result.activity;
                output.finish_pending = result.finish_pending;
                output.state = result.state;
                output.represented_node_number = result.represented_node_number;
                0
            }
            Err(_) => -1,
        }
    })
}

unsafe extern "C" fn peer_send_human_text(
    _: *mut c_void,
    peer: *mut c_void,
    sender: ffi::rptadv_peer_bytes_v1,
    body: ffi::rptadv_peer_bytes_v1,
) -> i32 {
    boundary(-1, || {
        let Some(peer) = (unsafe { peer.cast::<PeerHandle>().as_ref() }) else {
            return -1;
        };
        let span = |value: ffi::rptadv_peer_bytes_v1| echo::ByteSpan {
            data: value.data,
            length: value.length,
        };
        unsafe { peer.send_human_text(span(sender), span(body)) }.map_or(-1, |()| 0)
    })
}

/// Stable account context; only control/lifecycle calls inspect this map.
struct HostContext {
    asl: Option<managed_asl::Frontend>,
    managed_echo: Option<managed_echo::Frontend>,
    phone: Option<rptadv_private_phone_host::selection::PhoneHost>,
}
// Host control only: release host/account maps before waiting for the owner.
unsafe extern "C" fn echo_account_status(
    context: *mut c_void,
    local: *const c_char,
    length: usize,
    sink: ffi::rptadv_text_sink_v1,
    sink_context: *mut c_void,
) -> i32 {
    boundary(-1, || {
        let (Some(context), Some(local), Some(sink)) = (
            unsafe { context.cast::<HostContext>().as_ref() },
            unsafe { text(local, length) },
            sink,
        ) else {
            return -1;
        };
        if let Some(frontend) = &context.managed_echo {
            match frontend.observe(local) {
                Ok(Some(record)) => {
                    let line =
                        rptadv_peer_support::echolink::host::describe_account(local, &record);
                    unsafe { sink(sink_context, line.as_ptr().cast(), line.len()) };
                }
                Ok(None) => {}
                Err(_) => return -1,
            }
        }
        0
    })
}

/// Owned immutable host table retained until all product/account callbacks stop.
pub(crate) struct HostServicesOwner {
    context: Box<HostContext>,
    descriptor: Box<ffi::rptadv_host_services_v11>,
}
// The table/context allocations remain stable, and accounts are thread-safe.
unsafe impl Send for HostServicesOwner {}
mod private_transport;
impl HostServicesOwner {
    /// Allocate the callback context before exposing its immutable table.
    pub(crate) fn new() -> Self {
        let mut context = Box::new(HostContext {
            asl: None,
            managed_echo: None,
            phone: None,
        });
        let mut descriptor = Box::new(SERVICES.0);
        descriptor.context = ptr::from_mut(context.as_mut()).cast();
        Self {
            context,
            descriptor,
        }
    }
    /// Borrow the immutable table through successful account/product stop.
    pub(crate) fn descriptor(&self) -> &ffi::rptadv_host_services_v11 {
        &self.descriptor
    }
    #[cfg(test)]
    pub(crate) fn install_asl_fixture(&mut self) {
        let frontend = managed_asl::Frontend::start(|_| true).unwrap();
        frontend.open_ingress();
        self.context.asl = Some(frontend);
        self.descriptor.asl_provider = &managed_asl::OPERATIONS;
    }
    pub(crate) fn install_asl(&mut self) -> std::io::Result<()> {
        let frontend = managed_asl::Frontend::start(managed_asl::bound_endpoint)?;
        frontend.open_ingress();
        self.context.asl = Some(frontend);
        self.descriptor.asl_provider = &managed_asl::OPERATIONS;
        Ok(())
    }
    pub(crate) fn close_asl_ingress(&self) -> bool {
        self.context
            .asl
            .as_ref()
            .is_none_or(managed_asl::Frontend::close_ingress)
    }
    pub(crate) fn asl_incoming(&self, local: &str) -> Option<Handoff> {
        self.context.asl.as_ref()?.incoming(local)
    }
    pub(crate) fn install_echo(
        &mut self,
        product: &ffi::rptadv_product_descriptor_v1,
        control: *const ffi::rptadv_control_descriptor_v1,
    ) {
        self.context.managed_echo = Some(managed_echo::Frontend::new(
            control.cast(),
            product.incoming.expect("validated product"),
            Some(echo_notice),
        ));
        self.descriptor.managed_echo_provider = &managed_echo::OPERATIONS;
    }

    pub(crate) fn echo_stopped(&self) -> bool {
        self.descriptor.managed_echo_provider.is_null()
            || unsafe {
                managed_echo::OPERATIONS.shutdown.expect("complete group")(self.descriptor.context)
                    == 0
            }
    }
}

/// Transfer an already claimed incoming QSO using this host's actual enum layout.
/// # Safety
/// Product code remains callable through the account's admission-drain barrier.
/// The peer was claimed through incoming admission, which requires its source.
pub(crate) unsafe fn incoming_echo(
    incoming: unsafe extern "C" fn(*const ffi::rptadv_incoming_peer_v1, *mut c_void) -> i32,
    peer: Arc<rptadv_peer_support::echolink::host::Peer>,
) {
    let source = peer.identity().source.expect("claimed incoming source");
    let source = source.ip().to_string();
    let bytes = |text: &str| ffi::rptadv_peer_bytes_v1 {
        data: text.as_ptr(),
        length: text.len(),
    };
    let request = ffi::rptadv_incoming_peer_v1 {
        struct_size: size_of::<ffi::rptadv_incoming_peer_v1>() as u32,
        abi_version: 1,
        protocol: 2,
        local: bytes(peer.station()),
        remote: bytes(peer.remote()),
        source: bytes(&source),
    };
    let handle = Box::into_raw(Box::new(PeerHandle::Echo(peer))).cast();
    if unsafe { incoming(&request, handle) } > 0 {
        unsafe { drop(Box::from_raw(handle.cast::<PeerHandle>())) };
    }
}

struct Services(ffi::rptadv_host_services_v11);
// SAFETY: the table is immutable, its context is null, and object callbacks serialize each handle.
unsafe impl Sync for Services {}

static SERVICES: Services = Services(ffi::rptadv_host_services_v11 {
    struct_size: size_of::<ffi::rptadv_host_services_v11>() as u32,
    abi_version: 11,
    capability: *b"rptadv.hst11\0\0\0\0",
    context: ptr::null_mut(),
    local_time: Some(local_time),
    command_notice: Some(command_notice),
    reaper_acquire: Some(ffi::ast_replace_sigchld),
    reaper_release: Some(ffi::ast_unreplace_sigchld),
    directory_record: Some(directory::directory_record),
    directory_srv: Some(directory::directory_srv),
    directory_addresses: Some(directory::directory_addresses),
    directory_notice: Some(directory::directory_notice),
    radio_activate: Some(radio_activate),
    radio_destroy: Some(radio_destroy),
    radio_site_bind: Some(radio_site_bind),
    radio_site_publish: Some(radio_site_publish),
    radio_site_snapshot: Some(radio_site_snapshot),
    peer_dial: Some(peer_dial),
    peer_bind_radio: Some(peer_bind_radio),
    peer_rate: Some(peer_rate),
    peer_ready: Some(peer_ready),
    peer_read: Some(peer_read),
    peer_send_text: Some(peer_send_text),
    peer_send_digit: Some(peer_send_digit),
    peer_write: Some(peer_write),
    peer_destroy: Some(peer_destroy),
    peer_step_attach: Some(peer_step_attach),
    peer_step_stop: Some(peer_step_stop),
    peer_step_detach: Some(peer_step_detach),
    peer_observe: Some(peer_observe),
    peer_prepare_audio: Some(peer_prepare_audio),
    peer_reset_encoder: Some(peer_reset_encoder),
    peer_send_prepared: Some(peer_send_prepared),
    peer_elapsed_ms: Some(peer_elapsed_ms),
    peer_step_wake: Some(peer_step_wake),
    peer_set_deadline: Some(peer_set_deadline),
    scheduler_notice: Some(scheduler_notice),
    peer_info: Some(peer_info),
    peer_read_source: Some(peer_read_source),
    peer_send_human_text: Some(peer_send_human_text),
    echo_account_status: Some(echo_account_status),
    radio_control: Some(radio_control),
    radio_update: Some(station_binding::finish),
    radio_metadata_bind: Some(radio_metadata_bind),
    radio_service: Some(radio_service),
    radio_quiesce: Some(radio_quiesce),
    radio_ready: Some(radio_ready),
    station_binding: &station_binding::OPS.0,
    phone_provider: std::ptr::null(),
    asl_provider: std::ptr::null(),
    managed_echo_provider: std::ptr::null(),
    radio_remote_submit: Some(radio_remote_submit),
});

/// Return the immutable host-services table retained by the adapter DSO.
#[cfg(test)]
pub fn descriptor() -> &'static ffi::rptadv_host_services_v11 {
    &SERVICES.0
}

/// Transfer one raw peer owner to the portable product.
pub fn into_raw(peer: PeerIo, local: &str, remote: &str) -> *mut c_void {
    Box::into_raw(Box::new(PeerHandle::Iax(IaxHandle {
        io: peer,
        local: local.into(),
        remote: remote.into(),
        _member: None,
    })))
    .cast()
}

type PeerHandle = HostPeer<IaxHandle, rptadv_private_phone_host::calls::PrivateCall>;
struct IaxHandle {
    io: PeerIo,
    local: String,
    remote: String,
    // Drop the channel first, then acknowledge wrapper retirement.
    _member: Option<managed_asl::Member>,
}

// Native channel operations lend only their original uniquely owned IAX payload.
// Echo uses the product mix and must never be cast to an Asterisk channel owner.
unsafe fn iax_peer_mut<'a>(peer: *mut c_void) -> Option<&'a mut IaxHandle> {
    match unsafe { peer.cast::<PeerHandle>().as_mut() }? {
        HostPeer::Iax(peer) => Some(peer),
        HostPeer::Echo(_) | HostPeer::Phone(_) => None,
    }
}

unsafe extern "C" fn peer_info(
    context: *mut c_void,
    peer: *const c_void,
    output: *mut ffi::rptadv_peer_info_v1,
) -> i32 {
    boundary(-1, || {
        let Some(peer) = (unsafe { peer.cast::<PeerHandle>().as_ref() }) else {
            return -1;
        };
        if output.is_null() {
            return -1;
        }
        let capacity = unsafe { ptr::addr_of!((*output).struct_size).read() } as usize;
        if capacity < std::mem::offset_of!(ffi::rptadv_peer_info_v1, provider_account)
            || unsafe { ptr::addr_of!((*output).abi_version).read() } != 1
        {
            return -1;
        }
        let (protocol, capabilities, account_generation, qso_generation, remote, local, callsign) =
            match peer {
                HostPeer::Phone(call) => {
                    return unsafe {
                        rptadv_private_phone_host::frontend::info(call, output.cast())
                    };
                }
                HostPeer::Iax(peer) => (1, 12, 0, 0, peer.remote.as_str(), peer.local.as_str(), ""),
                HostPeer::Echo(peer) => {
                    if !echo_current(context, peer) {
                        return -1;
                    }
                    let identity = peer.identity();
                    (
                        2,
                        identity.host_capabilities(),
                        identity.account_generation,
                        identity.qso_generation,
                        peer.remote(),
                        peer.station(),
                        identity.callsign.as_str(),
                    )
                }
            };
        let bytes = |text: &str| ffi::rptadv_peer_bytes_v1 {
            data: if text.is_empty() {
                ptr::null()
            } else {
                text.as_ptr()
            },
            length: text.len(),
        };
        let written = capacity.min(size_of::<ffi::rptadv_peer_info_v1>());
        let record = ffi::rptadv_peer_info_v1 {
            struct_size: written as u32,
            abi_version: 1,
            protocol,
            capabilities,
            account_generation,
            qso_generation,
            remote: bytes(remote),
            callsign: bytes(callsign),
            local: bytes(local),
            provider_account: bytes(""),
        };
        unsafe {
            ptr::copy_nonoverlapping(
                ptr::from_ref(&record).cast::<u8>(),
                output.cast::<u8>(),
                written,
            );
        }
        0
    })
}

/// Release a peer retained by the adapter after product admission declined ownership.
///
/// # Safety
/// `peer` must be the unique pointer returned by [`into_raw`] and not yet transferred.
pub unsafe fn destroy_raw(peer: *mut c_void) {
    unsafe { peer_destroy(ptr::null_mut(), peer) };
}

#[cfg(test)]
#[path = "services_tests.rs"]
mod tests;
