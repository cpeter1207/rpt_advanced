//! Kernel credentials are verified before client or server consumes a message.
use super::*;

#[test]
fn peers_must_be_unique_non_root_local_accounts() {
    let users = "station:x:120:123::/:/bin/false\napi:x:121:123::/:/bin/false\n";
    assert_eq!(lookup_uid(users, "api").unwrap(), 121);
    for account in ["", "root", "station2", "ap", "api:x"] {
        assert!(lookup_uid(users, account).is_err());
    }
    for row in [
        "api:x:0:0::/:/bin/false",
        "api:x:4294967295:1::/:/bin/false",
        "api:x:none:1::/:/bin/false",
        "api:x:",
        "api:x:5:1::/:/bin/false\napi:x:6:1::/:/bin/false",
        "api:x:5:1::/:/bin/false\nother:x:5:2::/:/bin/false",
    ] {
        assert!(lookup_uid(row, "api").is_err(), "{row}");
    }
    assert!(local_service_uid("root").is_err());
}

#[tokio::test]
async fn encoded_frames_enforce_both_bounds_without_sending_a_prefix_on_error() {
    let (sender, receiver) = UnixStream::pair().unwrap();
    let mut tx = Channel::<3>(sender);
    let mut rx = Channel::<3>(receiver);
    for bytes in [b"".as_slice(), b"1234"] {
        assert_eq!(
            tx.send_bytes(bytes).await.unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }
    tx.send_bytes(b"123").await.unwrap();
    assert_eq!(&**rx.receive_bytes().await.unwrap(), b"123");
    drop(tx);
    rx.interrupted().await;
}

#[tokio::test]
async fn station_client_checks_uid_pid_and_confirmed_protocol() {
    let (peer, client) = UnixStream::pair().unwrap();
    let uid = service_uid();
    let pid = client.peer_cred().unwrap().pid().unwrap();
    for (uid, pid) in [(uid ^ 1, None), (uid, Some(pid + 1))] {
        let (_, client) = UnixStream::pair().unwrap();
        assert!(
            matches!(Channel::<1024>::connect(client, uid, pid).await, Err(e) if e.kind() == ErrorKind::PermissionDenied)
        );
    }
    let (server, client) = tokio::join!(
        Channel::<1024>::negotiate(peer, uid),
        Channel::<1024>::connect(client, uid, Some(pid))
    );
    let mut server = server.unwrap();
    let mut client = client.unwrap();
    let socket: &UnixStream = client.as_ref();
    assert_eq!(socket.peer_cred().unwrap().uid(), uid);
    client.send(&json!({"op":"reload"})).await.unwrap();
    let frame = server.receive_bytes().await.unwrap();
    assert_eq!(frame.as_slice(), br#"{"op":"reload"}"#);

    let (peer, client) = UnixStream::pair().unwrap();
    let mut peer = Channel::<1024>(peer);
    let (_, outcome) = tokio::join!(
        async {
            assert_eq!(peer.receive().await.unwrap(), json!({"versions":[1]}));
            peer.send(&json!({"version":2})).await.unwrap();
        },
        Channel::<1024>::connect(client, uid, None)
    );
    assert!(matches!(outcome, Err(error) if error.kind() == ErrorKind::Unsupported));
}

#[tokio::test]
async fn child_marker_distinguishes_clean_typed_refusal_from_terminal_framing() {
    type Pipe = Channel<8192>;
    let (station, worker) = UnixStream::pair().unwrap();
    let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
    let (_pcm, wrong) =
        socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None).unwrap();
    let mut bytes = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillaries = SendAncillaryBuffer::new(&mut bytes);
    let rights = [wrong.as_fd()];
    assert!(ancillaries.push(SendAncillaryMessage::ScmRights(&rights)));
    assert_eq!(
        sendmsg(
            &station,
            &[IoSlice::new(b"T")],
            &mut ancillaries,
            SendFlags::DONTWAIT
        )
        .unwrap(),
        1
    );
    assert!(
        matches!(Pipe::accept_child_stream(&worker,b'T'),Err(e) if e.kind()==ErrorKind::PermissionDenied)
    );
    let mut client = Pipe::offer_child_stream(&station, b'T').unwrap();
    let mut server = Pipe::accept_child_stream(&worker, b'T').unwrap();
    client.send(&json!({"fixture":"fresh"})).await.unwrap();
    assert_eq!(server.receive().await.unwrap(), json!({"fixture":"fresh"}));

    let (station, worker) = UnixStream::pair().unwrap();
    let _wrong_marker = Pipe::offer_child_stream(&station, b'P').unwrap();
    assert!(
        matches!(Pipe::accept_child_stream(&worker,b'T'),Err(e) if e.kind()==ErrorKind::InvalidData)
    );
}

#[tokio::test]
async fn clean_control_close_is_distinct_from_incomplete_and_invalid_frames() {
    let (sender, receiver) = UnixStream::pair().unwrap();
    let mut tx = Channel::<4>(sender);
    let mut rx = Channel::<4>(receiver);
    tx.send_bytes(b"1234").await.unwrap();
    drop(tx);
    assert_eq!(&**rx.receive_frame().await.unwrap().unwrap(), b"1234");
    assert!(rx.receive_frame().await.unwrap().is_none());
    // The legacy API still treats every close as an I/O error.
    assert_eq!(
        rx.receive_bytes().await.unwrap_err().kind(),
        ErrorKind::UnexpectedEof
    );

    let cases: &[(&[u8], ErrorKind)] = &[
        (&[0, 0], ErrorKind::UnexpectedEof),
        (&[0, 0, 0, 2, b'a'], ErrorKind::UnexpectedEof),
        (&[0, 0, 0, 0], ErrorKind::InvalidData),
        (&[0, 0, 0, 5], ErrorKind::InvalidData),
    ];
    for (bytes, expected) in cases {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        let mut rx = Channel::<4>(receiver);
        sender.write_all(bytes).await.unwrap();
        drop(sender);
        assert_eq!(rx.receive_frame().await.unwrap_err().kind(), *expected);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn reset_is_opt_in_and_never_completes_a_partial_frame() {
    for (strict, prefix) in [
        (true, &[][..]),
        (false, &[0, 0][..]),
        (false, &[0, 0, 0, 2, b'a'][..]),
        (false, &[][..]),
    ] {
        let (peer, client) = UnixStream::pair().unwrap();
        let uid = service_uid();
        let (server, client) = tokio::join!(
            Channel::<1024>::negotiate(peer, uid),
            Channel::<1024>::connect(client, uid, None),
        );
        let mut server = server.unwrap();
        let mut client = client.unwrap();
        client.send(&json!({"routes":{}})).await.unwrap();
        server.0.write_all(prefix).await.unwrap();
        // The unread request generates a real reset on Linux.
        drop(server);
        if strict {
            assert_eq!(
                client.receive_frame().await.unwrap_err().kind(),
                ErrorKind::ConnectionReset
            );
        } else if prefix.is_empty() {
            assert!(client.receive_frame_or_reset().await.unwrap().is_none());
        } else {
            assert!(client.receive_frame_or_reset().await.is_err());
        }
    }
}

#[test]
fn child_identity_requires_the_same_account_and_a_known_matching_process() {
    let parent = (100, Some(41));
    child_identity(parent, parent).unwrap();
    for child in [(101, Some(41)), (100, None), (100, Some(42))] {
        let error = child_identity(parent, child).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    }
}

#[tokio::test]
async fn a_reset_followed_by_data_is_not_a_clean_close() {
    let mut unread = b"x".as_slice();
    let err = confirm_reset(&mut unread, ErrorKind::BrokenPipe.into())
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::BrokenPipe);
    assert_eq!(unread, b"x");
    let err = confirm_reset(&mut unread, ErrorKind::ConnectionReset.into())
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::ConnectionReset);
}

#[tokio::test]
async fn child_handoff_requires_one_complete_unix_stream() {
    type Pipe = Channel<8192>;
    let (mut station, worker) = UnixStream::pair().unwrap();
    let (child, _peer) = UnixStream::pair().unwrap();
    let err = send_child_marker(&station, b'T', &child, &mut []).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    let accept = || {
        Pipe::accept_child_stream(&worker, b'T')
            .err()
            .unwrap()
            .kind()
    };
    assert_eq!(accept(), ErrorKind::WouldBlock);

    station.write_all(b"T").await.unwrap();
    assert_eq!(accept(), ErrorKind::InvalidData);
    for count in [2, 8] {
        let mut bytes = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
        let mut control = SendAncillaryBuffer::new(&mut bytes);
        let descriptors = [child.as_fd(); 8];
        let rights = SendAncillaryMessage::ScmRights(&descriptors[..count]);
        assert!(control.push(rights));
        let frame = [IoSlice::new(b"T")];
        sendmsg(&station, &frame, &mut control, SendFlags::NOSIGNAL).unwrap();
        assert_eq!(accept(), ErrorKind::InvalidData);
    }
    let tcp = rustix::net::socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
    let mut bytes = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    send_child_marker(&station, b'T', &tcp, &mut bytes).unwrap();
    assert_eq!(accept(), ErrorKind::PermissionDenied);
    drop(station);
    assert_eq!(accept(), ErrorKind::InvalidData);
}

#[tokio::test]
async fn closed_authenticated_parent_cannot_offer_a_child_stream() {
    type Pipe = Channel<8192>;
    let (station, worker) = UnixStream::pair().unwrap();
    let cred = station.peer_cred().unwrap();
    let (station, worker) = tokio::join!(
        Pipe::connect(station, cred.uid(), cred.pid()),
        Pipe::negotiate(worker, cred.uid())
    );
    let station = station.unwrap();
    drop(worker.unwrap());

    let error = Pipe::offer_child_stream(station.as_ref(), b'T')
        .err()
        .unwrap();
    assert!(matches!(
        error.kind(),
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
    ));
}

#[tokio::test]
async fn native_child_stream_from_another_process_is_refused() {
    use std::io::Read;
    use std::process::Command;
    const CHILD: &str = "RPTADV_STATION_IPC_TEST_CHILD_SOCKET";
    if let Some(path) = std::env::var_os(CHILD) {
        let mut stream = std::os::unix::net::UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        return;
    }

    let path =
        std::env::temp_dir().join(format!("rptadv-child-identity-{}.sock", std::process::id()));
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let mut witness = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::native_child_stream_from_another_process_is_refused",
            "--nocapture",
        ])
        .env(CHILD, &path)
        .spawn()
        .unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), listener.accept()).await;
    std::fs::remove_file(path).unwrap();
    let (foreign, _) = outcome.unwrap().unwrap();
    let (station, worker) = UnixStream::pair().unwrap();
    let expected = worker.peer_cred().unwrap();
    let actual = foreign.peer_cred().unwrap();
    assert_eq!(actual.uid(), expected.uid());
    assert_eq!(actual.pid(), Some(witness.id() as i32));
    assert_ne!(actual.pid(), expected.pid());
    let mut bytes = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    send_child_marker(&station, b'T', &foreign, &mut bytes).unwrap();
    let received = Channel::<8192>::accept_child_stream(&worker, b'T');
    drop(foreign);
    assert!(matches!(received, Err(error) if error.kind() == ErrorKind::PermissionDenied));
    assert!(witness.wait().unwrap().success());
    eprintln!("ACTUAL_NATIVE_STATION_CHILD_CREATOR_REFUSED");
}
