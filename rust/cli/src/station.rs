//! Synchronous service reload over the station's private, credential-checked socket.
use crate::{Result, http::Reply, operation};
use rptadv_station_ipc::{Channel, service_uid};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use tokio::{net::UnixStream, runtime::Builder, time::timeout};
use uuid::Uuid;

/// Bind each connection to the systemd main process before sending any request.
async fn exchange(socket: &Path, pid: i32, message: &Value) -> std::io::Result<Value> {
    let stream = UnixStream::connect(socket).await?;
    let mut peer = Channel::<1024>::connect(stream, service_uid(), Some(pid)).await?;
    peer.send(message).await?;
    peer.receive().await
}

/// Reuse the HAL completion rules without disclosing any unrecognized response fields.
fn receipt(state: Value) -> Result<Reply> {
    let name = state["state"]
        .as_str()
        .ok_or("station reload unavailable")?;
    Ok(Reply {
        body: json!({"receipt":{"state":name}}),
        etag: None,
        body_bytes: 0,
    })
}

/// A lost reply may hide a committed reload. Never retransmit the mutation.
pub(super) fn reload(socket: &Path, main_pid: Option<&str>) -> Result<()> {
    let pid = main_pid.ok_or("station reload requires MAINPID")?.parse()?;
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let call = |request: &Value| -> Result<Value> {
        Ok(runtime.block_on(async {
            timeout(Duration::from_secs(2), exchange(socket, pid, request)).await
        })??)
    };
    let identity = call(&json!({"op":"boot"}))?;
    let boot = identity["boot"]
        .as_str()
        .ok_or("station reload unavailable")?;
    let boot = Uuid::parse_str(boot)?;
    let request = operation::request_id(None)?;
    eprintln!("Station reload receipt: {boot}/{request}");
    let mut message = json!({"op":"reload","boot":boot.to_string(),"request":request.to_string()});
    let outcome = call(&message);
    message["op"] = json!("receipt");
    let read = || {
        let reply = call(&message)?;
        if reply == json!({"error":"busy"}) {
            return receipt(json!({"state":"submitted"}));
        }
        receipt(reply)
    };
    let first = match outcome {
        Ok(reply) => receipt(reply)?,
        Err(_) => read()?,
    };
    let reply = operation::wait_until(first, Instant::now() + Duration::from_secs(30), || {
        std::thread::sleep(Duration::from_millis(150));
        read()
    })?;
    println!("{}", reply.body);
    Ok(())
}

#[cfg(test)]
mod tests;
