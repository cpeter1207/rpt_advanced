//! Typed create and update requests retain the callback/provider environment of the original native station.
use super::{PreparationError, PreparedStation, Product, Result, abi, owned, succeeded};
use rpt_advanced_core::config::resources::candidate::ResourceId;
use std::{
    any::Any,
    ffi::c_void,
    mem::size_of,
    ptr::{self, NonNull},
    sync::Arc,
};

/// Native descriptors and callbacks plus all owners to which their pointers refer.
pub struct NativeBindings {
    manifest: abi::UrpAstProviderManifest,
    callbacks: abi::UrpAstDirectCallbacks,
    _keep_alive: Arc<dyn Any + Send + Sync>,
}
impl NativeBindings {
    /// Retain a complete native callback/provider environment during the station lifetime.
    ///
    /// # Safety
    /// The guard must own every DSO, object and callback context reachable from both C records.
    /// Those pointers must remain valid on the threads and under the call ordering required by product1.
    pub unsafe fn from_owned<T: Any + Send + Sync>(
        guard: Arc<T>,
        manifest: abi::UrpAstProviderManifest,
        callbacks: abi::UrpAstDirectCallbacks,
    ) -> Self {
        Self {
            manifest,
            callbacks,
            _keep_alive: guard,
        }
    }
}
fn args(generation: u64, frames: u32) -> Result<abi::UrpNativeCreateArgs> {
    if generation == 0 || !(1..=4096).contains(&frames) {
        return Err(PreparationError::Limit);
    }
    Ok(abi::UrpNativeCreateArgs {
        struct_size: size_of::<abi::UrpNativeCreateArgs>() as u32,
        abi_version: 1,
        config: ptr::null(),
        providers: ptr::null(),
        callbacks: ptr::null(),
        generation_id: generation,
        maximum_frames: frames,
    })
}
/// Retains a stopped native result or one borrowed by an active runtime admission owner.
pub struct NativeStation {
    product: Arc<Product>,
    handle: NonNull<c_void>,
    id: ResourceId,
    updating: bool,
    _bindings: Box<NativeBindings>,
}
impl PreparedStation {
    /// Create a stopped native object while retaining the exact providers and callback contexts.
    /// This hardware admission belongs to activation, after the side-effect-free prepare call.
    pub fn create_stopped(
        &self,
        bindings: NativeBindings,
        generation: u64,
        frames: u32,
    ) -> Result<NativeStation> {
        let bindings = Box::new(bindings);
        let mut args = args(generation, frames)?;
        args.providers = &bindings.manifest;
        args.callbacks = &bindings.callbacks;
        let prepared = self.resolved()?.raw().as_ptr();
        let mut raw = ptr::null_mut();
        // SAFETY: the prepared owner, null config, retained callback environment and writable output satisfy product1.
        let status = unsafe {
            (self.product.stations().create.expect("validated"))(prepared, &args, &mut raw)
        };
        Ok(NativeStation {
            product: self.product.clone(),
            handle: owned(status, raw, None)?,
            id: self.port_id(),
            updating: false,
            _bindings: bindings,
        })
    }
}
/// Acknowledgment state returned by the serialized native update control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    /// Both callback owners have acknowledged the operation.
    Complete,
    /// Keep the physical station and its reverse state; poll again on the control owner.
    Pending,
}
fn progress(status: i32) -> Result<UpdateStatus> {
    if status == abi::URP_AST_RELOAD_PENDING as i32 {
        Ok(UpdateStatus::Pending)
    } else {
        succeeded(status).map(|()| UpdateStatus::Complete)
    }
}
/// An unconsumed token borrowed from the native station it can update.
pub struct PreparedUpdate<'a> {
    station: &'a mut NativeStation,
    token: NonNull<c_void>,
}
impl NativeStation {
    /// Stable UUID of the retained station.
    pub fn port_id(&self) -> ResourceId {
        self.id
    }
    /// Borrow the physical handle for the runtime's existing start, stop, routing and quiesce owner.
    ///
    /// # Safety
    /// The caller must use the same loaded product1 descriptor, serialize control calls, keep
    /// this guard alive, and successfully quiesce after starting the station before dropping it.
    /// The borrowed handle must never be separately destroyed.
    pub unsafe fn borrowed_handle(&mut self) -> NonNull<c_void> {
        self.handle
    }
    /// Create the reversible provider update without replacing the live station or its callbacks.
    pub fn prepare_update(
        &mut self,
        candidate: &PreparedStation,
        generation: u64,
        frames: u32,
    ) -> Result<PreparedUpdate<'_>> {
        self.product.same(&candidate.product)?;
        if self.id != candidate.port_id() {
            return Err(PreparationError::DifferentPort);
        }
        if self.updating {
            return Err(PreparationError::UpdateInProgress);
        }
        let args = args(generation, frames)?;
        let prepared = candidate.resolved()?.raw().as_ptr();
        let mut raw = ptr::null_mut();
        // SAFETY: a native update reuses its retained providers and callbacks. Both owners belong to the same product.
        let status = unsafe {
            (self.product.stations().prepare_update.expect("validated"))(
                self.handle.as_ptr(),
                prepared,
                &args,
                &mut raw,
            )
        };
        Ok(PreparedUpdate {
            station: self,
            token: owned(status, raw, None)?,
        })
    }
    /// Poll the ongoing update. Pending/error leaves its rollback state with the live station.
    pub fn accept_update(&mut self) -> Result<UpdateStatus> {
        if !self.updating {
            return Err(PreparationError::NoUpdate);
        }
        // SAFETY: this mutable borrow serializes access to the live station.
        progress(unsafe {
            (self
                .product
                .ordinary()
                .native_accept_update
                .expect("validated"))(self.handle.as_ptr())
        })
    }
    /// Commit the accepted generation or restore the retained generation. Retry while pending.
    pub fn finish_update(&mut self, commit: bool) -> Result<UpdateStatus> {
        if !self.updating {
            return Err(PreparationError::NoUpdate);
        }
        // SAFETY: the retained owner holds both generations until product1 acknowledges completion.
        let result = progress(unsafe {
            (self
                .product
                .ordinary()
                .native_finish_update
                .expect("validated"))(self.handle.as_ptr(), u32::from(commit))
        })?;
        if result == UpdateStatus::Complete {
            self.updating = false
        }
        Ok(result)
    }
}
impl PreparedUpdate<'_> {
    /// Transfer the token's pending generation to its original station.
    pub fn begin(self) -> Result<()> {
        // SAFETY: the exclusive native borrow pins the intended owner throughout this transfer.
        succeeded(unsafe {
            (self
                .station
                .product
                .ordinary()
                .native_begin_update
                .expect("validated"))(self.station.handle.as_ptr(), self.token.as_ptr())
        })?;
        self.station.updating = true;
        Ok(())
    }
}
impl Drop for PreparedUpdate<'_> {
    fn drop(&mut self) {
        // SAFETY: product1 destroys both unconsumed tokens and tokens whose contents have transferred.
        unsafe {
            (self
                .station
                .product
                .ordinary()
                .native_destroy_update
                .expect("validated"))(self.token.as_ptr())
        }
    }
}
impl Drop for NativeStation {
    fn drop(&mut self) {
        // SAFETY: the object was created stopped. Any external activation obeys borrowed_handle's
        // quiesce contract; the environment and product are retained until destruction returns.
        unsafe {
            (self.product.ordinary().native_destroy.expect("validated"))(self.handle.as_ptr())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::RadioPreparationApi;
    use super::*;
    use crate::fixture::station::{self, LOCAL, SECOND_LOCAL};
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Stub {
        created: Option<(u64, u32)>,
        prepared: Vec<(u64, u32)>,
        stopped_after_prepare: bool,
        pending_accept: bool,
        finish_calls: u32,
        reverted: bool,
        tokens_destroyed: usize,
        native_destroyed: bool,
    }

    unsafe fn observe<T>(handle: *mut c_void, operation: impl FnOnce(&mut Stub) -> T) -> T {
        // SAFETY: the station bindings retain this test's Arc through every operation.
        let state = unsafe { &*handle.cast::<Mutex<Stub>>() };
        operation(
            &mut state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    unsafe extern "C" fn create(
        _: *const c_void,
        args: *const abi::UrpNativeCreateArgs,
        output: *mut *mut c_void,
    ) -> i32 {
        // SAFETY: the test passes this factory a complete request and callback record.
        let args = unsafe { &*args };
        let handle = unsafe { (*args.callbacks).receive_context };
        unsafe {
            observe(handle, |state| {
                state.created = Some((args.generation_id, args.maximum_frames));
            });
            output.write(handle);
        }
        0
    }

    unsafe extern "C" fn prepare_update(
        handle: *mut c_void,
        _: *const c_void,
        args: *const abi::UrpNativeCreateArgs,
        output: *mut *mut c_void,
    ) -> i32 {
        // SAFETY: the test writes one uniquely owned token to the live output slot.
        let args = unsafe { &*args };
        unsafe {
            observe(handle, |state| {
                state
                    .prepared
                    .push((args.generation_id, args.maximum_frames));
            });
            output.write(Box::into_raw(Box::new(handle)).cast());
        }
        0
    }

    unsafe extern "C" fn begin(handle: *mut c_void, _: *mut c_void) -> i32 {
        unsafe {
            observe(handle, |state| {
                if state.stopped_after_prepare {
                    return abi::URP_AST_NOT_READY;
                }
                state.pending_accept = true;
                0
            })
        }
    }

    unsafe extern "C" fn accept(handle: *mut c_void) -> i32 {
        unsafe {
            observe(handle, |state| {
                i32::from(std::mem::take(&mut state.pending_accept))
            })
        }
    }

    unsafe extern "C" fn finish(handle: *mut c_void, commit: u32) -> i32 {
        unsafe {
            observe(handle, |state| {
                state.finish_calls += 1;
                match state.finish_calls {
                    1 => -6,
                    2 => 1,
                    _ => {
                        state.reverted = commit == 0;
                        0
                    }
                }
            })
        }
    }

    unsafe extern "C" fn token_destroy(token: *mut c_void) {
        // SAFETY: the station still owns its bindings while releasing this unique token.
        let handle = *unsafe { Box::from_raw(token.cast::<*mut c_void>()) };
        unsafe { observe(handle, |state| state.tokens_destroyed += 1) };
    }

    unsafe extern "C" fn native_destroy(handle: *mut c_void) {
        unsafe { observe(handle, |state| state.native_destroyed = true) };
    }

    #[test]
    fn pending_and_failed_rollback_retain_native_owner_until_acknowledged() {
        let mut api = unsafe {
            RadioPreparationApi::fixture_descriptors(|ordinary, _| {
                ordinary.native_begin_update = Some(begin);
                ordinary.native_accept_update = Some(accept);
                ordinary.native_finish_update = Some(finish);
                ordinary.native_destroy = Some(native_destroy);
                ordinary.native_destroy_update = Some(token_destroy);
            })
        }
        .unwrap();
        // Only the hardware edge is replaced. Candidates still use the released preparation table.
        let mut physical = *api.product.stations();
        physical.create = Some(create);
        physical.prepare_update = Some(prepare_update);
        // The copied table remains in this scope until all prepared and active owners drop.
        Arc::get_mut(&mut api.product).unwrap().station = NonNull::from(&mut physical);

        let configuration = |level| {
            station::prepare(
                &[
                    (LOCAL, "1000", json!({})),
                    (SECOND_LOCAL, "2000", json!({})),
                ],
                &[
                    (
                        LOCAL,
                        ResourceKind::Interface,
                        "",
                        json!({"audio":{"device_identifier":"usb"}}),
                    ),
                    (
                        SECOND_LOCAL,
                        ResourceKind::Interface,
                        "",
                        json!({"audio":{"device_identifier":"usb2"}}),
                    ),
                    (
                        LOCAL,
                        ResourceKind::RxSignaling,
                        "",
                        json!({"squelch":{"level":level}}),
                    ),
                ],
            )
        };
        let current = configuration(500);
        let changed = configuration(400);
        let local: ResourceId = LOCAL.parse().unwrap();
        let secondary: ResourceId = SECOND_LOCAL.parse().unwrap();
        let initial = api
            .prepare_station(current.runtime().radio.port(local).unwrap(), "6")
            .unwrap();
        let candidate_profile = changed.runtime().radio.port(local).unwrap();
        let candidate = api.prepare_station(candidate_profile, "6").unwrap();
        let other_port = api
            .prepare_station(changed.runtime().radio.port(secondary).unwrap(), "6")
            .unwrap();
        let other_provider = RadioPreparationApi::open()
            .unwrap()
            .prepare_station(candidate_profile, "6")
            .unwrap();
        assert!(!initial.equivalent(&candidate).unwrap());

        let guard = Arc::new(Mutex::new(Stub::default()));
        let bindings = || {
            // SAFETY: these callbacks use only the context owned by this retained Arc.
            let mut callbacks: abi::UrpAstDirectCallbacks = unsafe { std::mem::zeroed() };
            callbacks.receive_context = Arc::as_ptr(&guard).cast_mut().cast();
            unsafe { NativeBindings::from_owned(guard.clone(), std::mem::zeroed(), callbacks) }
        };
        for (generation, frames) in [(0, 160), (1, 0), (1, 4097)] {
            assert_eq!(
                initial.create_stopped(bindings(), generation, frames).err(),
                Some(PreparationError::Limit)
            );
        }
        assert_eq!(Arc::strong_count(&guard), 1);
        assert!(guard.lock().unwrap().created.is_none());
        let mut station = initial.create_stopped(bindings(), 1, 160).unwrap();
        assert_eq!(station.port_id(), local);
        // SAFETY: inspect the opaque identity without activating or separately destroying it.
        let handle = unsafe { station.borrowed_handle() };
        assert_eq!(handle.as_ptr(), Arc::as_ptr(&guard).cast_mut().cast());
        assert_eq!(guard.lock().unwrap().created, Some((1, 160)));
        drop(initial);
        drop(api);

        assert_eq!(station.accept_update(), Err(PreparationError::NoUpdate));
        assert_eq!(
            station.finish_update(false),
            Err(PreparationError::NoUpdate)
        );
        assert_eq!(
            station.prepare_update(&other_provider, 2, 160).err(),
            Some(PreparationError::DifferentProvider)
        );
        assert_eq!(
            station.prepare_update(&other_port, 2, 160).err(),
            Some(PreparationError::DifferentPort)
        );
        for (generation, frames) in [(0, 160), (2, 0), (2, 4097)] {
            assert_eq!(
                station.prepare_update(&candidate, generation, frames).err(),
                Some(PreparationError::Limit)
            );
        }
        assert!(guard.lock().unwrap().prepared.is_empty());

        drop(station.prepare_update(&candidate, 2, 1).unwrap());
        assert_eq!(guard.lock().unwrap().tokens_destroyed, 1);
        assert_eq!(station.accept_update(), Err(PreparationError::NoUpdate));

        // Native stop can occur after preparation and before the token transfers.
        let update = station.prepare_update(&candidate, 2, 160).unwrap();
        guard.lock().unwrap().stopped_after_prepare = true;
        assert_eq!(
            update.begin(),
            Err(PreparationError::Rejected {
                status: abi::URP_AST_NOT_READY,
                field: None,
            })
        );
        assert_eq!(station.accept_update(), Err(PreparationError::NoUpdate));
        {
            let mut state = guard.lock().unwrap();
            assert_eq!(state.tokens_destroyed, 2);
            assert!(!state.native_destroyed);
            state.stopped_after_prepare = false;
        }
        station
            .prepare_update(&candidate, 3, 4096)
            .unwrap()
            .begin()
            .unwrap();
        assert_eq!(guard.lock().unwrap().tokens_destroyed, 3);
        assert_eq!(station.accept_update().unwrap(), UpdateStatus::Pending);
        assert_eq!(
            station.prepare_update(&candidate, 4, 160).err(),
            Some(PreparationError::UpdateInProgress)
        );
        assert_eq!(station.accept_update().unwrap(), UpdateStatus::Complete);
        assert_eq!(
            station.finish_update(false),
            Err(PreparationError::Rejected {
                status: -6,
                field: None,
            })
        );
        assert_eq!(station.finish_update(false).unwrap(), UpdateStatus::Pending);
        assert_eq!(
            station.prepare_update(&candidate, 4, 160).err(),
            Some(PreparationError::UpdateInProgress)
        );
        assert!(!guard.lock().unwrap().native_destroyed);
        assert_eq!(Arc::strong_count(&guard), 2);
        assert_eq!(
            station.finish_update(false).unwrap(),
            UpdateStatus::Complete
        );
        assert!(guard.lock().unwrap().reverted);
        assert_eq!(
            station.finish_update(false),
            Err(PreparationError::NoUpdate)
        );

        station
            .prepare_update(&candidate, 4, 160)
            .unwrap()
            .begin()
            .unwrap();
        assert_eq!(station.accept_update().unwrap(), UpdateStatus::Pending);
        assert_eq!(station.accept_update().unwrap(), UpdateStatus::Complete);
        assert_eq!(station.finish_update(true).unwrap(), UpdateStatus::Complete);
        assert_eq!(station.accept_update(), Err(PreparationError::NoUpdate));
        assert_eq!(
            guard.lock().unwrap().prepared,
            [(2, 1), (2, 160), (3, 4096), (4, 160)]
        );
        assert_eq!(guard.lock().unwrap().tokens_destroyed, 4);
        assert!(!guard.lock().unwrap().reverted);
        drop(station);
        assert!(guard.lock().unwrap().native_destroyed);
        assert_eq!(Arc::strong_count(&guard), 1);
    }
}
