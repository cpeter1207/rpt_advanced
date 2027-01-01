//! Single route table for discovery, method checks and OpenAPI paths.
use super::*;
use utoipa::OpenApi;

const ROUTES: &[(&str, &str, &str)] = &[
    ("", "root", ""),
    ("health/", "health", ""),
    ("openapi.json", "describedby", ""),
    ("clock/", "clock", ""),
    ("services/", "services", ""),
    ("network/", "network", "Network"),
    ("logs/", "logs", ""),
    ("packages/", "packages", ""),
    ("packages/{package_id}/", "package", ""),
    ("backups/", "backups", ""),
    ("backups/{backup_id}/", "backup", ""),
    ("backup-schedule/", "backup-schedule", "Policy"),
    ("backup-destination/", "backup-destination", "Destination"),
    ("operations/", "operations", ""),
    ("operations/{boot_id}/{request_id}/", "request", "Draft"),
];

pub(super) fn route(path: &str, method: &str) -> Result<&'static str> {
    let (pattern, _, writable) = ROUTES
        .iter()
        .find(|(pattern, _, _)| {
            let mut pieces = path.split('/');
            pattern.split('/').all(|p| {
                pieces.next().is_some_and(|s| {
                    if p.starts_with('{') {
                        !s.is_empty()
                    } else {
                        p == s
                    }
                })
            }) && pieces.next().is_none()
        })
        .ok_or("missing")?;
    if method == "GET" || (!writable.is_empty() && matches!(method, "PUT" | "PATCH")) {
        Ok(pattern)
    } else {
        Err("method")
    }
}

pub(super) fn root() -> Value {
    let mut links = json!({});
    for (path, rel, _) in ROUTES {
        if !path.is_empty() && !path.contains('{') {
            links[format!("rpt:{rel}")] = json!({"href":format!("{ROOT}{path}")});
        }
    }
    json!({"_links":links})
}

#[derive(OpenApi)]
#[openapi(components(schemas(operations::Draft, Policy, Action)))]
struct Resources;

/// Describe exactly the editable projections, keeping credentials out of schemas.
pub(super) fn schema() -> Value {
    let mut doc = json!(Resources::openapi());
    let schemas = &mut doc["components"]["schemas"];
    schemas["Destination"] = json!({"oneOf":([
        ("local",vec![]),("nfs",vec!["server","path"]),("smb",vec!["server","share","profile"]),
        ("onedrive",vec!["profile"]),("dropbox",vec!["profile"]),("google_drive",vec!["profile"])
    ].into_iter().map(|(kind,fields)|{
        let mut props=json!({"kind":{"const":kind}});
        for name in &fields {props[name]=json!({"type":"string"});}
        if fields==["profile"] {props["path"]=json!({"type":"string"});}
        json!({"type":"object","required":([vec!["kind"],fields].concat()),"properties":props,"additionalProperties":false})
    }).collect::<Vec<_>>())});
    schemas["Network"] = json!({"type":"object","required":["action"],"properties":{"action":{"enum":["configure","connect","join","forget"]}}});
    for (path, rel, edit) in ROUTES {
        let mut methods = json!({});
        for method in ["get", "put", "patch"] {
            if method != "get" && edit.is_empty() {
                continue;
            }
            let mut params=path.split('/').filter_map(|p|p.strip_prefix('{')?.strip_suffix('}')).map(|key|
                json!({"name":key,"in":"path","required":true,"schema":{"type":"string"}})).collect::<Vec<_>>();
            let mut operation = json!({"operationId":format!("{method}-{rel}"),
                "responses":{"200":{"description":"Current representation"},"default":{"description":"Structured error"}}});
            if *path == "network/" {
                if method == "patch" {
                    continue;
                }
                params.push(json!({"name":"scan","in":"query","schema":{"type":"boolean"}}));
            }
            if *path == "logs/" {
                params.push(json!({"name":"path","in":"query","schema":{"type":"string"}}));
                params.push(json!({"name":"at","in":"query","schema":{"type":"string"}}));
            }
            if *path == "packages/" {
                params.push(json!({"name":"page","in":"query","schema":{"type":"string"}}));
                params.push(json!({"name":"updates","in":"query","schema":{"type":"boolean"}}));
            }
            if method != "get" {
                let create = method == "put" && *edit == "Draft";
                params.push(json!({"name":"If-Match","in":"header","required":!create,"schema":{"type":"string"}}));
                if create {
                    params
                        .push(json!({"name":"If-None-Match","in":"header","schema":{"const":"*"}}));
                    operation["responses"]["201"] = json!({"description":"Draft created"});
                }
                operation["responses"]["202"] = json!({"description":"Operation admitted"});
                let content = if method == "patch" {
                    json!({"application/json-patch+json":{"schema":{"type":"array","maxItems":64,"items":{"type":"object","required":["op","path"]}}}})
                } else {
                    json!({"application/hal+json":{"schema":{"type":"object","required":["configuration"],"additionalProperties":false,
                        "properties":{"configuration":{"$ref":format!("#/components/schemas/{edit}")}}}}})
                };
                operation["requestBody"] = json!({"required":true,"content":content});
            }
            operation["parameters"] = json!(params);
            methods[method] = operation;
        }
        doc["paths"][format!("{ROOT}{path}")] = methods;
    }
    doc
}

