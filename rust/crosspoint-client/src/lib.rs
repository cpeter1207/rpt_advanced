//! Safe ownership of the released crosspoint provider's native plans.

#![deny(warnings, missing_docs)]
use std::{ffi::c_void, ptr::NonNull};

/// The provider rejected a plan or render.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Invalid;

/// Opaque reference to the installed provider for disjoint mix-minus planes.
#[derive(Clone, Copy)]
pub struct Provider(&'static Api);

#[repr(C)]
struct Source {
    samples: *const f32,
    frames: usize,
    signals: u8,
}

#[repr(C)]
struct Api {
    size: usize,
    prepare: unsafe extern "C" fn(usize, *const usize, usize, *const usize, usize) -> *mut c_void,
    render: unsafe extern "C" fn(
        *const c_void,
        usize,
        *const Source,
        usize,
        *mut f32,
        usize,
        *mut u8,
        *mut u8,
    ) -> i32,
    drop_plan: unsafe extern "C" fn(*mut c_void),
    mix_minus: unsafe extern "C" fn(*const f32, *const f32, *mut f32, usize) -> i32,
}

impl Api {
    /// Inspect the ABI prefix before borrowing any function pointer.
    ///
    /// # Safety
    /// A non-null pointer must address a readable size word. A size at least
    /// as large as v1 must denote a complete, immutable, static v1 descriptor.
    unsafe fn checked(api: *const Self) -> Result<&'static Self, Invalid> {
        if api.is_null() || unsafe { std::ptr::addr_of!((*api).size).read() } < size_of::<Self>() {
            return Err(Invalid);
        }
        Ok(unsafe { &*api })
    }
}

unsafe extern "C" {
    fn rptadv_audio_crosspoint_v1() -> *const Api;
}

/// An owned prepared route and its preallocated render inputs.
pub struct PeerSum {
    api: &'static Api,
    plan: NonNull<c_void>,
    inputs: Vec<Source>,
}

// The provider plan is immutable. Only an exclusive render borrows source
// pointers, which are cleared after the call and never retained by the provider.
unsafe impl Send for PeerSum {}

impl PeerSum {
    /// Borrow the same immutable provider for the dispatcher.
    pub fn api(&self) -> Provider {
        Provider(self.api)
    }

    /// Prepare ordered peer routes before entering the callback.
    pub fn prepare(peers: usize) -> Result<Self, Invalid> {
        // SAFETY: the installed provider returns a static, size-prefixed v1 table.
        let api = unsafe { Api::checked(rptadv_audio_crosspoint_v1()) }?;
        let routes: Vec<_> = (0..peers).collect();
        let offsets = [0, peers];
        let plan = unsafe {
            (api.prepare)(
                peers,
                offsets.as_ptr(),
                offsets.len(),
                routes.as_ptr(),
                routes.len(),
            )
        };
        Ok(Self {
            api,
            plan: NonNull::new(plan).ok_or(Invalid)?,
            inputs: Vec::with_capacity(peers),
        })
    }

    /// Forward the current already policy-approved transmit demand. This
    /// isolated signal route never infers a key from PCM or raw input levels.
    pub fn transmit_key(&self, requested: bool) -> Result<bool, Invalid> {
        self.route_signals(if requested { 8 } else { 0 })
            .map(|(_, ptt)| ptt)
    }

