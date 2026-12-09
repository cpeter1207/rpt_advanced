use super::*;

fn prepared(
    from: SocketAddr,
    to: SocketAddr,
) -> TransmitBuild<DelayedMessageOrChannelSend<&'static [u8]>> {
    TransmitBuild::new(
        DelayedMessageOrChannelSend::Data(b"fixture audio".as_slice()),
        TransportType::Tcp,
        from,
        to,
    )
}

#[test]
fn data_socket_completion_is_single_use_and_late_sends_preserve_the_control_socket() {
    with_trace(|| {
        let mut client = client_for(TransportType::Tcp);
        let control = client.local_addr();
        let server = client.remote_addr();
        let data = "127.0.0.1:51001".parse().unwrap();
        let peer = "127.0.0.1:52000".parse().unwrap();
        let tuple = Socket5Tuple {
            transport: TransportType::Tcp,
            from: control,
            to: server,
        };
        client.pending_allocates.push((1, tuple, peer));
        client.attach_pending_socket(tuple, data);
        assert_eq!(client.sockets.len(), 2);
        assert!(client.pending_allocates.is_empty());
        client.attach_pending_socket(tuple, data);
        assert_eq!(client.sockets.len(), 2);

        assert!(client.send_prepared::<&[u8]>(None).unwrap().is_none());
        client.tcp_closed(data, peer, Instant::ZERO);
        assert!(!client.sockets[1].local_closed);
        assert!(matches!(
            client.send_prepared(Some(prepared(data, peer))),
            Err(SendError::NoTcpSocket)
        ));

        let hello = client.sockets[1].take_records();
        assert!(!hello.is_empty());
        assert!(client
            .send_prepared(Some(prepared(data, server)))
            .unwrap()
            .is_none());
        client.tcp_closed(data, server, Instant::ZERO);
        assert!(client.sockets[1].local_closed);
        assert!(matches!(
            client.send_prepared(Some(prepared(data, server))),
            Err(SendError::NoTcpSocket)
        ));
        assert!(!client.sockets[0].local_closed);
    });
}

#[test]
fn plaintext_backpressure_distinguishes_peer_socket_and_control_allocation_failure() {
    with_trace(|| {
        let mut client = client_for(TransportType::Tcp);
        let control = client.local_addr();
        let server = client.remote_addr();
        let data = "127.0.0.1:51001".parse().unwrap();
        let peer = "127.0.0.1:52000".parse().unwrap();
        let tuple = Socket5Tuple {
            transport: TransportType::Tcp,
            from: control,
            to: server,
        };
        client.pending_allocates.push((1, tuple, peer));
        client.attach_pending_socket(tuple, data);
        // Rustls buffers application data while each new TLS socket is handshaking.
        // A one-byte limit makes write_all return WriteZero on the remaining plaintext.
        for socket in &mut client.sockets {
            assert!(!socket.take_records().is_empty());
            socket.tls.set_buffer_limit(Some(1));
        }
        assert!(matches!(
            client.send_prepared(Some(prepared(data, server))),
            Err(SendError::NoTcpSocket)
        ));
        assert!(client.protocol.poll_event().is_none());
        assert!(matches!(
            client.send_prepared(Some(prepared(control, server))),
            Err(SendError::NoAllocation)
        ));
        assert!(matches!(
            client.protocol.poll_event(),
            Some(TurnEvent::AllocationCreateFailed(_))
        ));
    });
}

#[test]
fn retiring_control_socket_rejects_late_success_and_refusal_completions() {
    let mut client = client_for(TransportType::Tcp);
    let control = client.local_addr();
    let server = client.remote_addr();
    let tuple = Socket5Tuple {
        transport: TransportType::Tcp,
        from: control,
        to: server,
    };
    let peer = "127.0.0.1:52000".parse().unwrap();
    let data = "127.0.0.1:51001".parse().unwrap();

    client.tcp_closed(control, server, Instant::ZERO);
    assert!(matches!(
        client.send_to(TransportType::Tcp, peer, b"fixture audio", Instant::ZERO),
        Err(SendError::NoPermission)
    ));
    for local in [None, Some(data)] {
        assert!(matches!(
            TurnClientApi::allocated_tcp_socket(&mut client, 1, tuple, peer, local, Instant::ZERO),
            Err(TcpAllocateError::NoAllocation)
        ));
        let [socket] = client.sockets.as_slice() else {
            panic!("completion added or removed a TLS socket")
        };
        assert_eq!((socket.local_addr, socket.remote_addr), (control, server));
        assert!(socket.local_closed);
        assert!(client.pending_allocates.is_empty());
    }
}
