//! Rust implementation of the rate-adjusting PCM ring ABI major three.
//!
//! The exported C descriptor keeps Rust types and allocation details private.
//! PCM crossing this ABI is mono canonical `f32` in the inclusive normalized
//! range `-1.0..=1.0`; hardware and Asterisk conversions remain outside it.

#![deny(unsafe_op_in_unsafe_fn)]
#![cfg_attr(not(target_has_atomic = "64"), allow(dead_code))]

#[cfg(not(target_has_atomic = "64"))]
compile_error!("rate_adjusting_pcm_ring3 requires lock-free 64-bit atomics");

mod mute;
mod plc;
mod ring;
mod samplerate_adapter;

use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use std::alloc::{Layout, alloc, dealloc};

use ring::{CreateError, Observation, PlcMode, Ring, Settings};

/// ABI major implemented by this opaque descriptor.
const ABI_VERSION: u32 = 3;
/// Successful descriptor-operation result.
const RESULT_OK: c_int = 0;
/// Descriptor-operation result for an invalid caller argument.
const RESULT_INVALID_ARGUMENT: c_int = -1;
/// Descriptor-operation result for a control-plane allocation failure.
const RESULT_NO_MEMORY: c_int = -2;
/// Descriptor-operation result for an unavailable or failed adapter.
const RESULT_ADAPTER_ERROR: c_int = -3;
/// Stable capability name published through the immutable descriptor.
const CAPABILITY_NAME: &[u8] = b"rptadv.rate-adjusting-pcm-ring.f32\0";

/// Opaque C handle containing the Rust-owned rate-adjusting ring.
#[repr(C)]
pub struct Rpcr3Ring {
    ring: Ring,
}

/// Immutable construction settings supplied before real-time use begins.
#[repr(C)]
struct Config {
    struct_size: u32,
    abi_version: u32,
    capacity_samples: u64,
    input_rate_hz: u32,
    output_rate_hz: u32,
    reserve_samples: u64,
    target_samples: u64,
    max_producer_samples: u64,
    max_output_samples: u64,
    plc_mode: u32,
}

/// C-compatible best-effort ring measurement snapshot.
#[repr(C)]
#[derive(Default)]
struct CObservation {
    struct_size: u32,
    abi_version: u32,
    capacity_samples: u64,
    available_samples: u64,
    reserve_samples: u64,
    filtered_occupancy_samples: u64,
    target_samples: u64,
    ratio_correction_ppm: i32,
    reserved: u32,
    discarded_samples: u64,
    missing_samples: u64,
    consecutive_shortfall_samples: u64,
    shortfall_average_milli: u64,
    adapter_error_count: u64,
}

/// C function type that constructs one stopped ring.
type RingCreate = extern "C" fn(*const Config, *mut *mut Rpcr3Ring) -> c_int;
/// C function type that tears down one stopped ring.
type RingDestroy = extern "C" fn(*mut Rpcr3Ring);
/// C function type that writes one producer sample.
type ProducerPushSample = extern "C" fn(*mut Rpcr3Ring, f32, *mut bool) -> c_int;
/// C function type that writes a chronological producer block.
type ProducerPush = extern "C" fn(*mut Rpcr3Ring, *const f32, u64, *mut u64) -> c_int;
/// C function type that renders one converted output sample.
type ConsumerRenderSample = extern "C" fn(*mut Rpcr3Ring, *mut f32, *mut bool) -> c_int;
/// C function type that renders an arbitrary converted output block.
type ConsumerRender = extern "C" fn(*mut Rpcr3Ring, *mut f32, u64, *mut u64) -> c_int;
/// C function type that discards a completed burst before the next prime.
type ConsumerReset = extern "C" fn(*mut Rpcr3Ring) -> c_int;
/// C function type that copies a diagnostic snapshot.
type Observe = extern "C" fn(*const Rpcr3Ring, *mut CObservation) -> c_int;
/// C function type reporting the immutable intrinsic output delay.
type OutputDelay = extern "C" fn(*const Rpcr3Ring, *mut u64) -> c_int;
/// C function type publishing a counted missing-source span.
type ProducerGap = extern "C" fn(*mut Rpcr3Ring, u64, *mut u64) -> c_int;
/// Compatible source-metadata entrypoints; each endpoint keeps its original owner.
type ProducerPushTagged = extern "C" fn(
    *mut Rpcr3Ring,
    *const f32,
    u64,
    u64,
    u64,
    *const mute::Span,
    u32,
    *mut u64,
) -> c_int;
/// C function type publishing an accepted prefix of interval-only updates.
type ProducerMute = extern "C" fn(*mut Rpcr3Ring, u64, *const mute::Span, u32, *mut u32) -> c_int;
/// C function type publishing one finite source boundary.
type ProducerFinish = extern "C" fn(*mut Rpcr3Ring, *mut u64) -> c_int;
/// C function type acquiring the latest finite boundary's outcome.
type FinishQuery = extern "C" fn(*const Rpcr3Ring, u64, *mut u32) -> c_int;
/// Compatible timed rendering shares the sole consumer and existing PCM/PLC path.
type ConsumerRenderTimed =
    extern "C" fn(*mut Rpcr3Ring, *mut f32, *mut ring::SampleTiming) -> c_int;

