//! Process-lifetime owner for the portable product.

use crate::host_services::HostServicesOwner;

/// Product startup, reload, or shutdown failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeError {
    /// The product lifecycle table is incomplete.
    InvalidDescriptor,
    /// A required shared provider is missing or incompatible.
    Provider(crate::providers::ProviderError),
    /// Product start rejected the selected providers or configuration.
    Start,
    /// Product could not prepare the replacement configuration.
    Reload,
    /// Product could not quiesce all runtime owners.
    Stop,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidDescriptor => "product lifecycle descriptor is incomplete",
            Self::Start => "standalone product startup failed",
            Self::Reload => "standalone configuration reload failed",
            Self::Stop => "standalone product shutdown failed",
            Self::Provider(error) => return error.fmt(formatter),
        })
    }
}

impl std::error::Error for RuntimeError {}

type ServiceRequestReader = unsafe extern "C" fn() -> u32;

/// Running product and host context. Product stop precedes host/provider release.
pub struct ProductRuntime {
    reload: unsafe extern "C" fn() -> i32,
    reload_poll: unsafe extern "C" fn() -> i32,
    stop: unsafe extern "C" fn() -> i32,
    host: Option<HostServicesOwner>,
    providers: Option<Box<crate::providers::ProviderSet>>,
    product_stopped: bool,
    service_request: Option<ServiceRequestReader>,
}

/// Enable ingress only after a confirmed startup. A partial failure still owns its callbacks.
fn complete_start(
    status: i32,
    ready: impl FnOnce() -> Option<ServiceRequestReader>,
) -> Result<(bool, Option<ServiceRequestReader>), RuntimeError> {
    match status {
        0 => Ok((true, ready())),
        -2 => Ok((false, None)),
        _ => Err(RuntimeError::Start),
    }
}

impl ProductRuntime {
    /// Start the managed process without opening any radio or network account here.
    /// On -2 the product still owns callbacks; the foreground retains and drains
    /// this host and its libraries before returning the startup failure.
    pub(crate) fn start_management(provisioning: &[u8]) -> Result<(Self, bool), RuntimeError> {
        let providers = Box::new(
            crate::providers::ProviderSet::load_management().map_err(RuntimeError::Provider)?,
        );
        // SAFETY: moving the Box does not move its ProviderSet. ProductRuntime
        // releases the host and confirmed product before releasing the boxed DSO owners.
        let retained = unsafe { &*(providers.as_ref() as *const crate::providers::ProviderSet) };
        let descriptors = retained
            .product_runtime_descriptors()
            .map_err(RuntimeError::Provider)?;
        let start = retained
            .management_descriptor()
            .map_err(RuntimeError::Provider)?
            .start
            .ok_or(RuntimeError::InvalidDescriptor)?;
        let mut host = HostServicesOwner::new(None).map_err(RuntimeError::Provider)?;
        host.install_private(descriptors.product);
        host.install_asl()?;
        host.install_managed_echo(&descriptors)?;
        let reload = descriptors
            .product
            .reload_working
            .ok_or(RuntimeError::InvalidDescriptor)?;
        let reload_poll = descriptors
            .product
            .reload_poll
            .ok_or(RuntimeError::InvalidDescriptor)?;
        let stop = descriptors
            .product
            .stop
            .ok_or(RuntimeError::InvalidDescriptor)?;
        // SAFETY: the host/provider owners survive success and an unconfirmed failure.
        // Provisioning bytes remain readable until the synchronous entry returns.
        let status = unsafe {
            start(
                host.descriptor(),
                descriptors.control,
                descriptors.file,
                descriptors.speech,
                provisioning.as_ptr().cast(),
                provisioning.len(),
            )
        };
        let (started, service_request) = complete_start(status, || {
            host.open_asl();
            if crate::foreground::service_actions_enabled() {
                providers.service_request_reader()
            } else {
                None
            }
        })?;
        Ok((
            Self {
                service_request,
                stop,
                reload,
                reload_poll,
                host: Some(host),
                providers: Some(providers),
                product_stopped: false,
            },
            started,
        ))
    }

