//! Checked, process-lifetime private account provider. Ordinary hosts can omit this group.
use super::{Error, HostServices, abi};
use rpt_advanced_core::config::resources::candidate::ResourceId;
use std::mem::{MaybeUninit, offset_of, size_of};

impl HostServices {
    pub(crate) fn echo_provider(&self) -> Result<&abi::rptadv_managed_echo_provider_v2, Error> {
        let p = self.0.managed_echo_provider;
        if p.is_null() || !p.is_aligned() {
            return Err(Error::Admission);
        }
        let [extent, version] = unsafe { p.cast::<[u32; 2]>().read() };
        if version != 2 || (extent as usize) < size_of::<abi::rptadv_managed_echo_provider_v2>() {
            return Err(Error::Admission);
        }
        let ops = unsafe { &*p };
        if ops.begin.is_none()
            || ops.row.is_none()
            || ops.step.is_none()
            || ops.shutdown.is_none()
            || ops.observe.is_none()
            || !self.peer_step_available()
            || self.0.peer_prepare_audio.is_none()
        {
            return Err(Error::Admission);
        }
        Ok(ops)
    }

    /// Read the ordinary IAX group only for an explicit selected authority.
    pub(crate) fn asl_provider(&self) -> Result<abi::rptadv_asl_provider_v2, Error> {
        type Group = abi::rptadv_asl_provider_v2;
        let prefix = offset_of!(Group, prepare_with_codecs);
        let pointer = self.0.asl_provider;
        if pointer.is_null() || !pointer.is_aligned() {
            return Err(Error::Admission);
        }
        let [extent, version] = unsafe { pointer.cast::<[u32; 2]>().read() };
        if version != 2 || (extent as usize) < prefix {
            return Err(Error::Admission);
        }
        let extent = (extent as usize).min(size_of::<Group>());
        let bytes = extent - (extent - prefix) % size_of::<*const std::ffi::c_void>();
        let mut group = MaybeUninit::<Group>::zeroed();
        // The old prefix contains complete fields. An absent suffix is a nullable function pointer.
        let group = unsafe {
            std::ptr::copy_nonoverlapping(
                pointer.cast::<u8>(),
                group.as_mut_ptr().cast::<u8>(),
                bytes,
            );
            group.assume_init()
        };
        if !matches!(group.media_kind, 1 | 2)
            || group.reserved != 0
            || group.prepare.is_none()
            || group.step.is_none()
            || group.observe.is_none()
            || group.originate.is_none()
            || (group.media_kind == 1
                && (!self.peer_step_available() || self.0.peer_prepare_audio.is_none()))
        {
            return Err(Error::Admission);
        }
        Ok(group)
    }
    pub(crate) fn context(&self) -> *mut std::ffi::c_void {
        self.0.context
    }

    /// Validate the complete lower transport contract before the first account
    /// prepare, or before accepting a peer that advertises private source media.
    pub(crate) fn phone_provider(&self) -> Result<&abi::rptadv_phone_provider_v2, Error> {
        let pointer = self.0.phone_provider;
        if pointer.is_null() {
            return Err(Error::Admission);
        }
        // The immutable host table owns this nested pointer through final stop.
        // Check the fixed header before forming a reference to the full record.
        let [extent, version] = unsafe { pointer.cast::<[u32; 2]>().read_unaligned() };
        if !pointer.is_aligned()
            || version != 2
            || (extent as usize) < size_of::<abi::rptadv_phone_provider_v2>()
        {
            return Err(Error::Admission);
        }
        let group = unsafe { &*pointer };
        if group.prepare.is_none()
            || group.apply.is_none()
            || group.restore.is_none()
            || group.release.is_none()
            || group.observe.is_none()
            || group.begin.is_none()
            || group.poll.is_none()
            || group.cancel.is_none()
            || group.send_prepared_timed.is_none()
            || group.media_clock_reader.is_none()
            || self.0.peer_read_source.is_none()
            || !self.peer_step_available()
            || self.0.peer_prepare_audio.is_none()
            || self.0.peer_reset_encoder.is_none()
            || self.0.peer_elapsed_ms.is_none()
        {
            return Err(Error::Admission);
        }
        Ok(group)
    }

    /// Read a current native registration observation for use by both admission and status.
    pub(crate) fn phone_account_status(
        &self,
        port: ResourceId,
        account: ResourceId,
        generation: u64,
    ) -> Option<abi::rptadv_phone_account_status_v1> {
        let observe = self.phone_provider().ok()?.observe.unwrap();
        let mut status = abi::rptadv_phone_account_status_v1 {
            struct_size: size_of::<abi::rptadv_phone_account_status_v1>() as u32,
            abi_version: 1,
            generation: 0,
            state: 0,
            reserved: 0,
        };
        let result = unsafe {
            observe(
                self.context(),
                port.uuid().as_bytes().as_ptr(),
                account.uuid().as_bytes().as_ptr(),
                generation,
                &mut status,
            )
        };
        let expected_generation = if status.state == 0 { 0 } else { generation };
        (result == 0
            && status.struct_size as usize >= size_of::<abi::rptadv_phone_account_status_v1>()
            && status.abi_version == 1
            && status.reserved == 0
            && status.generation == expected_generation)
            .then_some(status)
    }
}