    /// Route one current signal-only row, returning status levels and key demand.
    pub fn route_signals(&self, signals: u8) -> Result<(u8, bool), Invalid> {
        let source = Source {
            samples: std::ptr::null(),
            frames: 0,
            signals,
        };
        let mut levels = 0;
        let mut ptt = 0;
        // Critically, the provider uses only this immutable prepared route and
        // the current stack row; it cannot retain a prior block's key demand.
        let status = unsafe {
            (self.api.render)(
                self.plan.as_ptr(),
                0,
                &source,
                1,
                std::ptr::null_mut(),
                0,
                &mut levels,
                &mut ptt,
            )
        };
        match (status, ptt) {
            (0, 0) => Ok((levels, false)),
            (0, 1) => Ok((levels, true)),
            _ => Err(Invalid),
        }
    }
    /// Render first, then suppress the selected output samples.
    pub fn render_masked<'a>(
        &mut self,
        eligible: impl ExactSizeIterator<Item = Option<&'a [f32]>>,
        suppressed: impl ExactSizeIterator<Item = bool>,
        output: &mut [f32],
    ) -> Result<(), Invalid> {
        if suppressed.len() != output.len() {
            output.fill(0.0);
            return Err(Invalid);
        }
        self.render(eligible, output)?;
        for (sample, masked) in output.iter_mut().zip(suppressed) {
            if masked {
                *sample = 0.0;
            }
        }
        Ok(())
    }
    /// Render only the current eligible source rows.
    pub fn render<'a>(
        &mut self,
        eligible: impl ExactSizeIterator<Item = Option<&'a [f32]>>,
        output: &mut [f32],
    ) -> Result<(), Invalid> {
        // A caller can catch a panic from its iterator after some rows were borrowed.
        self.inputs.clear();
        if eligible.len() > self.inputs.capacity() {
            output.fill(0.0);
            return Err(Invalid);
        }
        self.inputs.extend(eligible.map(|input| Source {
            samples: input.map_or(std::ptr::null(), <[f32]>::as_ptr),
            frames: input.map_or(0, <[f32]>::len),
            signals: 0,
        }));
        // All source storage lives through this call; no signal/PTT wiring in
        // this slice. Existing controller policy owns transmitter keying.
        let status = unsafe {
            (self.api.render)(
                self.plan.as_ptr(),
                0,
                self.inputs.as_ptr(),
                self.inputs.len(),
                output.as_mut_ptr(),
                output.len(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        self.inputs.clear();
        if status == 0 { Ok(()) } else { Err(Invalid) }
    }
}

impl Drop for PeerSum {
    fn drop(&mut self) {
        unsafe { (self.api.drop_plan)(self.plan.as_ptr()) };
    }
}

impl Provider {
    /// Render disjoint program minus exclusion with the same provider.
    pub fn mix_minus(&self, program: &[f32], exclusion: &[f32], output: &mut [f32]) {
        if program.len() != output.len() || exclusion.len() != output.len() {
            output.fill(0.0);
            return;
        }
        // These three borrowed planes are kept disjoint by the dispatcher. The
        // library performs the same subtraction before any policy-owned overlay.
        unsafe {
            (self.0.mix_minus)(
                program.as_ptr(),
                exclusion.as_ptr(),
                output.as_mut_ptr(),
                output.len(),
            );
        }
    }
}

#[cfg(test)]
#[test]
fn render_recovers_after_input_iterator_unwinds() {
    let mut matrix = PeerSum::prepare(2).unwrap();
    let mut output = [-1.0];
    {
        let transient = [0.75];
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            matrix.render(
                (0..2).map(|index| {
                    assert_eq!(index, 0, "abandon a partially populated source vector");
                    Some(transient.as_slice())
                }),
                &mut output,
            )
        }));
        assert!(failed.is_err());
        assert_eq!(matrix.inputs.len(), 1);
    }
    matrix
        .render([None, None].into_iter(), &mut output)
        .unwrap();
    assert_eq!(output, [0.0]);
}

#[cfg(test)]
#[test]
fn incomplete_provider_descriptors_are_rejected_before_borrowing_the_table() {
    let size = size_of::<Api>() - 1;
    // SAFETY: neither an absent table nor this readable short prefix advertises v1.
    unsafe {
        assert!(Api::checked(std::ptr::null()).is_err());
        assert!(Api::checked(std::ptr::from_ref(&size).cast()).is_err());
    }
}

#[cfg(test)]
#[test]
fn mismatched_planes_are_silent_and_leave_the_plan_reusable() {
    let mut matrix = PeerSum::prepare(1).unwrap();
    let mut output = [1.0; 2];
    let row = [0.5; 2];
    let source = Some(row.as_slice());
    assert_eq!(matrix.route_signals(0x10), Err(Invalid));
    assert_eq!(matrix.route_signals(0), Ok((0, false)));
    assert_eq!(
        matrix.render_masked([source].into_iter(), [true].into_iter(), &mut output),
        Err(Invalid)
    );
    assert_eq!(output, [0.0; 2]);
    output.fill(1.0);
    assert_eq!(
        matrix.render([source; 2].into_iter(), &mut output),
        Err(Invalid)
    );
    assert_eq!(output, [0.0; 2]);
    for (program, excluded) in [(&row[..1], &row[..]), (&row[..], &row[..1])] {
        output.fill(1.0);
        matrix.api().mix_minus(program, excluded, &mut output);
        assert_eq!(output, [0.0; 2]);
    }
    matrix.render([source].into_iter(), &mut output).unwrap();
    assert_eq!(output, row);
}
