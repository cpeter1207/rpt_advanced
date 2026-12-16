//! HAL links and transport responses for a station-selected, immutable status view.
use super::{Response, Route, StatusCode, Target, Value, href, json, links};
use rptadv_peer_support::https::{StatusPage, StatusRead};

/// Public snapshot resource relative to the configured API mount.
pub const SNAPSHOT: &str = "/status/snapshot/";
/// Public WebSocket resource relative to the configured API mount.
pub const STREAM: &str = "/status/stream/";

/// Append only a normalized query from the station selector.
pub fn scoped(path: &str, query: &str) -> String {
    if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{query}")
    }
}

/// Both the initial WebSocket cut and the HTTP continuation use the same document.
pub fn document(mount: &str, page: StatusPage, stream: bool) -> Value {
    let index = page.index;
    let complete = page.complete;
    let continuation = |index: usize| {
        // Normalized queries always include the site or at least one port.
        scoped(
            SNAPSHOT,
            &format!("{}&cursor={}&page={index}", page.selector, page.id),
        )
    };
    let snapshot = scoped(SNAPSHOT, &page.selector);
    let target = if index == 0 || stream {
        snapshot.clone()
    } else {
        continuation(index)
    };
    let mut links = links(mount, &target, "status-snapshot");
    links["canonical"] = href(mount, &snapshot);
    links["rpt:status-stream"] = href(mount, &scoped(STREAM, &page.selector));
    links["rpt:status"] = href(mount, "/status/");
    if page.selection["site"] == true {
        links["rpt:ports"] = href(mount, "/status/ports/");
    }
    if !stream && !complete {
        links["next"] = href(mount, &continuation(index + 1));
    }
    let mut body = json!({
        "_links":links,
        "snapshot_id":page.id.to_string(),
        "boot_id":page.boot.to_string(),
        "active_revision":page.active_revision,
        "observed_at":page.utc,
        "monotonic_ms":page.monotonic_ms.to_string(),
        "state_cursor":page.cursor.to_string(),
        "selection":page.selection,
        "page_index":index,
        "complete":complete,
    });
    body["status"] = page.status;
    body
}

/// Status is live data and does not carry a configuration ETag.
pub fn response(
    mount: &str,
    route: &Route,
    read: StatusRead,
) -> Result<Response<Vec<u8>>, StatusCode> {
    let (status, body) = match (route.target, read) {
        (Target::StatusSnapshot, StatusRead::Page(page)) => {
            (StatusCode::OK, document(mount, *page, false))
        }
        (Target::StatusSnapshot, StatusRead::Expired(selector)) => {
            let fresh = scoped(SNAPSHOT, &selector);
            let mut links = links(mount, &fresh, &route.profile);
            links["rpt:status-snapshot"] = href(mount, &fresh);
            (
                StatusCode::GONE,
                json!({"error":"expired_snapshot","_links":links}),
            )
        }
        (Target::StatusStream, StatusRead::Upgrade(selector)) => {
            let target = scoped(STREAM, &selector);
            let mut links = links(mount, &target, &route.profile);
            links["rpt:status-snapshot"] = href(mount, &scoped(SNAPSHOT, &selector));
            (
                StatusCode::UPGRADE_REQUIRED,
                json!({"error":"upgrade_required","_links":links}),
            )
        }
        _ => return Err(StatusCode::BAD_GATEWAY),
    };
    let mut reply = super::response(status, body, Some(route), "application/hal+json");
    if status == StatusCode::UPGRADE_REQUIRED {
        reply
            .headers_mut()
            .insert("upgrade", "websocket".parse().expect("upgrade token"));
    }
    Ok(reply)
}
