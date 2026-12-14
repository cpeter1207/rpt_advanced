//! Side-effect-free host station plans and their serialized open/update operations.
use super::{HostServices, PhysicalRadio, Radio, RadioBackend};
use crate::{
    Error, abi,
    configuration_radio::{PreparedStation, RadioPreparationApi},
};
use std::{
    ffi::{CStr, c_void},
    num::NonZeroU64,
    ptr::{self, NonNull},
};

/// A prepared station endpoint. A Network Hub has no physical reservation.
pub(crate) struct StationBinding(Option<PhysicalBinding>);

struct PhysicalBinding {
    host: HostServices,
    ops: &'static abi::rptadv_station_binding_v1,
    handle: NonNull<c_void>,
    _provider: RadioPreparationApi,
}
// SAFETY: the host retains immutable plan contents and permits control-owner migration.
unsafe impl Send for PhysicalBinding {}
// SAFETY: this client only borrows immutable plan data; the actual radio is uniquely owned.
unsafe impl Sync for PhysicalBinding {}

/// A staged change, an untouched handoff request, or a continuing operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StationStage {
    Staged,
    Handoff,
    Pending,
}
/// Outcome of one poll for the staged transition's commit or rollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StationFinish {
    Complete,
    Pending,
}

impl HostServices {
    pub(crate) fn supports_station_binding(&self) -> bool {
        self.station_ops().is_ok()
    }

    fn station_ops(&self) -> Result<&'static abi::rptadv_station_binding_v1, Error> {
        let raw = self.0.station_binding;
        if raw.is_null() || !raw.is_aligned() || self.0.radio_update.is_none() {
            return Err(Error::Admission);
        }
        // SAFETY: the host publishes a readable size word for its immutable process-lifetime table.
        let size = unsafe { ptr::addr_of!((*raw).struct_size).read() } as usize;
        if size < size_of::<abi::rptadv_station_binding_v1>() {
            return Err(Error::Admission);
        }
        // SAFETY: the size covers every field; host code and table remain live through product stop.
        let ops = unsafe { &*raw };
        if ops.abi_version != 1 || ops.capability_name.is_null() {
            return Err(Error::Admission);
        }
        // SAFETY: the host capability is a terminated immutable C string under the table contract.
        let name = unsafe { CStr::from_ptr(ops.capability_name) };
        if name != c"rptadv.station-binding1"
            || ops.prepare.is_none()
            || ops.open_prepared.is_none()
            || ops.stage_update.is_none()
            || ops.release_plan.is_none()
        {
            return Err(Error::Admission);
        }
        Ok(ops)
    }

    /// Synchronously bind the exact provider preparation to one hardware-free host plan.
    pub(crate) fn prepare_station_binding(
        &self,
        station: &PreparedStation,
        candidate_identity: NonZeroU64,
    ) -> Result<StationBinding, Error> {
        if station.is_network_hub() {
            return Ok(StationBinding(None));
        }
        let ops = self.station_ops()?;
        let (request, provider) = station
            .binding_request(candidate_identity)
            .map_err(|_| Error::Admission)?;
        let mut handle = ptr::null_mut();
        // SAFETY: all request contents are borrowed for this call; success transfers one plan.
        let result =
            unsafe { (ops.prepare.expect("validated"))(self.0.context, &request, &mut handle) };
        if result != 0 {
            return Err(Error::Operation);
        }
        Ok(StationBinding(Some(PhysicalBinding {
            host: *self,
            ops,
            handle: NonNull::new(handle).ok_or(Error::Operation)?,
            _provider: provider,
        })))
    }
}

