use super::*;

#[test]
fn queued_allocate_after_socket_retirement_yields_no_transport_write() {
    with_trace(|| {
        let mut client = client();
        // TcpClose removes the final TLS socket independently of the TURN protocol's transmit queue.
        let retired = client.sockets.pop().unwrap();
        assert_eq!(
            (retired.local_addr, retired.remote_addr),
            (client.local_addr(), client.remote_addr())
        );
        assert!(client.poll_transmit(Instant::ZERO).is_none());
        assert!(client.protocol.poll_transmit(Instant::ZERO).is_none());
        assert!(matches!(client.poll(Instant::ZERO), TurnPollRet::Closed));
    });
}

#[test]
fn refused_data_handshake_does_not_repeat_the_allocation_failure_on_poll() {
    with_trace(|| {
        let mut client = client_for(TransportType::Tcp);
        let remote = client.remote_addr();
        let local = "127.0.0.1:51001".parse().unwrap();
        let tuple = Socket5Tuple {
            transport: TransportType::Tcp,
            from: client.local_addr(),
            to: remote,
        };
        client
            .pending_allocates
            .push((1, tuple, "127.0.0.1:52000".parse().unwrap()));
        client.attach_pending_socket(tuple, local);
        assert!(client.poll_transmit(Instant::ZERO).is_some());

        // With no certificate for the requested name, a real TLS server sends its refusal alert.
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::server::ResolvesServerCertUsingSni::new()));
        let mut server = rustls::ServerConnection::new(Arc::new(config)).unwrap();
        let hello = client.sockets[1].take_records();
        assert_eq!(server.read_tls(&mut hello.as_slice()).unwrap(), hello.len());
        assert!(server.process_new_packets().is_err());
        let mut alert = Vec::new();
        assert!(server.write_tls(&mut alert).unwrap() > 0);
        let packet = Transmit::new(alert, TransportType::Tcp, remote, local);
        assert!(matches!(
            client.recv(packet, Instant::ZERO),
            TurnRecvRet::Ignored(_)
        ));
        assert!(matches!(
            client.poll_event(),
            Some(TurnEvent::AllocationCreateFailed(_))
        ));
        assert!(client.poll_event().is_none());
        assert!(matches!(client.poll(Instant::ZERO), TurnPollRet::Closed));
        assert!(client.poll_event().is_none());
    });
}
