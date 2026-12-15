//! Kernel credentials are verified before client or server consumes a message.
use super::*;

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
