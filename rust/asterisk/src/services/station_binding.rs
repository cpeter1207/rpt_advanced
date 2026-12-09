//! Route typed preparation, public channel requests and updates to the mounted RadioPlusAdvanced driver.
use super::{Connection, ReservedRadio, boundary, ffi};
use libloading::Library;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, NonNull},
    sync::Arc,
};

pub(super) struct Table(pub(super) ffi::rptadv_station_binding_v1);
// SAFETY: the table contains only immutable process-lifetime strings and function pointers.
unsafe impl Sync for Table {}
pub(super) static OPS: Table = Table(ffi::rptadv_station_binding_v1 {
    struct_size: size_of::<ffi::rptadv_station_binding_v1>() as u32,
    abi_version: 1,
    capability_name: c"rptadv.station-binding1".as_ptr(),
    prepare: Some(prepare),
    open_prepared: Some(open),
    stage_update: Some(stage),
    release_plan: Some(release),
});

/// The uniquely owned provider handle is released before the adapter library.
pub(super) struct Plan {
    host: usize,
    raw: NonNull<c_void>,
    ops: &'static ffi::UrpAstStationBindingDescriptor,
    _library: Library,
}
// SAFETY: immutable prepared data and Asterisk module references may cross serialized control queues.
unsafe impl Send for Plan {}
// SAFETY: the provider retains a separate per-call owner until synchronous completion.
unsafe impl Sync for Plan {}
impl Drop for Plan {
    fn drop(&mut self) {
        // SAFETY: the library and immutable callback table are retained until after release returns.
        unsafe { (self.ops.release.expect("validated"))(self.raw.as_ptr()) };
    }
}
/// Check the sized provider table while preserving the original descriptor identity.
///
/// # Safety
/// An aligned, non-null pointer supplies a readable size prefix. A complete
/// table and its non-null capability string stay live through the returned borrow.
unsafe fn checked_station_binding<'provider>(
    pointer: *const ffi::UrpAstStationBindingDescriptor,
) -> Result<&'provider ffi::UrpAstStationBindingDescriptor, i32> {
    if pointer.is_null()
        || !pointer.is_aligned()
        // SAFETY: this aligned, non-null ABI pointer supplies at least the leading size word.
        || (unsafe { pointer.cast::<u32>().read() } as usize)
            < size_of::<ffi::UrpAstStationBindingDescriptor>()
    {
        return Err(-2);
    }
    // SAFETY: the prefix admits the complete provider-owned table.
    let ops = unsafe { &*pointer };
    if ops.abi_version != 1
        || ops.capability_name.is_null()
        || unsafe { CStr::from_ptr(ops.capability_name) } != c"usbradioplus.asterisk-station1"
        || ops.with_request.is_none()
        || ops.stage.is_none()
        || ops.finish.is_none()
        || ops.release.is_none()
    {
        return Err(-2);
    }
    Ok(ops)
}