/// Versioned C function table exported by the shared object.
#[repr(C)]
pub struct Descriptor {
    struct_size: u32,
    abi_version: u32,
    capability_name: *const c_char,
    ring_create: RingCreate,
    ring_destroy: RingDestroy,
    ring_producer_push_sample: ProducerPushSample,
    ring_producer_push: ProducerPush,
    ring_consumer_render_sample: ConsumerRenderSample,
    ring_consumer_render: ConsumerRender,
    ring_consumer_reset: ConsumerReset,
    ring_observe: Observe,
    ring_output_delay: OutputDelay,
    ring_producer_gap: ProducerGap,
    ring_producer_push_tagged: ProducerPushTagged,
    ring_producer_mute: ProducerMute,
    ring_producer_finish: ProducerFinish,
    ring_finish_status: FinishQuery,
    ring_consumer_render_sample_timed: ConsumerRenderTimed,
    ring_consumer_render_prefix: ConsumerRender,
}

// The descriptor contains immutable data and function pointers valid for the
// loaded shared object's lifetime.
unsafe impl Sync for Descriptor {}

/// Validate a caller-owned config prefix before copying scalar values.
unsafe fn checked_config(config: *const Config) -> Result<Settings, c_int> {
    let config = NonNull::new(config.cast_mut()).ok_or(RESULT_INVALID_ARGUMENT)?;
    // Read the size before borrowing the full structure: an older caller may
    // supply only a smaller, readable prefix.
    if unsafe { ptr::addr_of!((*config.as_ptr()).struct_size).read() } < size_of::<Config>() as u32
        || unsafe { ptr::addr_of!((*config.as_ptr()).abi_version).read() } != ABI_VERSION
    {
        return Err(RESULT_INVALID_ARGUMENT);
    }
    let config = unsafe { config.as_ref() };
    let settings = Settings {
        capacity: config.capacity_samples,
        input_rate_hz: config.input_rate_hz,
        output_rate_hz: config.output_rate_hz,
        reserve: config.reserve_samples,
        target: config.target_samples,
        max_producer: config.max_producer_samples,
        max_output: config.max_output_samples,
        plc: PlcMode::from_ffi(config.plc_mode).map_err(|_| RESULT_INVALID_ARGUMENT)?,
    };
    settings.validate().map_err(|_| RESULT_INVALID_ARGUMENT)?;
    Ok(settings)
}

/// Borrow input after the public entrypoint checks its validated block bound.
unsafe fn checked_input<'a>(input: *const f32, samples: u64) -> Result<&'a [f32], c_int> {
    if samples == 0 {
        return Ok(&[]);
    }
    let length = samples as usize;
    let input = NonNull::new(input.cast_mut()).ok_or(RESULT_INVALID_ARGUMENT)?;
    Ok(unsafe { core::slice::from_raw_parts(input.as_ptr(), length) })
}

