//! Authored delay changes run on the negotiated ordinary peer's exclusive owner.
use crossbeam_queue::ArrayQueue;
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};

pub(crate) type Set = unsafe extern "C" fn(*mut c_void, u32, u32, u32) -> i32;

/// Ordered minimum, initial and maximum delay, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delays(u32, u32, u32);

impl Delays {
    /// Accept a tuple already resolved by the product's warning/default policy.
    pub fn new(minimum: u32, initial: u32, maximum: u32) -> Option<Self> {
        (minimum <= initial && initial <= maximum).then_some(Self(minimum, initial, maximum))
    }
    pub(crate) fn tuple(self) -> [u32; 3] {
        [self.0, self.1, self.2]
    }
    pub(crate) unsafe fn apply(self, set: Set, peer: *mut c_void) -> bool {
        unsafe { set(peer, self.0, self.1, self.2) == 0 }
    }
}

/// Result of one immutable request. Retirement also invalidates an outstanding request.
#[derive(Clone)]
pub struct Receipt {
    result: Arc<AtomicU8>,
    live: Arc<AtomicBool>,
}
impl Receipt {
    /// Pending is None; a refusal or retired peer yields Some(false).
    pub fn applied(&self) -> Option<bool> {
        receipt_status(
            || self.live.load(Ordering::Acquire),
            || self.result.load(Ordering::Acquire),
        )
    }
}

fn receipt_status(live: impl FnOnce() -> bool, result: impl FnOnce() -> u8) -> Option<bool> {
    // Acquiring retirement must precede reading its published completion result.
    let live = live();
    match result() {
        1 => Some(true),
        2 => Some(false),
        _ if !live => Some(false),
        _ => None,
    }
}

pub(crate) struct Command {
    delays: Delays,
    result: Arc<AtomicU8>,
}

impl Command {
    pub(crate) fn tuple(&self) -> [u32; 3] {
        self.delays.tuple()
    }
    pub(crate) fn complete(self, ok: bool) {
        self.result.store(if ok { 1 } else { 2 }, Ordering::Release);
    }
}

struct Queue {
    commands: ArrayQueue<Command>,
    live: Arc<AtomicBool>,
    wake: tokio::sync::Notify,
}

/// Management-side handoff for one negotiated peer, with no direct access to native state.
pub struct PlayoutControl(Arc<Queue>);

/// The single native poller or its non-audio gateway supervisor.
pub(crate) struct Receiver(Arc<Queue>);
impl Receiver {
    pub(crate) fn pair() -> (Self, PlayoutControl) {
        let queue = Arc::new(Queue {
            commands: ArrayQueue::new(1),
            live: Arc::new(AtomicBool::new(true)),
            wake: tokio::sync::Notify::new(),
        });
        (Self(queue.clone()), PlayoutControl(queue))
    }
    // A shared listener checks each independent queue once per turn.
    pub(crate) fn poll(&self) -> Option<Command> {
        self.0.commands.pop()
    }
    pub(crate) async fn next(&self) -> Command {
        loop {
            let notified = self.0.wake.notified();
            if let Some(command) = self.poll() {
                return command;
            }
            notified.await;
        }
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        self.0.live.store(false, Ordering::Release);
    }
}

impl PlayoutControl {
    /// Queue a change (or the saved tuple for reverse). Wake the existing attached
    /// executor token, then retain and poll this receipt before aggregate confirmation.
    pub fn request(&mut self, delays: Delays) -> Option<Receipt> {
        if !self.0.live.load(Ordering::Acquire) {
            return None;
        }
        let result = Arc::new(AtomicU8::new(0));
        self.0
            .commands
            .push(Command {
                delays,
                result: Arc::clone(&result),
            })
            .ok()?;
        self.0.wake.notify_one();
        Some(Receipt {
            result,
            live: Arc::clone(&self.0.live),
        })
    }
}

pub(crate) struct Owner {
    control: Receiver,
    set: Set,
}
impl Owner {
    #[cfg(test)]
    pub(crate) fn new(set: Set) -> (Self, PlayoutControl) {
        let (owner, control) = Receiver::pair();
        (
            Self {
                set,
                control: owner,
            },
            control,
        )
    }
    pub(crate) unsafe fn step(&self, peer: *mut c_void) {
        if let Some(command) = self.control.poll() {
            let ok = unsafe { command.delays.apply(self.set, peer) };
            command.complete(ok);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observing_retirement_preserves_an_accepted_receipt() {
        // The sole writer published acceptance before retirement. Model the minimum
        // visibility promised after acquiring retirement, without scheduling threads.
        let retirement_observed = std::cell::Cell::new(false);
        let observe = || {
            receipt_status(
                || {
                    retirement_observed.set(true);
                    false
                },
                || u8::from(retirement_observed.get()),
            )
        };
        let first = observe();
        let second = observe();
        assert_eq!((first, second), (Some(true), Some(true)));
    }

    #[test]
    fn completed_and_abandoned_receipts_remain_terminal() {
        unsafe extern "C" fn accept(_: *mut c_void, _: u32, _: u32, _: u32) -> i32 {
            0
        }
        unsafe extern "C" fn refuse(_: *mut c_void, _: u32, _: u32, _: u32) -> i32 {
            -1
        }

        for (setter, step, expected) in [
            (accept as Set, true, true),
            (refuse as Set, true, false),
            (accept as Set, false, false),
        ] {
            let (owner, mut control) = Owner::new(setter);
            let receipt = control.request(Delays::new(20, 40, 100).unwrap()).unwrap();
            let copy = receipt.clone();
            assert_eq!(receipt.applied(), None);
            if step {
                // Both test setters ignore the opaque peer argument.
                unsafe { owner.step(std::ptr::null_mut()) };
                assert_eq!(copy.applied(), Some(expected));
            }
            drop(owner);
            assert_eq!(receipt.applied(), Some(expected));
            assert_eq!(copy.applied(), Some(expected));
        }
    }

    #[test]
    fn retired_playout_owner_refuses_new_delays() {
        unsafe extern "C" fn accept(_: *mut c_void, _: u32, _: u32, _: u32) -> i32 {
            0
        }

        assert!(Delays::new(41, 40, 100).is_none());
        assert!(Delays::new(20, 101, 100).is_none());
        let delays = Delays::new(20, 40, 100).unwrap();
        let (owner, mut control) = Owner::new(accept);
        let pending = control.request(delays).unwrap();
        drop(owner);
        assert_eq!(pending.applied(), Some(false));
        assert!(control.request(delays).is_none());
    }
}
