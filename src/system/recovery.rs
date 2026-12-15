//! Restore admission on a separate, root-only station channel.
//! An uncertain attempt is reconciled by its original receipt, even after restart.
use super::{JOB_ROOT, Result, UNAVAILABLE, UNKNOWN, during_start, load, path, probe, save};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Desired {
    boot: Uuid,
    revision: Uuid,
    pending: bool,
    etag: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    boot: Uuid,
    request: Uuid,
    revision: Uuid,
    etag: String,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Reply {
    State { state: String },
    Fault { error: String },
}

fn call<T: DeserializeOwned>(body: Value) -> Result<T> {
    probe::request(
        "run/rpt-advanced/station-recovery.sock",
        body.to_string().as_bytes(),
    )
    .map_err(|_| UNAVAILABLE)
}

/// Only the station's canonical quoted SHA-256 may be sent as a precondition.
fn strong(tag: &str) -> bool {
    matches!(tag.as_bytes(), [b'"', hex @ .., b'"'] if hex.len() == 64
        && hex.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Restore revisions are immutable and unique. Retain only the last attempt
/// under the same exclusive job lease as the durable restore intent.
pub(super) fn activate(revision: Uuid) -> Result<()> {
    let file = path(JOB_ROOT).join("station-recovery.json");
    let saved = if file.try_exists().map_err(|_| UNKNOWN)? {
        serde_json::from_value::<Attempt>(load(&file).map_err(|_| UNKNOWN)?)
            .map(Some)
            .map_err(|_| UNKNOWN)?
    } else {
        None
    };
    let desired: Desired =
        during_start(&mut || call(json!({"op":"desired"}))).map_err(|_| UNKNOWN)?;
    if desired.revision != revision {
        return Err("revision_conflict");
    }
    if !desired.pending {
        return Ok(());
    }
    if desired.boot.is_nil() || !strong(&desired.etag) {
        return Err(UNKNOWN);
    }
    let saved = saved.filter(|record| record.revision == revision);
    let mut submit = saved.is_none();
    let attempt = match saved {
        Some(record) => record,
        None => {
            let record = Attempt {
                boot: desired.boot,
                request: Uuid::new_v4(),
                revision,
                etag: desired.etag.clone(),
            };
            save(&file, &json!(record))?;
            record
        }
    };
    let completed = during_start(&mut || {
        let message = if submit {
            submit = false;
            json!({"op":"apply","boot":attempt.boot,"request":attempt.request,
                   "revision":revision,"etag":attempt.etag})
        } else {
            json!({"op":"receipt","boot":attempt.boot,"request":attempt.request})
        };
        match call(message)? {
            Reply::State { state } if state == "completed" => Ok(Ok(())),
            Reply::State { state } if state == "rejected" => Ok(Err("activation_failed")),
            Reply::State { state } if state == "submitted" => Err(UNAVAILABLE),
            Reply::Fault { error } if error == "busy" => Err(UNAVAILABLE),
            Reply::Fault { error } if error == "missing" => {
                submit = attempt.boot == desired.boot && attempt.etag == desired.etag;
                Err(UNAVAILABLE)
            }
            _ => Ok(Err(UNKNOWN)),
        }
    });
    completed.unwrap_or(Err(UNKNOWN))
}