/// Borrow output after the public entrypoint checks its validated block bound.
unsafe fn checked_output<'a>(output: *mut f32, samples: u64) -> Result<&'a mut [f32], c_int> {
    if samples == 0 {
        return Ok(&mut []);
    }
    let length = samples as usize;
    let output = NonNull::new(output).ok_or(RESULT_INVALID_ARGUMENT)?;
    Ok(unsafe { core::slice::from_raw_parts_mut(output.as_ptr(), length) })
}

/// Recover a live opaque ring pointer without taking ownership.
unsafe fn checked_ring<'a>(ring: *mut Rpcr3Ring) -> Result<&'a Rpcr3Ring, c_int> {
    unsafe { ring.as_ref() }.ok_or(RESULT_INVALID_ARGUMENT)
}

/// Allocate the opaque handle through one control-plane allocator callback.
fn allocate_ring_handle_with(
    ring: Ring,
    allocator: unsafe fn(Layout) -> *mut u8,
) -> Result<*mut Rpcr3Ring, ()> {
    let layout = Layout::new::<Rpcr3Ring>();
    let handle = unsafe { allocator(layout).cast::<Rpcr3Ring>() };
    let Some(handle) = NonNull::new(handle) else {
        return Err(());
    };
    unsafe {
        handle.as_ptr().write(Rpcr3Ring { ring });
    }
    Ok(handle.as_ptr())
}

/// Apply a resolved dynamic adapter to a validated public construction request.
fn ring_create_with_adapter(
    config: *const Config,
    output: *mut *mut Rpcr3Ring,
    adapter: Result<samplerate_adapter::AdapterFunctions, ()>,
) -> c_int {
    ring_create_with_adapter_and_allocator(config, output, adapter, alloc)
}

/// Apply a resolved dynamic adapter through one control-plane handle allocator.
fn ring_create_with_adapter_and_allocator(
    config: *const Config,
    output: *mut *mut Rpcr3Ring,
    adapter: Result<samplerate_adapter::AdapterFunctions, ()>,
    allocator: unsafe fn(Layout) -> *mut u8,
) -> c_int {
    let Some(output) = NonNull::new(output) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let settings = match unsafe { checked_config(config) } {
        Ok(settings) => settings,
        Err(error) => return error,
    };
    unsafe {
        *output.as_ptr() = ptr::null_mut();
    }
    let adapter = match adapter {
        Ok(adapter) => adapter,
        Err(()) => return RESULT_ADAPTER_ERROR,
    };
    finish_ring_create(output, Ring::create(settings, adapter), allocator)
}

/// Translate construction failures and publish a fully initialized opaque handle.
fn finish_ring_create(
    output: NonNull<*mut Rpcr3Ring>,
    ring: Result<Ring, CreateError>,
    allocator: unsafe fn(Layout) -> *mut u8,
) -> c_int {
    let ring = match ring {
        Ok(ring) => ring,
        Err(CreateError::NoMemory) => return RESULT_NO_MEMORY,
        Err(CreateError::Invalid) => return RESULT_INVALID_ARGUMENT,
        Err(CreateError::Adapter) => return RESULT_ADAPTER_ERROR,
    };
    let ring = match allocate_ring_handle_with(ring, allocator) {
        Ok(ring) => ring,
        Err(()) => return RESULT_NO_MEMORY,
    };
    unsafe {
        *output.as_ptr() = ring;
    }
    RESULT_OK
}

/// Construct a ring and its required dynamic converter before audio starts.
extern "C" fn ring_create(config: *const Config, output: *mut *mut Rpcr3Ring) -> c_int {
    ring_create_with_adapter(config, output, samplerate_adapter::load_functions())
}

/// Destroy a stopped ring and all control-plane allocations it owns.
extern "C" fn ring_destroy(ring: *mut Rpcr3Ring) {
    let Some(ring) = NonNull::new(ring) else {
        return;
    };
    unsafe {
        ptr::drop_in_place(ring.as_ptr());
        dealloc(ring.as_ptr().cast::<u8>(), Layout::new::<Rpcr3Ring>());
    }
}

