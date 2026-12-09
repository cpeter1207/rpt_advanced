//! Single, opt-in handoff of an authorized shutdown request to the native supervisor.

use rpt_advanced_core::command_language::ServiceAction;
use std::sync::atomic::{AtomicU8, Ordering};

const DISABLED: u8 = 0;
const READY: u8 = 1;
const RESTART: u8 = 2;
const REBOOT: u8 = 3;
const HANDED_OFF: u8 = 4;

struct Requests(AtomicU8);

impl Requests {
    const fn new() -> Self {
        Self(AtomicU8::new(DISABLED))
    }

    fn request(&self, action: ServiceAction) -> bool {
        let next = match action {
            ServiceAction::RestartController => RESTART,
            ServiceAction::RebootSystem => REBOOT,
        };
        self.0
            .compare_exchange(READY, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn take(&self) -> u32 {
        match self
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| match state {
                DISABLED => Some(READY),
                RESTART | REBOOT => Some(HANDED_OFF),
                _ => None,
            }) {
            Ok(RESTART) => 1,
            Ok(REBOOT) => 2,
            _ => 0,
        }
    }
}

static REQUESTS: Requests = Requests::new();

pub(crate) fn request(action: ServiceAction) -> bool {
    REQUESTS.request(action)
}

/// Enable and poll the host-supervised shutdown capability once per foreground process.
#[unsafe(no_mangle)]
pub extern "C" fn rptadv_product_take_service_request_v1() -> u32 {
    REQUESTS.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_handoff_requires_supervisor_and_delivers_one_exact_request() {
        for (action, code) in [
            (ServiceAction::RestartController, 1),
            (ServiceAction::RebootSystem, 2),
        ] {
            let requests = Requests::new();
            assert!(!requests.request(action));
            assert_eq!(requests.take(), 0);
            assert_eq!(requests.take(), 0);
            assert!(requests.request(action));
            assert!(!requests.request(action));
            assert_eq!(requests.take(), code);
            assert_eq!(requests.take(), 0);
            assert!(!requests.request(action));
        }
    }
}
