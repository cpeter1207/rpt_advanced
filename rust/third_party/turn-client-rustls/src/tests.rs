use super::*;
use turn_client_proto::types::TurnCredentials;

mod poll;
mod receive;
mod send;

fn client() -> TurnClientRustls {
    client_for(TransportType::Udp)
}

fn client_for(allocation: TransportType) -> TurnClientRustls {
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
    let mut turn = TurnConfig::new(TurnCredentials::new("fixture", "fixture"));
    turn.set_allocation_transport(allocation);
    TurnClientRustls::allocate(
        "127.0.0.1:51000".parse().unwrap(),
        "127.0.0.1:3478".parse().unwrap(),
        turn,
        ServerName::try_from("localhost").unwrap(),
        Arc::new(config),
    )
}

fn with_trace<T>(case: impl FnOnce() -> T) -> T {
    use std::sync::atomic::{AtomicU64, Ordering};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    #[derive(Default)]
    struct TestTrace(AtomicU64);

    impl Subscriber for TestTrace {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(self.0.fetch_add(1, Ordering::Relaxed) + 1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, _: &Event<'_>) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    tracing::subscriber::with_default(TestTrace::default(), case)
}