/// Publish one producer sample and report whether unread storage accepted it.
extern "C" fn ring_producer_push_sample(
    ring: *mut Rpcr3Ring,
    sample: f32,
    accepted: *mut bool,
) -> c_int {
    let Some(accepted) = NonNull::new(accepted) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let ring = match unsafe { checked_ring(ring) } {
        Ok(ring) => ring,
        Err(error) => return error,
    };
    unsafe {
        *accepted.as_ptr() = ring.ring.producer_push_sample(sample);
    }
    RESULT_OK
}

/// Publish a producer block and report the chronological prefix accepted.
extern "C" fn ring_producer_push(
    ring: *mut Rpcr3Ring,
    input: *const f32,
    samples: u64,
    accepted: *mut u64,
) -> c_int {
    let Some(accepted) = NonNull::new(accepted) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let ring = match unsafe { checked_ring(ring) } {
        Ok(ring) => ring,
        Err(error) => return error,
    };
    if samples > ring.ring.max_producer_samples() as u64 {
        return RESULT_INVALID_ARGUMENT;
    }
    let input = match unsafe { checked_input(input, samples) } {
        Ok(input) => input,
        Err(error) => return error,
    };
    unsafe {
        *accepted.as_ptr() = ring.ring.producer_push(input);
    }
    RESULT_OK
}

/// Publish a counted gap with the same bounded prefix admission as PCM.
extern "C" fn ring_producer_gap(ring: *mut Rpcr3Ring, samples: u64, accepted: *mut u64) -> c_int {
    let Some(accepted) = NonNull::new(accepted) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let ring = match unsafe { checked_ring(ring) } {
        Ok(ring) => ring,
        Err(error) => return error,
    };
    if samples > ring.ring.max_producer_samples() as u64 {
        return RESULT_INVALID_ARGUMENT;
    }
    unsafe { *accepted.as_ptr() = ring.ring.producer_gap(samples) };
    RESULT_OK
}

/// Borrow a bounded metadata array without touching endpoint state on invalid arguments.
unsafe fn checked_spans<'a>(
    spans: *const mute::Span,
    count: u32,
) -> Result<&'a [mute::Span], c_int> {
    if count as usize > mute::MAX_SPANS {
        return Err(RESULT_INVALID_ARGUMENT);
    }
    if count == 0 {
        return Ok(&[]);
    }
    if spans.is_null() {
        return Err(RESULT_INVALID_ARGUMENT);
    }
    Ok(unsafe { core::slice::from_raw_parts(spans, count as usize) })
}

/// Publish source spans before the corresponding accepted PCM becomes visible.
extern "C" fn ring_producer_push_tagged(
    ring: *mut Rpcr3Ring,
    input: *const f32,
    samples: u64,
    generation: u64,
    source_start: u64,
    spans: *const mute::Span,
    count: u32,
    accepted: *mut u64,
) -> c_int {
    let Some(accepted) = NonNull::new(accepted) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let Ok(handle) = (unsafe { checked_ring(ring) }) else {
        return RESULT_INVALID_ARGUMENT;
    };
    if samples > handle.ring.max_producer_samples() as u64 {
        return RESULT_INVALID_ARGUMENT;
    }
    let Ok(input) = (unsafe { checked_input(input, samples) }) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let Ok(spans) = (unsafe { checked_spans(spans, count) }) else {
        return RESULT_INVALID_ARGUMENT;
    };
    match handle
        .ring
        .producer_push_tagged(input, generation, source_start, spans)
    {
        Ok(count) => {
            unsafe {
                *accepted.as_ptr() = count;
            }
            RESULT_OK
        }
        Err(()) => RESULT_INVALID_ARGUMENT,
    }
}

/// Retrospective interval-only update, with an explicit accepted interval-prefix count.
extern "C" fn ring_producer_mute(
    ring: *mut Rpcr3Ring,
    generation: u64,
    spans: *const mute::Span,
    count: u32,
    accepted: *mut u32,
) -> c_int {
    let Some(accepted) = NonNull::new(accepted) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let Ok(handle) = (unsafe { checked_ring(ring) }) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let Ok(spans) = (unsafe { checked_spans(spans, count) }) else {
        return RESULT_INVALID_ARGUMENT;
    };
    match handle.ring.producer_mute(generation, spans) {
        Ok(count) => {
            unsafe {
                *accepted.as_ptr() = count as u32;
            }
            RESULT_OK
        }
        Err(()) => RESULT_INVALID_ARGUMENT,
    }
}

