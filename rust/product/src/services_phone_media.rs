//! Ordered, source-timed media and digits for one genuine authenticated transport.
use super::{Error, HostServices, PeerIo, ProtocolId, abi};
use std::{
    ffi::c_void,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

/// This epoch names one actual frontend clock reader for the lifetime of its
/// serial call. Observed failure/backwards time is sticky for that call.
pub(crate) struct PhoneClock {
    epoch: u64,
    read: unsafe extern "C" fn() -> u64,
    last: u64,
}
impl PhoneClock {
    pub(crate) fn prepare(services: HostServices) -> Result<Self, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let group = services.phone_provider()?;
        let mut out = abi::rptadv_media_clock_reader_v1 {
            struct_size: size_of::<abi::rptadv_media_clock_reader_v1>() as u32,
            abi_version: 1,
            clock_kind: 0,
            reserved: 0,
            read_ns: None,
        };
        if unsafe { group.media_clock_reader.unwrap()(services.context(), &mut out) } != 0
            || out.struct_size < size_of::<abi::rptadv_media_clock_reader_v1>() as u32
            || out.abi_version != 1
            || out.clock_kind != 1
            || out.reserved != 0
        {
            return Err(Error::Admission);
        }
        let read = out.read_ns.ok_or(Error::Admission)?;
        let origin = unsafe { read() };
        if origin == 0 {
            return Err(Error::Admission);
        }
        let epoch = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .map_err(|_| Error::Admission)?;
        Ok(Self {
            epoch,
            read,
            last: origin,
        })
    }
    pub(crate) fn now(&mut self) -> Result<u64, Error> {
        if self.epoch == 0 {
            return Err(Error::Operation);
        }
        let now = unsafe { (self.read)() };
        if now < self.last {
            self.epoch = 0;
            return Err(Error::Operation);
        }
        self.last = now;
        Ok(now)
    }
}

pub(crate) enum Input<'a> {
    Audio {
        start: u64,
        pcm: &'a [f32],
        born_ns: Option<u64>,
        concealed: bool,
    },
    Gap {
        start: u64,
        count: u32,
    },
    Discontinuity,
    Adaptation {
        start: u64,
        count: u32,
    },
    Digit(char),
}

