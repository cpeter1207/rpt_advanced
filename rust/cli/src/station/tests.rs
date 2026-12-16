//! Exercise the real framed client. A lost response must only trigger a receipt read.
use super::*;
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
};

fn receive(peer: &mut UnixStream) -> Value {
    let mut len = [0; 4];
    peer.read_exact(&mut len).unwrap();
    let mut body = vec![0; u32::from_be_bytes(len) as usize];
    peer.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn send(peer: &mut UnixStream, body: &Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    peer.write_all(&(bytes.len() as u32).to_be_bytes()).unwrap();
    peer.write_all(&bytes).unwrap();
}

#[test]
fn station_reload_reconciles_one_exact_receipt_without_resubmitting() {
    let boot = operation::request_id(None).unwrap().to_string();
    for (responses, success) in [
        (vec![], false),
        (vec![json!({"state":"completed"})], true),
        (
            vec![
                Value::Null,
                json!({"error":"busy"}),
                json!({"state":"completed"}),
            ],
            true,
        ),
        (vec![Value::Null, json!({"error":"missing"})], false),
        (vec![json!({"state":"rejected"})], false),
        (vec![json!({"error":"busy"})], false),
        (vec![json!({"state":"indeterminate"})], false),
    ] {
        let socket = std::env::temp_dir().join(operation::request_id(None).unwrap().to_string());
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::scope(|scope| {
            let worker =
                scope.spawn(|| reload(&socket, Some(&std::process::id().to_string())).is_ok());
            let mut request = None;
            let identity = if responses.is_empty() {
                json!({"boot":"invalid"})
            } else {
                json!({"boot":boot})
            };
            for (step, reply) in std::iter::once(identity).chain(responses).enumerate() {
                let (mut peer, _) = listener.accept().unwrap();
                assert_eq!(receive(&mut peer), json!({"versions":[1]}));
                send(&mut peer, &json!({"version":1}));
                let message = receive(&mut peer);
                match step {
                    0 => assert_eq!(message, json!({"op":"boot"})),
                    1 => {
                        let id = Uuid::parse_str(message["request"].as_str().unwrap())
                            .unwrap()
                            .to_string();
                        assert_eq!(message, json!({"op":"reload","request":id,"boot":boot}));
                        request = Some(id);
                    }
                    _ => assert_eq!(
                        message,
                        json!({"op":"receipt","request":request,"boot":boot})
                    ),
                }
                if !reply.is_null() {
                    send(&mut peer, &reply);
                }
            }
            drop(listener);
            assert_eq!(worker.join().unwrap(), success);
        });
        fs::remove_file(socket).unwrap();
    }
}