/// Render one output sample and report whether it came from converted source PCM.
extern "C" fn ring_consumer_render_sample(
    ring: *mut Rpcr3Ring,
    sample: *mut f32,
    real: *mut bool,
) -> c_int {
    let Some(sample) = NonNull::new(sample) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let Some(real) = NonNull::new(real) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let ring = match unsafe { checked_ring(ring) } {
        Ok(ring) => ring,
        Err(error) => return error,
    };
    let (rendered, is_real, adapter_error) = ring.ring.consumer_render_sample();
    unsafe {
        *sample.as_ptr() = rendered;
        *real.as_ptr() = is_real;
    }
    if adapter_error {
        RESULT_ADAPTER_ERROR
    } else {
        RESULT_OK
    }
}

/// Validate the sized result before consuming exactly one shared-path output sample.
extern "C" fn ring_consumer_render_sample_timed(
    ring: *mut Rpcr3Ring,
    sample: *mut f32,
    timing: *mut ring::SampleTiming,
) -> c_int {
    let (Some(sample), Some(timing), Ok(handle)) =
        (NonNull::new(sample), NonNull::new(timing), unsafe {
            checked_ring(ring)
        })
    else {
        return RESULT_INVALID_ARGUMENT;
    };
    if unsafe { ptr::addr_of!((*timing.as_ptr()).struct_size).read() }
        < size_of::<ring::SampleTiming>() as u32
    {
        return RESULT_INVALID_ARGUMENT;
    }
    let (pcm, metadata, failed) = handle.ring.consumer_render_sample_timed();
    unsafe {
        sample.as_ptr().write(pcm);
        timing.as_ptr().write(metadata);
    }
    if failed {
        RESULT_ADAPTER_ERROR
    } else {
        RESULT_OK
    }
}

/// Render a variable-size output block without a fixed callback-duration assumption.
extern "C" fn ring_consumer_render(
    ring: *mut Rpcr3Ring,
    output: *mut f32,
    samples: u64,
    real_samples: *mut u64,
) -> c_int {
    render_block(ring, output, samples, real_samples, Ring::consumer_render)
}

/// Write only the contiguous real prefix, stopping at the first miss or adapter fault.
extern "C" fn ring_consumer_render_prefix(
    ring: *mut Rpcr3Ring,
    output: *mut f32,
    samples: u64,
    real_samples: *mut u64,
) -> c_int {
    render_block(
        ring,
        output,
        samples,
        real_samples,
        Ring::consumer_render_prefix,
    )
}

/// Validate both bounded render operations before the first consumer step.
fn render_block(
    ring: *mut Rpcr3Ring,
    output: *mut f32,
    samples: u64,
    real_samples: *mut u64,
    render: fn(&Ring, &mut [f32]) -> (u64, bool),
) -> c_int {
    let Some(real_samples) = NonNull::new(real_samples) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let ring = match unsafe { checked_ring(ring) } {
        Ok(ring) => ring,
        Err(error) => return error,
    };
    if samples > ring.ring.max_output_samples() as u64 {
        return RESULT_INVALID_ARGUMENT;
    }
    let output = match unsafe { checked_output(output, samples) } {
        Ok(output) => output,
        Err(error) => return error,
    };
    unsafe {
        let (rendered, adapter_error) = render(&ring.ring, output);
        *real_samples.as_ptr() = rendered;
        if adapter_error {
            return RESULT_ADAPTER_ERROR;
        }
    }
    RESULT_OK
}

/// Discard a completed burst, keeping rendering silent after a reset failure.
extern "C" fn ring_consumer_reset(ring: *mut Rpcr3Ring) -> c_int {
    let ring = match unsafe { checked_ring(ring) } {
        Ok(ring) => ring,
        Err(error) => return error,
    };
    match ring.ring.consumer_reset() {
        Ok(()) => RESULT_OK,
        Err(()) => RESULT_ADAPTER_ERROR,
    }
}

