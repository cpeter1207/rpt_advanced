//! One socket worker may wait on a provider. A slow scan releases its caller
//! and leaves a short-lived, single-use reply for the next request.
use super::*;
use std::{
    fs,
    sync::mpsc,
    time::{Duration, SystemTime},
};

const DOWN: &str = "unavailable";

#[cfg(test)]
mod tests;

pub(super) fn read(root: &Path, mut reply: impl FnMut(&Value)) -> Result<()> {
    scan(
        root,
        &mut reply,
        destination::status,
        &mut archive::inventory,
        Duration::from_secs(2),
    )
}

// Both journals are installed by atomic replacement. A completed backup or
// even a switch away and back must make a pending reply obsolete.
fn generation(root: &Path, state: &Value) -> Result<Value> {
    let status = &state["status"];
    if status["pending"] == true || status["active_destination_id"].is_null() {
        return Err(DOWN);
    }
    let version = |name| {
        let path = root.join(name);
        if !path.try_exists().map_err(|_| DOWN)? {
            return Ok(Value::Null);
        }
        let m = fs::metadata(path).map_err(|_| DOWN)?;
        Ok(json!([m.ino(), m.ctime(), m.ctime_nsec()]))
    };
    Ok(json!([
        status["active_destination_id"],
        status["mount_id"],
        version("destination.json")?,
        version("job.json")?
    ]))
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    key: Value,
    checked: SystemTime,
    rows: Value,
}

fn take(cache: &Path, key: &Value, ready: bool) -> Result<Option<Value>> {
    if !cache.try_exists().map_err(|_| DOWN)? {
        return Ok(None);
    }
    let saved = load(cache).and_then(|v| serde_json::from_value::<Snapshot>(v).map_err(|_| DOWN));
    fs::remove_file(cache).map_err(|_| DOWN)?;
    Ok(saved
        .ok()
        .filter(|snapshot| ready && snapshot.key == *key)
        .filter(|snapshot| {
            snapshot
                .checked
                .elapsed()
                .is_ok_and(|age| age < Duration::from_secs(15))
        })
        .map(|snapshot| snapshot.rows))
}

fn scan(
    root: &Path,
    reply: &mut dyn FnMut(&Value),
    status: fn() -> Result<Value>,
    verify: &mut (dyn FnMut() -> Result<Value> + Send),
    wait: Duration,
) -> Result<()> {
    let dir = root.join("inventory");
    fs::create_dir_all(&dir).map_err(|_| DOWN)?;
    let _scan = lock(&dir).map_err(|_| DOWN)?;
    let cache = dir.join("verified.json");
    let before = status()?;
    let key = generation(root, &before)?;
    if let Some(rows) = take(&cache, &key, before["status"]["ready"] == true)? {
        reply(&rows);
        return Ok(());
    }
    std::thread::scope(|scope| {
        let (send, receive) = mpsc::channel();
        scope.spawn(move || {
            let _ = send.send(verify());
        });
        let (rows, delayed) = match receive.recv_timeout(wait) {
            Ok(result) => (result?, false),
            Err(_) => {
                // The API maps a non-array to 503. The socket closes here,
                // but the worker keeps both leases until the scan exits.
                reply(&Value::Null);
                (receive.recv().map_err(|_| DOWN)??, true)
            }
        };
        let after = status()?;
        if after["status"]["ready"] != true || generation(root, &after)? != key {
            return Err(DOWN);
        }
        if delayed {
            save(
                &cache,
                &json!(Snapshot {
                    key,
                    checked: SystemTime::now(),
                    rows
                }),
            )
        } else {
            reply(&rows);
            Ok(())
        }
    })
}