    /// Poll the opt-in Product extension while its DSO and host are retained.
    pub(crate) fn service_exit(&self) -> Option<std::process::ExitCode> {
        let read = self.service_request?;
        // SAFETY: the Product3 library owns the callback until stop releases the provider set.
        match unsafe { read() } {
            1 => Some(75.into()),
            2 => Some(76.into()),
            _ => None,
        }
    }

    /// Begin or poll the bounded trusted-host submission without blocking signal handling.
    pub(crate) fn working_reload(&self, pending: bool) -> Result<bool, RuntimeError> {
        // SAFETY: both callbacks belong to the retained product and operate on
        // its selected working store.
        let status = unsafe {
            if pending {
                (self.reload_poll)()
            } else {
                (self.reload)()
            }
        };
        match status {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(RuntimeError::Reload),
        }
    }

    /// Stop product workers before releasing host state and provider libraries.
    pub fn stop(&mut self) -> Result<(), RuntimeError> {
        self.stop_with(
            HostServicesOwner::asl_quiescent,
            HostServicesOwner::private_stopped,
            HostServicesOwner::join_asl,
        )
    }

    /// Keep both owners until the ordered shutdown finishes.
    fn stop_with(
        &mut self,
        asl_quiescent: fn(&HostServicesOwner) -> bool,
        private_stopped: fn(&HostServicesOwner) -> bool,
        join_asl: fn(&mut HostServicesOwner) -> bool,
    ) -> Result<(), RuntimeError> {
        if self.host.as_ref().is_some_and(|host| !asl_quiescent(host)) {
            return Err(RuntimeError::Stop);
        }
        if !self.product_stopped {
            if unsafe { (self.stop)() } != 0 {
                return Err(RuntimeError::Stop);
            }
            self.product_stopped = true;
        }
        if self
            .host
            .as_ref()
            .is_some_and(|host| !private_stopped(host))
        {
            return Err(RuntimeError::Stop);
        }
        if self.host.as_mut().is_some_and(|host| !join_asl(host)) {
            return Err(RuntimeError::Stop);
        }
        self.service_request = None;
        self.host.take();
        self.providers.take();
        Ok(())
    }
}