/// Copy a lock-free best-effort diagnostic snapshot.
extern "C" fn ring_observe(ring: *const Rpcr3Ring, observation: *mut CObservation) -> c_int {
    let ring = match unsafe { checked_ring(ring.cast_mut()) } {
        Ok(ring) => ring,
        Err(error) => return error,
    };
    let Some(mut observation) = NonNull::new(observation) else {
        return RESULT_INVALID_ARGUMENT;
    };
    if unsafe { ptr::addr_of!((*observation.as_ptr()).struct_size).read() }
        < size_of::<CObservation>() as u32
    {
        return RESULT_INVALID_ARGUMENT;
    }
    let observation = unsafe { observation.as_mut() };
    let values: Observation = ring.ring.observe();
    *observation = CObservation {
        struct_size: size_of::<CObservation>() as u32,
        abi_version: ABI_VERSION,
        capacity_samples: values.capacity_samples,
        available_samples: values.available_samples,
        reserve_samples: values.reserve_samples,
        filtered_occupancy_samples: values.filtered_occupancy_samples,
        target_samples: values.target_samples,
        ratio_correction_ppm: values.ratio_correction_ppm,
        reserved: 0,
        discarded_samples: values.discarded_samples,
        missing_samples: values.missing_samples,
        consecutive_shortfall_samples: values.consecutive_shortfall_samples,
        shortfall_average_milli: values.shortfall_average_milli,
        adapter_error_count: values.adapter_error_count,
    };
    RESULT_OK
}

/// Report the immutable FIR delay without accessing mutable consumer state.
extern "C" fn ring_output_delay(ring: *const Rpcr3Ring, samples: *mut u64) -> c_int {
    let Ok(handle) = (unsafe { checked_ring(ring.cast_mut()) }) else {
        return RESULT_INVALID_ARGUMENT;
    };
    let Some(samples) = (unsafe { samples.as_mut() }) else {
        return RESULT_INVALID_ARGUMENT;
    };
    *samples = handle.ring.output_delay_samples();
    RESULT_OK
}

/// Publish a finite prefix without changing the output token on failure.
extern "C" fn ring_producer_finish(ring: *mut Rpcr3Ring, token: *mut u64) -> c_int {
    let (Ok(handle), Some(token)) = (unsafe { checked_ring(ring) }, unsafe { token.as_mut() })
    else {
        return RESULT_INVALID_ARGUMENT;
    };
    match handle.ring.producer_finish() {
        Ok(value) => {
            *token = value;
            RESULT_OK
        }
        Err(()) => RESULT_INVALID_ARGUMENT,
    }
}

/// Acquire exact completion, distinguishing intentional reset and adapter failure.
extern "C" fn ring_finish_status(ring: *const Rpcr3Ring, token: u64, status: *mut u32) -> c_int {
    let (Ok(handle), Some(status)) = (unsafe { checked_ring(ring.cast_mut()) }, unsafe {
        status.as_mut()
    }) else {
        return RESULT_INVALID_ARGUMENT;
    };
    match handle.ring.finish_status(token) {
        Ok(value) => {
            *status = value as u32;
            RESULT_OK
        }
        Err(()) => RESULT_INVALID_ARGUMENT,
    }
}

/// The process-lifetime ABI descriptor, including compatible tail extensions.
static DESCRIPTOR: Descriptor = Descriptor {
    struct_size: size_of::<Descriptor>() as u32,
    abi_version: ABI_VERSION,
    capability_name: CAPABILITY_NAME.as_ptr().cast::<c_char>(),
    ring_create,
    ring_destroy,
    ring_producer_push_sample,
    ring_producer_push,
    ring_consumer_render_sample,
    ring_consumer_render,
    ring_consumer_reset,
    ring_observe,
    ring_output_delay,
    ring_producer_gap,
    ring_producer_push_tagged,
    ring_producer_mute,
    ring_producer_finish,
    ring_finish_status,
    ring_consumer_render_sample_timed,
    ring_consumer_render_prefix,
};

/// Return the immutable ABI-major-3 descriptor for the Rust ring.
#[unsafe(no_mangle)]
pub extern "C" fn rpcr3_descriptor() -> *const Descriptor {
    &DESCRIPTOR
}

#[cfg(test)]
mod tests;