impl StationBinding {
    /// Open the existing host radio owner from this immutable plan after publication.
    pub(crate) fn open_radio(&self, maximum_frames: usize) -> Result<Radio, Error> {
        if maximum_frames == 0 {
            return Err(Error::Admission);
        }
        let Some(physical) = &self.0 else {
            if maximum_frames < crate::network_hub::FRAME_SAMPLES {
                return Err(Error::Admission);
            }
            return Ok(Radio {
                backend: RadioBackend::NetworkHub(None),
                maximum_frames,
            });
        };
        let mut handle = ptr::null_mut();
        // SAFETY: the live plan is borrowed synchronously; the host independently retains its radio data.
        let code = unsafe {
            (physical.ops.open_prepared.expect("validated"))(
                physical.host.0.context,
                physical.handle.as_ptr(),
                maximum_frames,
                &mut handle,
            )
        };
        if code != 0 {
            return Err(Error::Operation);
        }
        Ok(Radio {
            backend: RadioBackend::Physical(Box::new(PhysicalRadio {
                services: physical.host,
                handle: NonNull::new(handle).ok_or(Error::Operation)?,
            })),
            maximum_frames,
        })
    }
}
impl Drop for PhysicalBinding {
    fn drop(&mut self) {
        // SAFETY: the plan is unique to this owner, with its host and matched DSO still retained.
        unsafe {
            (self.ops.release_plan.expect("validated"))(self.host.0.context, self.handle.as_ptr())
        };
    }
}