impl Drop for ProductRuntime {
    fn drop(&mut self) {
        if self.host.is_some() && self.stop().is_err() {
            // A failed stop may still have callbacks into host state and provider code.
            // Retain both rather than unloading code under live callbacks.
            std::mem::forget(self.host.take());
            std::mem::forget(self.providers.take());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi;
    use std::ffi::c_void;

    unsafe extern "C" fn complete() -> i32 {
        0
    }

    unsafe extern "C" fn pending() -> i32 {
        1
    }

    unsafe extern "C" fn reject() -> i32 {
        -1
    }

    #[test]
    fn runtime_errors_report_the_failed_lifecycle_phase() {
        use crate::providers::ProviderError;

        for (error, message) in [
            (
                RuntimeError::InvalidDescriptor,
                "product lifecycle descriptor is incomplete",
            ),
            (RuntimeError::Start, "standalone product startup failed"),
            (
                RuntimeError::Reload,
                "standalone configuration reload failed",
            ),
            (RuntimeError::Stop, "standalone product shutdown failed"),
            (
                RuntimeError::Provider(ProviderError::Load("fixture-provider.so.1")),
                "cannot load required provider fixture-provider.so.1",
            ),
        ] {
            assert_eq!(error.to_string(), message);
        }
    }

    #[test]
    fn only_confirmed_startup_enables_ingress_and_retains_the_service_reader() {
        use std::cell::Cell;

        extern "C" fn request() -> u32 {
            1
        }

        let ready_calls = Cell::new(0);
        let ready = || -> Option<ServiceRequestReader> {
            ready_calls.set(ready_calls.get() + 1);
            Some(request)
        };
        let (started, reader) = complete_start(-2, ready).unwrap();
        assert!(!started);
        assert!(reader.is_none());
        assert!(matches!(
            complete_start(-1, ready),
            Err(RuntimeError::Start)
        ));
        assert_eq!(ready_calls.get(), 0);

        let (started, reader) = complete_start(0, ready).unwrap();
        assert!(started);
        // SAFETY: the retained reader is the test callback, which takes no arguments.
        assert_eq!(unsafe { reader.unwrap()() }, 1);
        assert_eq!(ready_calls.get(), 1);
    }

    #[test]
    fn managed_reload_keeps_pending_receipt_and_stop_retries_keep_host() {
        let mut runtime = ProductRuntime {
            service_request: None,
            reload: pending,
            reload_poll: complete,
            stop: reject,
            host: Some(HostServicesOwner::new(None).unwrap()),
            providers: None,
            product_stopped: false,
        };
        assert_eq!(runtime.service_exit(), None);
        extern "C" fn restart() -> u32 {
            1
        }
        extern "C" fn reboot() -> u32 {
            2
        }
        extern "C" fn unknown() -> u32 {
            90
        }
        for (read, expected) in [
            (restart as unsafe extern "C" fn() -> u32, Some(75.into())),
            (reboot, Some(76.into())),
            (unknown, None),
        ] {
            runtime.service_request = Some(read);
            assert_eq!(runtime.service_exit(), expected);
        }
        runtime.service_request = Some(reboot);
        assert_eq!(runtime.working_reload(false), Ok(true));
        assert_eq!(runtime.working_reload(true), Ok(false));
        runtime.reload_poll = reject;
        assert_eq!(runtime.working_reload(true), Err(RuntimeError::Reload));

        assert_eq!(runtime.stop(), Err(RuntimeError::Stop));
        assert!(runtime.host.is_some());
        runtime.stop = complete;
        assert_eq!(runtime.stop(), Ok(()));
        assert!(runtime.host.is_none());
        assert_eq!(runtime.service_exit(), None);
        runtime.stop = reject;
        assert_eq!(runtime.stop(), Ok(()));
    }

    #[test]
    fn dropping_each_live_runtime_attempts_stop_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static STOPS: AtomicUsize = AtomicUsize::new(0);

        extern "C" fn stop_once() -> i32 {
            if STOPS.fetch_add(1, Ordering::Relaxed) == 0 {
                return -1;
            }
            0
        }

        let runtime = || ProductRuntime {
            service_request: None,
            reload: reject,
            reload_poll: reject,
            stop: stop_once,
            host: Some(HostServicesOwner::new(None).unwrap()),
            providers: Some(Box::new(
                crate::providers::ProviderSet::load_selected(None, |_| false).unwrap(),
            )),
            product_stopped: false,
        };
        drop(runtime());
        assert_eq!(STOPS.load(Ordering::Relaxed), 1);
        drop(runtime());
        assert_eq!(STOPS.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn each_pending_owner_fences_release_and_product_stop_is_not_repeated() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static PRODUCT_STOPS: AtomicUsize = AtomicUsize::new(0);

        extern "C" fn stop_product() -> i32 {
            PRODUCT_STOPS.fetch_add(1, Ordering::Relaxed);
            0
        }

        let mut runtime = ProductRuntime {
            service_request: None,
            reload: reject,
            reload_poll: reject,
            stop: stop_product,
            host: Some(HostServicesOwner::new(None).unwrap()),
            providers: Some(Box::new(
                crate::providers::ProviderSet::load_selected(None, |_| false).unwrap(),
            )),
            product_stopped: false,
        };
        let ready = |_: &HostServicesOwner| true;
        let pending = |_: &HostServicesOwner| false;
        let unexpected_phone = |_: &HostServicesOwner| -> bool {
            panic!("private calls were drained before ASL ingress closed")
        };
        let unexpected_join = |_: &mut HostServicesOwner| -> bool {
            panic!("ASL worker was joined before preceding owners drained")
        };
        assert_eq!(
            runtime.stop_with(pending, unexpected_phone, unexpected_join),
            Err(RuntimeError::Stop)
        );
        assert_eq!(PRODUCT_STOPS.load(Ordering::Relaxed), 0);
        assert!(runtime.host.is_some() && runtime.providers.is_some());

        assert_eq!(
            runtime.stop_with(ready, pending, unexpected_join),
            Err(RuntimeError::Stop)
        );
        assert_eq!(PRODUCT_STOPS.load(Ordering::Relaxed), 1);
        assert!(runtime.host.is_some() && runtime.providers.is_some());

        assert_eq!(
            runtime.stop_with(ready, ready, |_| false),
            Err(RuntimeError::Stop)
        );
        assert_eq!(PRODUCT_STOPS.load(Ordering::Relaxed), 1);
        assert!(runtime.host.is_some() && runtime.providers.is_some());

        assert_eq!(runtime.stop_with(ready, ready, |_| true), Ok(()));
        assert_eq!(PRODUCT_STOPS.load(Ordering::Relaxed), 1);
        assert!(runtime.host.is_none() && runtime.providers.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn supervisor_drains_after_start_failure_service_request_or_radio_recovery() {
        use crate::foreground::ForegroundError;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        static STOPS: AtomicUsize = AtomicUsize::new(0);
        static POLLS: AtomicUsize = AtomicUsize::new(0);

        extern "C" fn stop_after_retry() -> i32 {
            if STOPS.fetch_add(1, Ordering::Relaxed) == 0 {
                return -1;
            }
            0
        }

        extern "C" fn request_restart() -> u32 {
            POLLS.fetch_add(1, Ordering::Relaxed);
            1
        }

        let stop = AtomicBool::new(false);
        let reload = AtomicBool::new(false);
        for (started, request, recover, stopping, stop_during_scan) in [
            (false, true, false, false, false),
            (true, true, true, false, false),
            (true, false, true, false, false),
            (true, false, true, true, false),
            (true, false, true, false, true),
        ] {
            STOPS.store(0, Ordering::Relaxed);
            POLLS.store(0, Ordering::Relaxed);
            stop.store(stopping, Ordering::Relaxed);
            let runtime = ProductRuntime {
                service_request: request.then_some(request_restart),
                reload: reject,
                reload_poll: reject,
                stop: stop_after_retry,
                host: Some(HostServicesOwner::new(None).unwrap()),
                providers: None,
                product_stopped: false,
            };
            let result = crate::foreground::supervise(runtime, started, &stop, &reload, || {
                if stop_during_scan {
                    stop.store(true, Ordering::Release);
                }
                recover
            });
            if started {
                let expected = if stopping || stop_during_scan {
                    std::process::ExitCode::SUCCESS
                } else if request {
                    75.into()
                } else {
                    std::process::ExitCode::FAILURE
                };
                assert_eq!(result.unwrap(), expected);
            } else {
                assert!(matches!(
                    result,
                    Err(ForegroundError::Runtime(RuntimeError::Start))
                ));
            }
            assert_eq!(STOPS.load(Ordering::Relaxed), 2);
            assert_eq!(
                POLLS.load(Ordering::Relaxed),
                usize::from(started && request)
            );
        }
    }

    unsafe extern "C" fn allow_registration_fixture(
        _: *const abi::rptadv_incoming_peer_v1,
        _: *mut c_void,
    ) -> i32 {
        0
    }

    unsafe extern "C" fn reject_unsolicited_peer(
        _: *const abi::rptadv_incoming_peer_v1,
        _: *mut c_void,
    ) -> i32 {
        1
    }

    fn phone_product() -> abi::rptadv_product_descriptor_v1 {
        // SAFETY: all unspecified descriptor fields are nullable pointers or scalars.
        let mut product: abi::rptadv_product_descriptor_v1 = unsafe { std::mem::zeroed() };
        product.struct_size = size_of::<abi::rptadv_product_descriptor_v1>() as u32;
        product.abi_version = 8;
        product.capability = *b"rptadv.prod8\0\0\0\0";
        product.authorize_incoming = Some(allow_registration_fixture);
        product.incoming = Some(reject_unsolicited_peer);
        product
    }

    #[test]
    fn frontend_phone_group_authenticates_and_withdraws_the_actual_sip_socket() {
        let product = phone_product();
        let mut host = HostServicesOwner::new(None).unwrap();
        host.install_private(&product);
        let table = host.descriptor();
        unsafe { super::test_phone_group::register(table.context, table.phone_provider.cast()) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while !host.private_stopped() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[test]
    fn private_transport_requires_both_product_admission_callbacks() {
        let mut product = phone_product();
        product.incoming = None;
        let mut host = HostServicesOwner::new(None).unwrap();
        host.install_private(&product);
        assert!(host.descriptor().phone_provider.is_null());
        assert!(host.private_stopped());
    }

    #[test]
    fn scoped_sip_originate_reaches_the_registered_recipient_and_releases_its_dialog() {
        unsafe extern "C" fn idle_step(_: *mut std::ffi::c_void) -> i32 {
            0
        }

        let product = phone_product();
        let mut host = HostServicesOwner::new(None).unwrap();
        host.install_private(&product);
        let table = host.descriptor();
        let peer_info = table.peer_info.unwrap();
        // SAFETY: both callback tables belong to the live frontend through confirmed shutdown.
        unsafe {
            super::test_phone_group::originate_and_release(
                table.context,
                table.phone_provider.cast(),
                |peer, info| {
                    let mut registration = std::ptr::dangling_mut();
                    let attach = table.peer_step_attach.unwrap();
                    assert_eq!(
                        attach(
                            table.context,
                            peer,
                            None,
                            std::ptr::null_mut(),
                            &mut registration
                        ),
                        -1
                    );
                    assert!(registration.is_null());
                    assert_eq!(
                        attach(
                            table.context,
                            peer,
                            Some(idle_step),
                            std::ptr::null_mut(),
                            &mut registration
                        ),
                        0
                    );
                    assert!(!registration.is_null());
                    let mut duplicate = std::ptr::dangling_mut();
                    assert_eq!(
                        attach(
                            table.context,
                            peer,
                            Some(idle_step),
                            std::ptr::null_mut(),
                            &mut duplicate,
                        ),
                        -1
                    );
                    assert!(duplicate.is_null());
                    assert_eq!(
                        table.peer_send_digit.unwrap()(table.context, peer, b'?'),
                        -1
                    );
                    assert_eq!(
                        table.peer_send_prepared.unwrap()(
                            table.context,
                            peer,
                            std::ptr::null(),
                            0,
                            0,
                            0
                        ),
                        -1
                    );
                    let mut prior_info: abi::rptadv_peer_info_v1 = std::mem::zeroed();
                    // This extent still includes the common prefix, but cannot hold SIP metadata.
                    prior_info.struct_size = (std::mem::size_of_val(&prior_info) - 1) as u32;
                    prior_info.abi_version = 1;
                    prior_info.qso_generation = u64::MAX;
                    assert_eq!(peer_info(table.context, peer, &mut prior_info), -1);
                    assert_eq!(prior_info.qso_generation, u64::MAX);

                    let read = |output| {
                        table.peer_read_source.unwrap()(
                            table.context,
                            peer,
                            0,
                            std::ptr::null(),
                            None,
                            std::ptr::null_mut(),
                            output,
                        )
                    };
                    let mut source: abi::rptadv_peer_source_result_v1 = std::mem::zeroed();
                    let source_size = std::mem::size_of_val(&source) as u32;
                    source.state = u32::MAX;
                    for (size, version) in [(source_size - 1, 1), (source_size, 2)] {
                        source.struct_size = size;
                        source.abi_version = version;
                        assert_eq!(read(&mut source), -1);
                        assert_eq!(source.state, u32::MAX);
                    }
                    assert_eq!(read(std::ptr::null_mut()), -1);
                    source.struct_size = source_size;
                    source.abi_version = 1;
                    assert_eq!(read(&mut source), 0);
                    assert_eq!((source.state, source.progress), (1, 0));

                    let prepare = |(pcm, count), (bytes, capacity), result| {
                        table.peer_prepare_audio.unwrap()(
                            table.context,
                            peer,
                            pcm,
                            count,
                            bytes,
                            capacity,
                            0,
                            result,
                        )
                    };
                    let pcm = [0.25_f32; 160];
                    let mut bytes = [0xa5u8; 160 * size_of::<f32>()];
                    let input = (pcm.as_ptr(), pcm.len());
                    let output = (bytes.as_mut_ptr(), bytes.len());
                    let mut encoded: abi::rptadv_codec_encode_result_v1 = std::mem::zeroed();
                    let result_size = std::mem::size_of_val(&encoded) as u32;
                    encoded.struct_size = result_size - 1;
                    encoded.encoded_bytes = usize::MAX;
                    assert_eq!(prepare(input, output, &mut encoded), -1);
                    assert_eq!(prepare(input, output, std::ptr::null_mut()), -1);
                    encoded.struct_size = result_size;
                    assert_eq!(prepare((std::ptr::null(), 1), output, &mut encoded), -1);
                    assert_eq!(prepare(input, (std::ptr::null_mut(), 1), &mut encoded), -1);
                    // The ABI rejects an entirely empty, unflushed operation.
                    assert_eq!(
                        prepare(
                            (std::ptr::null(), 0),
                            (std::ptr::null_mut(), 0),
                            &mut encoded
                        ),
                        -1
                    );
                    assert_eq!(encoded.encoded_bytes, usize::MAX);
                    assert_eq!(table.peer_reset_encoder.unwrap()(table.context, peer), 0);
                    let nonfinite = [f32::NAN];
                    assert_eq!(prepare((nonfinite.as_ptr(), 1), output, &mut encoded), -1);
                    assert_eq!(encoded.encoded_bytes, usize::MAX);

                    // The external gateway accepts PCM; only the worker encodes PCMU.
                    // A short output buffer must not consume PCM.
                    const OUTPUT_FULL: i32 = 2;
                    assert_eq!(
                        prepare(input, (bytes.as_mut_ptr(), bytes.len() - 1), &mut encoded),
                        OUTPUT_FULL
                    );
                    assert_eq!(encoded.status, OUTPUT_FULL as u32);
                    assert_eq!(encoded.required_capacity, bytes.len());
                    assert_eq!((encoded.consumed_frames, encoded.encoded_bytes), (0, 0));
                    assert!(bytes.iter().all(|byte| *byte == 0xa5));

                    let output = (bytes.as_mut_ptr(), bytes.len());
                    assert_eq!(prepare(input, output, &mut encoded), 0);
                    assert_eq!(encoded.encoded_bytes, bytes.len());
                    assert!(
                        bytes.chunks_exact(4).all(|chunk| {
                            f32::from_ne_bytes(chunk.try_into().unwrap()) == pcm[0]
                        })
                    );
                    assert_eq!(encoded.consumed_frames, pcm.len());
                    assert_eq!(encoded.source_start_frames, 0);
                    assert_eq!((encoded.source_frames, encoded.packet_frames), (160, 160));

                    let send = (*table.phone_provider).send_prepared_timed.unwrap();
                    // An already-expired deadline prevents any native socket write.
                    let submit_expired = |count, frames| {
                        send(table.context, peer, bytes.as_ptr(), count, frames, 0, 0)
                    };
                    assert_eq!(
                        submit_expired(encoded.encoded_bytes, encoded.packet_frames),
                        2
                    );
                    assert_eq!(
                        submit_expired(encoded.encoded_bytes, encoded.packet_frames - 1),
                        -1
                    );
                    assert_eq!(
                        submit_expired(encoded.encoded_bytes - 1, encoded.packet_frames),
                        -1
                    );
                    let result = peer_info(table.context, peer, info.cast());
                    table.peer_step_stop.unwrap()(table.context, registration);
                    table.peer_step_detach.unwrap()(table.context, registration);
                    result
                },
                table.peer_destroy.unwrap(),
                || host.private_stopped(),
            )
        };
    }
}

#[cfg(test)]
#[path = "../../private-phone-host/tests/support/frontend_account.rs"]
mod test_phone_group;