fn prepare_plan(
    context: *mut c_void,
    request: &ffi::rptadv_station_request_v1,
) -> Result<Arc<Plan>, i32> {
    // SAFETY: the SONAME and getter form the co-packaged public adapter contract. Preparation
    // then verifies the registered technology and the exact product descriptor before copying.
    let library = unsafe { Library::new("libusbradioplus_asterisk.so.1") }.map_err(|_| -2)?;
    let pointer = unsafe {
        library
            .get::<unsafe extern "C" fn() -> *const ffi::UrpAstStationBindingDescriptor>(
                b"usbradioplus_asterisk_station_binding_descriptor\0",
            )
            .map_err(|_| -2)?()
    };
    // SAFETY: the getter supplies the ABI record, and Plan keeps its library loaded.
    let ops = unsafe { checked_station_binding(pointer) }?;
    let transfer = ffi::UrpBoundStationRequest {
        struct_size: size_of::<ffi::UrpBoundStationRequest>() as u32,
        abi_version: 1,
        port_uuid: request.port_uuid,
        candidate_identity: request.candidate_identity,
        product: request.product,
        prepared: request.prepared,
    };
    let mut raw = ptr::null_mut();
    // SAFETY: the matched provider pins the registered module and deep-copies the preparation before return.
    let code = unsafe { (ops.prepare.ok_or(-2)?)(&transfer, &mut raw) };
    if code != 0 {
        return Err(code);
    }
    Ok(Arc::new(Plan {
        host: context as usize,
        raw: NonNull::new(raw).ok_or(-1)?,
        ops,
        _library: library,
    }))
}
unsafe extern "C" fn prepare(
    context: *mut c_void,
    request: *const ffi::rptadv_station_request_v1,
    out: *mut *mut c_void,
) -> i32 {
    boundary(-1, || {
        // SAFETY: the output is uniquely writable; non-null request supplies at least its size prefix.
        let Some(out) = (unsafe { out.as_mut() }) else {
            return -1;
        };
        *out = ptr::null_mut();
        if request.is_null()
            || !request.is_aligned()
            // SAFETY: this aligned, non-null ABI pointer supplies at least the leading size word.
            || (unsafe { request.cast::<u32>().read() } as usize)
                < size_of::<ffi::rptadv_station_request_v1>()
        {
            return -1;
        }
        // SAFETY: all request fields are readable following the prefix check.
        let request = unsafe { &*request };
        if request.abi_version != 1
            || request.candidate_identity == 0
            || request.product.is_null()
            || request.prepared.is_null()
        {
            return -1;
        }
        match prepare_plan(context, request) {
            Ok(plan) => {
                *out = Box::into_raw(Box::new(plan)).cast();
                0
            }
            Err(code) => code,
        }
    })
}
struct Open {
    maximum: usize,
    result: Option<(super::Radio, CString)>,
}
unsafe extern "C" fn request_channel(context: *mut c_void, name: *const c_char) -> i32 {
    boundary(-1, || {
        // SAFETY: with_request borrows our Open context and a terminated one-shot address.
        let Some(open) = (unsafe { context.cast::<Open>().as_mut() }) else {
            return -1;
        };
        if name.is_null() || open.result.is_some() {
            return -1;
        }
        // SAFETY: the binding callback supplies its terminated request address for this call.
        let name = unsafe { CStr::from_ptr(name) };
        match Connection::open(name).and_then(|connection| connection.into_radio(open.maximum)) {
            Ok(radio) => {
                open.result = Some((radio, name.to_owned()));
                0
            }
            Err(_) => -1,
        }
    })
}
unsafe extern "C" fn open(
    context: *mut c_void,
    raw: *const c_void,
    maximum: usize,
    out: *mut *mut c_void,
) -> i32 {
    boundary(-1, || {
        // SAFETY: product retains its dormant plan and provides writable output.
        let Some(out) = (unsafe { out.as_mut() }) else {
            return -1;
        };
        *out = ptr::null_mut();
        // SAFETY: the product retains the original plan wrapper until this synchronous call returns.
        let Some(plan) = (unsafe { raw.cast::<Arc<Plan>>().as_ref() }) else {
            return -1;
        };
        if plan.host != context as usize || !(1..=4096).contains(&maximum) {
            return -1;
        }
        let mut open = Open {
            maximum,
            result: None,
        };
        // SAFETY: the callback and Open context are synchronously borrowed; the driver cancels unused addresses before return.
        let code = unsafe {
            (plan.ops.with_request.expect("validated"))(
                plan.raw.as_ptr(),
                ptr::from_mut(&mut open).cast(),
                Some(request_channel),
            )
        };
        if code != 0 {
            return code;
        }
        let Some((radio, name)) = open.result else {
            return -1;
        };
        *out = Box::into_raw(Box::new(ReservedRadio {
            radio: Some(radio),
            name,
            metadata: None,
            binding: Some(plan.clone()),
        }))
        .cast();
        0
    })
}
unsafe extern "C" fn stage(context: *mut c_void, radio: *mut c_void, raw: *const c_void) -> i32 {
    boundary(-1, || {
        // SAFETY: the radio is uniquely serialized; the plan remains owned by its caller.
        let (Some(reserved), Some(plan)) = (unsafe {
            (
                radio.cast::<ReservedRadio>().as_ref(),
                raw.cast::<Arc<Plan>>().as_ref(),
            )
        }) else {
            return -1;
        };
        let (Some(current), Some(radio)) = (&reserved.binding, &reserved.radio) else {
            return -1;
        };
        if current.host != context as usize
            || plan.host != current.host
            || !ptr::eq(plan.ops, current.ops)
        {
            return -1;
        }
        // SAFETY: the driver verifies the actual mounted channel/port and queues the typed operation on its existing owner.
        unsafe { (plan.ops.stage.expect("validated"))(radio.owner(), plan.raw.as_ptr()) }
    })
}
pub(super) unsafe extern "C" fn finish(
    context: *mut c_void,
    radio: *mut c_void,
    phase: u32,
) -> i32 {
    boundary(-1, || {
        // SAFETY: the phase dispatch borrows its unique serialized reservation.
        let Some(reserved) = (unsafe { radio.cast::<ReservedRadio>().as_ref() }) else {
            return -1;
        };
        let Some(plan) = &reserved.binding else {
            return if phase == 0 { 1 } else { -7 };
        };
        let Some(radio) = &reserved.radio else {
            return -7;
        };
        if plan.host != context as usize || !matches!(phase, 1 | 2) {
            return -1;
        }
        // SAFETY: the driver confirms its mounted original and explicit rollback before returning success.
        unsafe { (plan.ops.finish.expect("validated"))(radio.owner(), u32::from(phase == 1)) }
    })
}
unsafe extern "C" fn release(_: *mut c_void, raw: *mut c_void) {
    if !raw.is_null() {
        // SAFETY: the caller transfers the unique plan wrapper exactly once.
        drop(unsafe { Box::from_raw(raw.cast::<Arc<Plan>>()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    thread_local! {
        static RELEASES: Cell<u32> = const { Cell::new(0) };
        static STATUS: Cell<i32> = const { Cell::new(0) };
        static EMPTY_REQUEST: Cell<bool> = const { Cell::new(false) };
    }
    unsafe extern "C" fn with_request(
        _: *const c_void,
        context: *mut c_void,
        callback: ffi::UrpStationRequestChannel,
    ) -> i32 {
        if EMPTY_REQUEST.with(Cell::get) {
            return 0;
        }
        // SAFETY: the controller supplies its synchronous public ast_request callback.
        unsafe { callback.unwrap()(context, c"usb".as_ptr()) }
    }
    unsafe extern "C" fn stage(owner: *mut c_void, plan: *const c_void) -> i32 {
        assert!(!owner.is_null() && !plan.is_null());
        STATUS.with(Cell::get)
    }
    unsafe extern "C" fn finish(owner: *mut c_void, commit: u32) -> i32 {
        assert!(!owner.is_null() && commit < 2);
        STATUS.with(Cell::get)
    }
    unsafe extern "C" fn release(raw: *mut c_void) {
        // SAFETY: the fixture's plan owns this token until its last reference drops.
        drop(unsafe { Box::from_raw(raw.cast::<u8>()) });
        RELEASES.with(|count| count.set(count.get() + 1));
    }

    unsafe extern "C" fn prepare_unavailable(
        _: *const ffi::UrpBoundStationRequest,
        out: *mut *mut c_void,
    ) -> i32 {
        // SAFETY: the caller supplies one writable plan output.
        unsafe { *out = ptr::null_mut() };
        -7
    }

    fn provider_descriptor() -> ffi::UrpAstStationBindingDescriptor {
        ffi::UrpAstStationBindingDescriptor {
            struct_size: size_of::<ffi::UrpAstStationBindingDescriptor>() as u32,
            abi_version: 1,
            capability_name: c"usbradioplus.asterisk-station1".as_ptr(),
            prepare: Some(prepare_unavailable),
            with_request: Some(with_request),
            stage: Some(stage),
            finish: Some(finish),
            release: Some(release),
        }
    }

    #[test]
    fn asterisk_station_loads_the_fixture_and_prepares_owned_candidates() {
        const CHILD: &str = "RPTADV_TEST_ASTERISK_STATION_CHILD";
        let Some(directory) = std::env::var_os("RPTADV_TEST_ASTERISK_STATION_FIXTURE") else {
            return;
        };
        let directory = std::path::PathBuf::from(directory);
        if std::env::var_os(CHILD).is_none() {
            let inherited = std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
            let search = std::iter::once(directory).chain(std::env::split_paths(&inherited));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "services::station_binding::tests::asterisk_station_loads_the_fixture_and_prepares_owned_candidates",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .env("LD_LIBRARY_PATH", std::env::join_paths(search).unwrap())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed; 0 failed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let host = super::super::HostServicesOwner::new();
        let context = host.descriptor().context;
        let mut retained = ptr::null_mut();
        // SAFETY: the child pins the exact fixture DSO. Its callbacks take complete
        // borrowed SDK records and transfer uniquely owned, hardware-free plans.
        unsafe {
            let library = Library::new(directory.join("libusbradioplus_asterisk.so.1")).unwrap();
            type PrepareCandidate = unsafe extern "C" fn(
                *const u8,
                u32,
                *mut *const ffi::UrpAstDescriptor,
                *mut *mut c_void,
            ) -> i32;
            let fixture_prepare = *library
                .get::<PrepareCandidate>(b"rptadv_asterisk_station_fixture_prepare\0")
                .unwrap();
            let fixture_table = library
                .get::<unsafe extern "C" fn() -> *const ffi::UrpAstStationBindingDescriptor>(
                    b"usbradioplus_asterisk_station_binding_descriptor\0",
                )
                .unwrap()();
            let ops = &OPS.0;
            for (device, expected) in [(c"3-1", 0), (c"3-10", -1)] {
                let mut product = ptr::null();
                let mut prepared = ptr::null_mut();
                let device = device.to_bytes();
                assert_eq!(
                    fixture_prepare(
                        device.as_ptr(),
                        device.len() as u32,
                        &mut product,
                        &mut prepared,
                    ),
                    0
                );
                assert!(!product.is_null() && !prepared.is_null());
                let request = ffi::rptadv_station_request_v1 {
                    struct_size: size_of::<ffi::rptadv_station_request_v1>() as u32,
                    abi_version: 1,
                    port_uuid: [18; 16],
                    candidate_identity: 41,
                    product,
                    prepared,
                };
                let mut plan = ptr::null_mut();
                let status = ops.prepare.unwrap()(context, &request, &mut plan);
                (*product).native_configuration_destroy.unwrap()(prepared);
                assert_eq!(status, expected);
                if expected == 0 {
                    assert!(!plan.is_null());
                    let bound = &*plan.cast::<Arc<Plan>>();
                    assert!(ptr::eq(bound.ops, fixture_table));
                    retained = plan;
                } else {
                    assert!(plan.is_null());
                }
            }
            drop(library);
            ops.release_plan.unwrap()(context, retained);
        }
    }

    #[test]
    fn asterisk_station_accepts_only_complete_compatible_provider_tables() {
        let table = provider_descriptor();
        let invalid: [fn(&mut ffi::UrpAstStationBindingDescriptor); 8] = [
            |table| table.struct_size = size_of::<u32>() as u32,
            |table| table.abi_version = 2,
            |table| table.capability_name = ptr::null(),
            |table| table.capability_name = c"usbradioplus.asterisk-station2".as_ptr(),
            |table| table.with_request = None,
            |table| table.stage = None,
            |table| table.finish = None,
            |table| table.release = None,
        ];
        // SAFETY: both aligned tables and the deliberately unaligned address
        // point into complete live allocations. The latter is refused before reading.
        unsafe {
            assert_eq!(checked_station_binding(ptr::null()).err(), Some(-2));
            let unaligned = ptr::from_ref(&table).cast::<u8>().add(1).cast();
            assert_eq!(checked_station_binding(unaligned).err(), Some(-2));
            for change in invalid {
                let mut incompatible = table;
                change(&mut incompatible);
                assert_eq!(checked_station_binding(&incompatible).err(), Some(-2));
            }
            assert!(ptr::eq(checked_station_binding(&table).unwrap(), &table));
        }
    }

    #[test]
    fn asterisk_station_rejects_invalid_abi_requests_without_opening_a_channel() {
        let mut request = ffi::rptadv_station_request_v1 {
            struct_size: size_of::<ffi::rptadv_station_request_v1>() as u32,
            abi_version: 1,
            port_uuid: [0; 16],
            candidate_identity: 1,
            product: ptr::dangling(),
            prepared: ptr::dangling(),
        };
        let invalid: [fn(&mut ffi::rptadv_station_request_v1); 5] = [
            |request| request.struct_size = size_of::<u32>() as u32,
            |request| request.abi_version = 0,
            |request| request.candidate_identity = 0,
            |request| request.product = ptr::null(),
            |request| request.prepared = ptr::null(),
        ];
        let context = ptr::null_mut();
        let mut out = ptr::dangling_mut();
        let ops = &OPS.0;
        let prepare = ops.prepare.unwrap();
        let open = ops.open_prepared.unwrap();
        let update = ops.stage_update.unwrap();
        // SAFETY: readable request storage and output live through each synchronous
        // call. Invalid ABI inputs fail before the provider or radio is accessed.
        unsafe {
            assert_eq!(prepare(context, &request, ptr::null_mut()), -1);
            assert_eq!(prepare(context, ptr::null(), &mut out), -1);
            assert!(out.is_null());
            let unaligned = ptr::from_ref(&request).cast::<u8>().add(1).cast();
            out = ptr::dangling_mut();
            assert_eq!(prepare(context, unaligned, &mut out), -1);
            assert!(out.is_null());
            for change in invalid {
                let original = request;
                change(&mut request);
                out = ptr::dangling_mut();
                assert_eq!(prepare(context, &request, &mut out), -1);
                assert!(out.is_null());
                request = original;
            }
            assert_eq!(open(context, ptr::null(), 960, ptr::null_mut()), -1);
            out = ptr::dangling_mut();
            assert_eq!(open(context, ptr::null(), 960, &mut out), -1);
            assert!(out.is_null());
            assert_eq!(update(context, ptr::null_mut(), ptr::null()), -1);
            assert_eq!(super::finish(context, ptr::null_mut(), 0), -1);
            ops.release_plan.unwrap()(context, ptr::null_mut());
        }
    }

    #[test]
    fn asterisk_station_request_claims_at_most_one_channel() {
        crate::fixture::reset();
        let mut request = Open {
            maximum: 960,
            result: None,
        };
        let context = ptr::from_mut(&mut request).cast();
        // SAFETY: the borrowed request survives each synchronous channel callback.
        unsafe {
            assert_eq!(request_channel(ptr::null_mut(), c"usb".as_ptr()), -1);
            assert_eq!(request_channel(context, ptr::null()), -1);
            assert_eq!(request_channel(context, c"usb".as_ptr()), 0);
            assert_eq!(crate::fixture::host(|state| state.channels), 1);
            assert_eq!(request_channel(context, c"usb".as_ptr()), -1);
            assert_eq!(crate::fixture::host(|state| state.channels), 1);
        }
        let (radio, name) = request.result.unwrap();
        assert_eq!(name.as_c_str(), c"usb");
        drop(radio);
        assert_eq!(crate::fixture::host(|state| state.channels), 0);
    }

    #[test]
    fn asterisk_services_retain_the_station_through_public_request_stage_and_safe_finish() {
        crate::fixture::reset();
        RELEASES.with(|value| value.set(0));
        let provider = Box::leak(Box::new(provider_descriptor()));
        let plan = |host, ops: &'static ffi::UrpAstStationBindingDescriptor| {
            Arc::new(Plan {
                host,
                raw: NonNull::from(Box::leak(Box::new(0_u8))).cast(),
                ops,
                _library: libloading::os::unix::Library::this().into(),
            })
        };
        let other_provider = Box::leak(Box::new(*provider));
        let raw = Box::into_raw(Box::new(plan(0, provider))).cast();
        let host = super::super::descriptor();
        let null = ptr::null_mut();
        let foreign_host = super::super::HostServicesOwner::new();
        let foreign = foreign_host.descriptor().context;
        let foreign_host_plan = plan(foreign as usize, provider);
        let foreign_provider_plan = plan(0, other_provider);
        // SAFETY: the test owns the installed service table, dormant plans and serialized Asterisk radio.
        unsafe {
            let ops = &*host.station_binding;
            let open = ops.open_prepared.unwrap();
            let update = ops.stage_update.unwrap();
            let finish = host.radio_update.unwrap();
            let mut conventional = ptr::null_mut();
            assert_eq!(
                super::super::radio_open(null, c"usb".as_ptr(), 3, 960, &mut conventional),
                0
            );
            assert_eq!(finish(null, conventional, 0), 1);
            for phase in [1, 2] {
                assert_eq!(finish(null, conventional, phase), -7);
            }
            host.radio_destroy.unwrap()(null, conventional);
            assert_eq!(crate::fixture::host(|state| state.channels), 0);

            let mut radio = ptr::dangling_mut();
            assert_eq!(open(null, raw, 0, &mut radio), -1);
            assert!(radio.is_null());
            assert_eq!(open(foreign, raw, 960, &mut radio), -1);
            assert!(radio.is_null());
            EMPTY_REQUEST.with(|value| value.set(true));
            let missing_channel = open(null, raw, 960, &mut radio);
            EMPTY_REQUEST.with(|value| value.set(false));
            assert_eq!(missing_channel, -1);
            assert!(radio.is_null());
            assert_eq!(crate::fixture::host(|state| state.channels), 0);
            crate::fixture::host(|state| state.failure = 4);
            assert_eq!(open(null, raw, 960, &mut radio), -1);
            assert!(radio.is_null());
            crate::fixture::host(|state| {
                assert_eq!(state.channels, 0);
                state.failure = 0;
            });
            assert_eq!(open(null, raw, 960, &mut radio), 0);
            assert_eq!(crate::fixture::host(|state| state.channels), 1);
            // A rejected activation retires the channel, while the caller still owns
            // the reservation and can reopen from its unchanged prepared plan.
            let activate = host.radio_activate.unwrap();
            assert_eq!(activate(null, radio, None, null, None, null), -1);
            assert_eq!(crate::fixture::host(|state| state.channels), 0);
            assert_eq!(update(null, radio, raw), -1);
            assert_eq!(finish(null, radio, 2), -7);
            assert_eq!(host.radio_quiesce.unwrap()(null, radio), 0);
            host.radio_destroy.unwrap()(null, radio);
            assert_eq!(RELEASES.with(Cell::get), 0);

            assert_eq!(open(null, raw, 960, &mut radio), 0);
            assert_eq!(update(foreign, radio, raw), -1);
            assert_eq!(
                update(null, radio, ptr::from_ref(&foreign_host_plan).cast()),
                -1
            );
            assert_eq!(
                update(null, radio, ptr::from_ref(&foreign_provider_plan).cast()),
                -1
            );
            assert_eq!(crate::fixture::host(|state| state.channels), 1);
            assert_eq!(RELEASES.with(Cell::get), 0);
            assert_eq!(finish(foreign, radio, 1), -1);
            assert_eq!(finish(null, radio, 0), -1);
            for expected in [1, 2, 0, -7] {
                STATUS.with(|status| status.set(expected));
                assert_eq!(update(null, radio, raw), expected);
                assert_eq!(finish(null, radio, 2), expected);
            }
            ops.release_plan.unwrap()(null, raw);
            assert_eq!(RELEASES.with(Cell::get), 0);
            STATUS.with(|status| status.set(0));
            assert_eq!(finish(null, radio, 1), 0);
            let operation = ffi::UrpRemoteOperation {
                struct_size: size_of::<ffi::UrpRemoteOperation>() as u32,
                abi_version: 1,
                operation: 9,
                selector: 7,
                signed_value: -12,
                magnitude: 145_500_000,
                decimal_places: 1,
                flags: 4,
            };
            let mut ticket = std::mem::zeroed();
            assert_eq!(
                host.radio_remote_submit.unwrap()(null, radio, &operation, 3, &mut ticket),
                0
            );
            host.radio_destroy.unwrap()(null, radio);
            assert_eq!(
                RELEASES.with(Cell::get),
                0,
                "independent ticket pins the driver/module after hangup"
            );
            assert_eq!(ticket.source.unwrap()(ticket.context, 3), 0);
            assert_eq!(ticket.take.unwrap()(ticket.context, None, null), 1);
            ticket.destroy.unwrap()(ticket.context);
            assert_eq!(RELEASES.with(Cell::get), 1);
        }
        drop(foreign_host_plan);
        assert_eq!(RELEASES.with(Cell::get), 2);
        drop(foreign_provider_plan);
        assert_eq!(RELEASES.with(Cell::get), 3);
        crate::fixture::host(|state| state.clean());
    }
}