impl Radio {
    /// Stage or poll a typed edit on this radio's own host.
    pub(crate) fn stage_station_binding(
        &mut self,
        plan: &StationBinding,
    ) -> Result<StationStage, i32> {
        let (radio, plan) = match (self.physical(), plan.0.as_ref()) {
            (None, None) => return Ok(StationStage::Staged),
            (Some(radio), Some(plan)) => (radio, plan),
            _ => return Ok(StationStage::Handoff),
        };
        if radio.services.0.context != plan.host.0.context
            || radio.services.0.station_binding != plan.host.0.station_binding
        {
            return Err(-1);
        }
        // SAFETY: both handles belong to this host and the unique radio owner serializes changes.
        match unsafe {
            (plan.ops.stage_update.expect("validated"))(
                radio.services.0.context,
                radio.handle.as_ptr(),
                plan.handle.as_ptr(),
            )
        } {
            0 => Ok(StationStage::Staged),
            1 => Ok(StationStage::Handoff),
            2 => Ok(StationStage::Pending),
            code => Err(code),
        }
    }
    /// Poll commitment or reversal without acknowledging an unknown disposition.
    pub(crate) fn finish_station_binding(&mut self, commit: bool) -> Result<StationFinish, i32> {
        let Some(radio) = self.physical() else {
            return Ok(StationFinish::Complete);
        };
        let finish = radio.services.0.radio_update.ok_or(-7)?;
        // SAFETY: the unique radio remains alive across pending finish attempts.
        match unsafe {
            finish(
                radio.services.0.context,
                radio.handle.as_ptr(),
                if commit { 1 } else { 2 },
            )
        } {
            0 => Ok(StationFinish::Complete),
            2 => Ok(StationFinish::Pending),
            code => Err(code),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    unsafe extern "C" fn prepare(
        _: *mut c_void,
        _: *const abi::rptadv_station_request_v1,
        _: *mut *mut c_void,
    ) -> i32 {
        -1
    }
    unsafe extern "C" fn open(
        _: *mut c_void,
        _: *const c_void,
        _: usize,
        _: *mut *mut c_void,
    ) -> i32 {
        -1
    }
    unsafe extern "C" fn stage(_: *mut c_void, _: *mut c_void, _: *const c_void) -> i32 {
        -1
    }
    unsafe extern "C" fn release(_: *mut c_void, _: *mut c_void) {}
    unsafe extern "C" fn finish(_: *mut c_void, _: *mut c_void, _: u32) -> i32 {
        -1
    }
    #[test]
    fn validates_every_station_table_boundary_before_prepare() {
        // SAFETY: the complete static fixture table remains installed through all synchronous admissions.
        let original = unsafe { *crate::fixture::host_descriptor() };
        for failure in 0..10 {
            let mut ops = abi::rptadv_station_binding_v1 {
                struct_size: size_of::<abi::rptadv_station_binding_v1>() as u32,
                abi_version: 1,
                capability_name: c"rptadv.station-binding1".as_ptr(),
                prepare: Some(prepare),
                open_prepared: Some(open),
                stage_update: Some(stage),
                release_plan: Some(release),
            };
            let mut table = original;
            table.radio_update = Some(finish);
            match failure {
                0 => ops.struct_size -= 1,
                1 => ops.abi_version += 1,
                2 => ops.capability_name = ptr::null(),
                3 => ops.capability_name = c"other.station-binding1".as_ptr(),
                4 => ops.prepare = None,
                5 => ops.open_prepared = None,
                6 => ops.stage_update = None,
                7 => ops.release_plan = None,
                8 => table.radio_update = None,
                _ => {}
            }
            table.station_binding = Box::leak(Box::new(ops));
            // SAFETY: table and all referenced pointers are installed for the duration required by HostServices.
            let host = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
            assert_eq!(
                host.station_ops().is_ok(),
                failure == 9,
                "station table case {failure}"
            );
        }
        let mut previous = original;
        previous.abi_version = 10;
        previous.capability = *b"rptadv.hst10\0\0\0\0";
        previous.struct_size = 400;
        assert!(matches!(
            unsafe { HostServices::open(&previous) },
            Err(Error::Admission)
        ));
        let mut absent_binding = original;
        absent_binding.station_binding = ptr::null();
        let host = unsafe { HostServices::open(&absent_binding) }.unwrap();
        assert!(host.station_ops().is_err());
    }

    #[test]
    fn refusing_a_replacement_plan_keeps_the_station_available_for_retry() {
        use crate::fixture::{self, station};
        use rpt_advanced_core::config::resources::candidate::ResourceKind;
        use serde_json::json;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        #[derive(Default)]
        struct State {
            refuse: AtomicBool,
            opens: AtomicUsize,
        }

        unsafe extern "C" fn prepare_once(
            context: *mut c_void,
            request: *const abi::rptadv_station_request_v1,
            output: *mut *mut c_void,
        ) -> i32 {
            // SAFETY: the test keeps this context and the provider table live throughout.
            let state = unsafe { &*context.cast::<State>() };
            if state.refuse.swap(false, Ordering::AcqRel) {
                return -1;
            }
            // SAFETY: forward the unchanged borrowed preparation and unique output slot.
            unsafe { (station::BINDING.0.prepare.unwrap())(context, request, output) }
        }

        unsafe extern "C" fn open_counted(
            context: *mut c_void,
            plan: *const c_void,
            frames: usize,
            output: *mut *mut c_void,
        ) -> i32 {
            // SAFETY: the complete context and original fixture plan outlive this call.
            let state = unsafe { &*context.cast::<State>() };
            state.opens.fetch_add(1, Ordering::Relaxed);
            unsafe { (station::BINDING.0.open_prepared.unwrap())(context, plan, frames, output) }
        }

        let _serial = fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let state = State::default();
        let mut ops = station::BINDING.0;
        ops.prepare = Some(prepare_once);
        ops.open_prepared = Some(open_counted);
        // SAFETY: the process-lifetime fixture exposes a complete host descriptor.
        let mut table = unsafe { *fixture::host_descriptor() };
        table.station_binding = &ops;
        table.context = ptr::from_ref(&state).cast_mut().cast();
        // SAFETY: both typed tables and the context remain live until all owners drop.
        let services = unsafe { HostServices::open(&table) }.unwrap();
        let first = station::binding(services);
        let mut radio = first.open_radio(160).unwrap();
        let port = station::LOCAL;
        let changed = station::prepare(
            &[(port, "1000", json!({}))],
            &[
                (
                    port,
                    ResourceKind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (
                    port,
                    ResourceKind::RxAudio,
                    "",
                    json!({"output_gain_db":-6}),
                ),
            ],
        );
        let id = port.parse().unwrap();
        let candidate = RadioPreparationApi::open()
            .unwrap()
            .prepare_station(changed.runtime().radio.port(id).unwrap(), "6")
            .unwrap();
        let attempt = NonZeroU64::new(2).unwrap();

        state.refuse.store(true, Ordering::Release);
        assert!(matches!(
            services.prepare_station_binding(&candidate, attempt),
            Err(Error::Operation)
        ));
        assert!(!state.refuse.load(Ordering::Acquire));

        let replacement = services
            .prepare_station_binding(&candidate, attempt)
            .unwrap();
        assert_eq!(
            radio.stage_station_binding(&replacement),
            Ok(StationStage::Handoff)
        );
        assert_eq!(state.opens.load(Ordering::Relaxed), 1);
    }
}
