use super::product::{
    configuration_private::Credentials,
    management::{
        Adoption, AdoptionOutcome, Diagnostic, Effect, Fault, Observed, OperationOwner,
        PreparedConfiguration, Runtime,
    },
};
use rpt_advanced_core::{
    command_language::{Invocation, PreparedAction},
    config::resources::candidate::ResourceId,
};
pub(super) struct ReadOnlyHost;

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