struct Sink<'a> {
    dispatch: &'a mut dyn FnMut(Input<'_>) -> usize,
    epoch: u64,
    now: u64,
    failed: bool,
}
impl Sink<'_> {
    fn accept(&mut self, input: Input<'_>, maximum: usize) -> usize {
        if self.failed {
            return 0;
        }
        match catch_unwind(AssertUnwindSafe(|| (self.dispatch)(input))) {
            Ok(accepted) if accepted <= maximum => accepted,
            _ => {
                self.failed = true;
                0
            }
        }
    }
}
unsafe extern "C" fn timed(
    context: *mut c_void,
    start: u64,
    data: *const f32,
    count: usize,
    concealed: u32,
    birth: *const abi::rptadv_source_birth_v1,
) -> usize {
    let state = unsafe { &mut *context.cast::<Sink<'_>>() };
    if count > 4096 || data.is_null() || concealed > 1 || start.checked_add(count as u64).is_none()
    {
        state.failed = true;
        return 0;
    }
    let born_ns = if birth.is_null() {
        None
    } else {
        if unsafe { ptr::addr_of!((*birth).struct_size).read() }
            < size_of::<abi::rptadv_source_birth_v1>() as u32
        {
            state.failed = true;
            return 0;
        }
        let birth = unsafe { &*birth };
        if birth.abi_version != 1
            || birth.host_clock_epoch != state.epoch
            || birth.born_ns > state.now
        {
            state.failed = true;
            return 0;
        }
        Some(birth.born_ns)
    };
    let pcm = unsafe { std::slice::from_raw_parts(data, count) };
    state.accept(
        Input::Audio {
            start,
            pcm,
            born_ns,
            concealed: concealed != 0,
        },
        count,
    )
}
unsafe extern "C" fn gap(context: *mut c_void, start: u64, count: u32) -> u32 {
    let state = unsafe { &mut *context.cast::<Sink<'_>>() };
    if start.checked_add(u64::from(count)).is_none() {
        state.failed = true;
        return 0;
    }
    state.accept(Input::Gap { start, count }, count as usize) as u32
}
unsafe extern "C" fn discontinuity(context: *mut c_void) -> i32 {
    let state = unsafe { &mut *context.cast::<Sink<'_>>() };
    i32::from(state.accept(Input::Discontinuity, 1) == 0)
}
unsafe extern "C" fn adaptation(context: *mut c_void, start: u64, count: u32) -> i32 {
    let state = unsafe { &mut *context.cast::<Sink<'_>>() };
    if count == 0 || start.checked_add(u64::from(count)).is_none() {
        state.failed = true;
        return -1;
    }
    i32::from(state.accept(Input::Adaptation { start, count }, 1) == 0)
}
unsafe extern "C" fn digit(context: *mut c_void, symbol: u32) -> i32 {
    let state = unsafe { &mut *context.cast::<Sink<'_>>() };
    let Some(symbol) = char::from_u32(symbol).filter(|d| rpt_advanced_core::link::valid_digit(*d))
    else {
        state.failed = true;
        return -1;
    };
    i32::from(state.accept(Input::Digit(symbol), 1) == 0)
}

impl PeerIo {
    /// Return true on an observed native hangup. A telephone transport cannot
    /// contribute raw selected keys, finite Echo acknowledgements or ASL text.
    pub(crate) fn read_private(
        &mut self,
        dispatch: &mut dyn FnMut(Input<'_>) -> usize,
    ) -> Result<bool, Error> {
        if self.identity.protocol() != ProtocolId::Phone || !self.source_media() {
            return Err(Error::Admission);
        }
        let clock = self.private_clock.as_mut().ok_or(Error::Admission)?;
        let now = clock.now()?;
        let mut state = Sink {
            dispatch,
            epoch: clock.epoch,
            now,
            failed: false,
        };
        let sink = abi::rptadv_peer_source_sink_v1 {
            struct_size: size_of::<abi::rptadv_peer_source_sink_v1>() as u32,
            abi_version: 1,
            context: ptr::from_mut(&mut state).cast(),
            audio: None,
            gap: Some(gap),
            host_clock_epoch: clock.epoch,
            reference_now_ns: now,
            audio_timed: Some(timed),
            source_discontinuity: Some(discontinuity),
            digit: Some(digit),
            source_adaptation: Some(adaptation),
        };
        let mut result: abi::rptadv_peer_source_result_v1 = unsafe { std::mem::zeroed() };
        result.struct_size = size_of::<abi::rptadv_peer_source_result_v1>() as u32;
        result.abi_version = 1;
        let status = unsafe {
            self.services.0.peer_read_source.unwrap()(
                self.services.context(),
                self.handle.as_ptr(),
                0,
                &sink,
                None,
                ptr::null_mut(),
                &mut result,
            )
        };
        if status != 0
            || state.failed
            || result.struct_size < size_of::<abi::rptadv_peer_source_result_v1>() as u32
            || result.abi_version != 1
            || result.progress > 3
            || result.activity != 0
            || result.finish_pending != 0
            || result.represented_node_number != 0
            || result.state > 3
        {
            return Err(Error::InvalidFrame);
        }
        Ok(result.state == 3)
    }
}

impl PeerIo {
    /// Host/provider work records the birth once and retains it through all retries.
    pub(crate) fn private_now(&mut self) -> Result<u64, Error> {
        self.private_clock.as_mut().ok_or(Error::Admission)?.now()
    }
    /// Convert an already selected host-clock expiry into the provider clock
    /// once. Sample the provider first so a scheduling pause can only shorten it.
    pub(crate) fn private_deadline(&mut self, expires: u64) -> Result<Option<u32>, Error> {
        let elapsed = self.elapsed_ms();
        let now = self.private_now()?;
        let remaining = expires
            .checked_sub(now)
            .and_then(|ns| u32::try_from(ns / 1_000_000).ok());
        Ok(remaining
            .filter(|&ms| ms != 0)
            .and_then(|ms| elapsed.checked_add(ms)))
    }
    pub(crate) fn send_private(
        &mut self,
        encoded: &[u8],
        frames: u32,
        timestamp: u32,
        deadline: u32,
    ) -> Result<PrivateSend, Error> {
        if self.private_clock.is_none() {
            return Err(Error::Admission);
        }
        let group = self.services.phone_provider()?;
        match unsafe {
            group.send_prepared_timed.unwrap()(
                self.services.context(),
                self.handle.as_ptr(),
                encoded.as_ptr(),
                encoded.len(),
                frames,
                timestamp,
                deadline,
            )
        } {
            0 => Ok(PrivateSend::Accepted),
            1 => Ok(PrivateSend::WouldBlock),
            2 => Ok(PrivateSend::Expired),
            _ => Err(Error::Write),
        }
    }
}
pub(crate) enum PrivateSend {
    Accepted,
    WouldBlock,
    Expired,
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::*;
    use crate::link::session::tests::{fixture_phone_provider, peer_table, private_phone_peer_on};
    use std::cell::Cell;

    thread_local! {
        static PROVIDER_CASE: Cell<u32> = const { Cell::new(0) };
        static REFERENCE: Cell<u64> = const { Cell::new(0) };
    }

    unsafe extern "C" fn reference_ns() -> u64 {
        REFERENCE.get()
    }

    unsafe extern "C" fn clock_reader(
        _: *mut c_void,
        output: *mut rptadv_private_phone_host::abi::rptadv_media_clock_reader_v1,
    ) -> i32 {
        // SAFETY: prepare supplies a complete, writable result for this callback.
        let output = unsafe { &mut *output };
        output.clock_kind = 1;
        output.read_ns = Some(reference_ns);
        match PROVIDER_CASE.get() {
            1 => return -1,
            2 => output.struct_size -= 1,
            3 => output.abi_version = 2,
            4 => output.clock_kind = 2,
            5 => output.reserved = 1,
            _ => {}
        }
        0
    }

    #[test]
    fn private_source_requires_a_qualified_clock_and_never_recovers_a_regressed_epoch() {
        let mut group = *fixture_phone_provider();
        group.media_clock_reader = Some(clock_reader);
        let group = Box::leak(Box::new(group));
        let mut table = peer_table(true, true, true);
        table.phone_provider = ptr::from_ref(group).cast();
        // SAFETY: both tables are immutable for this test, and the provider and
        // its callbacks live for the complete lifetime of all clock readers.
        let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
        REFERENCE.set(100);
        for case in 1..=5 {
            PROVIDER_CASE.set(case);
            assert!(matches!(
                PhoneClock::prepare(services),
                Err(Error::Admission)
            ));
        }
        PROVIDER_CASE.set(0);
        REFERENCE.set(0);
        assert!(matches!(
            PhoneClock::prepare(services),
            Err(Error::Admission)
        ));

        REFERENCE.set(100);
        let mut clock = PhoneClock::prepare(services).unwrap();
        REFERENCE.set(120);
        assert!(matches!(clock.now(), Ok(120)));
        REFERENCE.set(119);
        assert!(matches!(clock.now(), Err(Error::Operation)));
        REFERENCE.set(125);
        assert!(matches!(clock.now(), Err(Error::Operation)));
        assert!(matches!(
            PhoneClock::prepare(services).unwrap().now(),
            Ok(125)
        ));
    }

    #[test]
    fn invalid_native_source_spans_are_rejected_before_dispatch() {
        let pcm = [0.25; 4097];
        let events = Cell::new(0);
        let mut dispatch = |_: Input<'_>| {
            events.set(events.get() + 1);
            1
        };
        let mut sink = Sink {
            dispatch: &mut dispatch,
            epoch: 1,
            now: 100,
            failed: false,
        };
        // SAFETY: both the sink and every non-null buffer remain live throughout
        // the synchronous calls. Invalid records change only the declared metadata.
        unsafe {
            for (start, data, count, concealed) in [
                (0, pcm.as_ptr(), pcm.len(), 0),
                (0, ptr::null(), 1, 0),
                (0, pcm.as_ptr(), 1, 2),
                (u64::MAX, pcm.as_ptr(), 1, 0),
            ] {
                let context = ptr::from_mut(&mut sink).cast();
                assert_eq!(
                    timed(context, start, data, count, concealed, ptr::null()),
                    0
                );
                assert_eq!(digit(context, u32::from('1')), 1);
                assert_eq!(events.get(), 0);
                sink.failed = false;
            }
            assert_eq!(gap(ptr::from_mut(&mut sink).cast(), u64::MAX, 1), 0);
            assert!(sink.failed);
            sink.failed = false;
            assert_eq!(digit(ptr::from_mut(&mut sink).cast(), u32::from('Z')), -1);
            assert!(sink.failed);
            assert_eq!(events.get(), 0);
            sink.failed = false;
            assert_eq!(
                timed(
                    ptr::from_mut(&mut sink).cast(),
                    100,
                    pcm.as_ptr(),
                    1,
                    0,
                    ptr::null()
                ),
                1
            );
        }
        assert_eq!(events.get(), 1);
    }

    unsafe extern "C" fn source_result(
        _: *mut c_void,
        _: *mut c_void,
        _: u32,
        _: *const abi::rptadv_peer_source_sink_v1,
        _: abi::rptadv_peer_source_text_v1,
        _: *mut c_void,
        output: *mut abi::rptadv_peer_source_result_v1,
    ) -> i32 {
        // SAFETY: read_private supplies a complete, writable result for this callback.
        let output = unsafe { &mut *output };
        match PROVIDER_CASE.get() {
            1 => return -1,
            2 => output.struct_size -= 1,
            3 => output.abi_version += 1,
            4 => output.progress = 4,
            5 => output.activity = 1,
            6 => output.finish_pending = 1,
            7 => output.represented_node_number = 1,
            8 => output.state = 4,
            _ => output.state = 3,
        }
        0
    }

    #[test]
    fn private_source_validates_provider_results_before_reporting_hangup() {
        let (mut phone, _) = private_phone_peer_on("1000");
        phone.services.0.peer_read_source = Some(source_result);
        let mut dispatch = |_: Input<'_>| panic!("observation must not deliver audio");
        for case in 1..=8 {
            PROVIDER_CASE.set(case);
            assert!(matches!(
                phone.read_private(&mut dispatch),
                Err(Error::InvalidFrame)
            ));
        }
        PROVIDER_CASE.set(0);
        assert!(matches!(phone.read_private(&mut dispatch), Ok(true)));
    }

    #[test]
    fn private_media_refuses_other_or_untimed_peer_owners_without_consuming_audio() {
        use crate::{
            link::session::tests::{Input as FixtureInput, phone_peer, source_peer},
            services::{PeerInput, SourceCompletion, SourceInput},
        };

        let pcm = [0.25; 160];
        let (mut echo, echo_state) = source_peer();
        let (mut phone, phone_state) = phone_peer();
        assert!(echo.source_media());
        assert!(!phone.source_media());
        for state in [&echo_state, &phone_state] {
            state
                .lock()
                .unwrap()
                .input
                .push_back(FixtureInput::Audio(pcm.to_vec()));
        }

        let mut dispatch = |_: Input<'_>| panic!("refused private read delivered audio");
        for peer in [&mut echo, &mut phone] {
            assert!(matches!(
                peer.read_private(&mut dispatch),
                Err(Error::Admission)
            ));
        }
        assert!(matches!(
            phone.send_private(&[0xff; 160], 160, 0, 40),
            Err(Error::Admission)
        ));

        let mut echo_samples = 0;
        echo.read_source(SourceCompletion::Pending, |input| {
            let SourceInput::Audio { samples, .. } = input else {
                panic!("expected ordinary EchoLink source audio");
            };
            assert_eq!(samples, pcm.as_slice());
            echo_samples += samples.len();
            samples.len()
        })
        .unwrap();
        assert_eq!(echo_samples, pcm.len());
        assert!(
            phone
                .read(|input| {
                    let PeerInput::Audio(samples) = input else {
                        panic!("expected ordinary phone audio");
                    };
                    assert_eq!(samples, pcm.as_slice());
                })
                .unwrap()
        );
        let phone_state = phone_state.lock().unwrap();
        assert!(phone_state.input.is_empty());
        assert!(phone_state.writes.is_empty());
    }

    unsafe extern "C" fn monotonic_ns() -> u64 {
        let mut timestamp = std::mem::MaybeUninit::<libc::timespec>::uninit();
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, timestamp.as_mut_ptr()) } != 0 {
            return 0;
        }
        let timestamp = unsafe { timestamp.assume_init() };
        u64::try_from(timestamp.tv_sec).unwrap() * 1_000_000_000
            + u64::try_from(timestamp.tv_nsec).unwrap()
    }

    #[test]
    fn native_source_reference_covers_packets_received_before_peer_adoption() {
        let received = unsafe { monotonic_ns() };
        assert_ne!(received, 0);
        let admitted = unsafe { monotonic_ns() };
        let mut clock = PhoneClock {
            epoch: 1,
            read: monotonic_ns,
            last: admitted,
        };
        let reference = clock
            .now()
            .expect("the actual native clock remains available");
        let after = unsafe { monotonic_ns() };
        assert!(
            (admitted..=after).contains(&reference),
            "private source reference must remain in the original native monotonic domain"
        );
        assert!(reference.checked_sub(received).is_some());
    }
}
