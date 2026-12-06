//! A management host can opt out of radio preview and speech model uploads.
#![cfg(target_os = "linux")]

use rpt_advanced_core::{
    command_language::{Invocation, PreparedAction},
    config::resources::candidate::ResourceId,
};
use rptadv_product::{
    configuration_private::Credentials,
    management::{
        Adoption, AdoptionOutcome, Diagnostic, Effect, Fault, Observed, OperationOwner,
        PreparedConfiguration, Runtime,
    },
};
use std::path::Path;

struct ReadOnlyHost;

impl Runtime for ReadOnlyHost {
    type Prepared = ();

    fn permits_save(&self, _: &str) -> bool {
        false
    }

    fn prepare(&self, _: &PreparedConfiguration, _: &str) -> Result<(), Fault> {
        Err(Fault::Unavailable)
    }

    fn prepare_credentials(&self, _: &mut (), _: &Credentials) -> Result<(), Fault> {
        Err(Fault::Unavailable)
    }

    fn adopt(&self, (): ()) -> Adoption {
        Adoption::observed(AdoptionOutcome::RolledBack)
    }

    fn inhibit_uncertain(&self, _: Option<&str>, _: Fault) {}

    fn diagnostic(&self, _: Diagnostic) {}

    fn observed(&self) -> Observed {
        Observed::default()
    }

    fn operation_owner(
        &self,
        _: ResourceId,
        _: &str,
        _: &PreparedAction,
    ) -> Result<OperationOwner, Fault> {
        Err(Fault::Unavailable)
    }

    fn dispatch(&self, _: &str, _: Invocation) -> Effect {
        Effect::Rejected
    }
}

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
    assert_eq!(
        host.verify_speech_model(Path::new("disabled.onnx"), &|| false),
        Err(Fault::Unavailable)
    );
}