pub(super) fn collection(path: &str, rows: Value, packages: bool) -> Result<Reply> {
    let (collection, key) = if packages {
        ("packages", "package_id")
    } else {
        ("backups", "backup_id")
    };

    let (bare, query) = path.split_once('?').unwrap_or((path, ""));
    let selector = bare.split('/').nth(1).unwrap_or_default();
    let (updates, query) = if packages
        && selector.is_empty()
        && (query == "updates=true" || query.starts_with("updates=true&page="))
    {
        (
            true,
            query.strip_prefix("updates=true&").unwrap_or_default(),
        )
    } else {
        (false, query)
    };
    let mut rows = rows;
    if updates {
        rows.as_array_mut()
            .ok_or("unavailable")?
            .retain(|row| row["eligible"] == true);
    }
    let list = rows.as_array().ok_or("unavailable")?;
    let item = |data: &Value| {
        let mut record = data.clone();
        let name = data[key].as_str().unwrap_or_default();
        record["_links"]["self"] = json!({"href":format!("{ROOT}{collection}/{name}/")});
        record["_links"]["up"] = json!({"href":format!("{ROOT}{collection}/")});
        if !packages || data["eligible"] == true {
            record["_links"][if packages {
                "rpt:upgrade"
            } else {
                "rpt:restore"
            }] = json!({"href":format!("{ROOT}operations/")});
        }
        record
    };
    if !selector.is_empty() {
        if !query.is_empty() {
            return Err("invalid");
        }
        let record = list.iter().find(|v| v[key] == selector).ok_or("missing")?;
        let mut reply = Reply::hal(path, item(record));
        reply.body["_links"]["up"] = json!({"href":format!("{ROOT}{collection}/")});
        return Ok(reply);
    }
    let revision = digest(&rows);
    let start = if query.is_empty() {
        0
    } else {
        let (tag, offset) = query
            .strip_prefix("page=")
            .and_then(|s| s.split_once('.'))
            .ok_or("invalid")?;
        if tag != revision {
            return Err("stale");
        }
        offset
            .parse::<usize>()
            .ok()
            .filter(|i| *i < list.len())
            .ok_or("invalid")?
    };
    let count = if packages { 64 } else { list.len() };
    let entries: Vec<_> = list.iter().skip(start).take(count).map(item).collect();
    let mut reply = Reply::hal(
        path,
        json!({"revision":revision,"_embedded":{"item":entries},
        "_links":{"item":entries.iter().map(|r|&r["_links"]["self"]).collect::<Vec<_>>()}}),
    );
    if start + count < list.len() {
        reply.body["_links"]["next"] = json!({"href":format!("{ROOT}{bare}?{}page={revision}.{}", if updates {"updates=true&"} else {""},start+count)});
    }
    Ok(reply)
}
