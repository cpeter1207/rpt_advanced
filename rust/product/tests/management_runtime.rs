//! A management host can opt out of radio preview and speech model uploads.
#![cfg(target_os = "linux")]

use rptadv_product as product;
use rptadv_product::management::{Fault, Runtime};

#[path = "support/read_only_runtime.rs"]
mod read_only_runtime;
use read_only_runtime::ReadOnlyHost;

#[test]
fn optional_management_operations_default_to_unavailable() {
    let host = ReadOnlyHost;
    let port = "ef799025-03dd-4540-b13a-dc1bc64e93c5".parse().unwrap();
    assert!(!host.supports_radio_preview());
    assert_eq!(
        host.apply_radio_preview(port, "r1", 1, None),
        Err(Fault::Unavailable)
    );
    assert!(!host.supports_speech_model_uploads());
    let unused = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
    assert_eq!(
        host.verify_speech_model(&unused, &unused, &|| false),
        Err(Fault::Unavailable)
    );
}
