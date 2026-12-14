//! Request/profile discovery reuses logical setting definitions without exposing an aggregate resource.
use super::*;
use rpt_advanced_core::management::routes::View;
use std::sync::OnceLock;

fn definitions() -> &'static Value {
    static PARAMETER_INVENTORY: OnceLock<Value> = OnceLock::new();
    PARAMETER_INVENTORY.get_or_init(|| {
        serde_json::from_str::<Value>(include_str!("../../../../repeater-management.schema.json"))
            .expect("validated parameter inventory")["$defs"]
            .clone()
    })
}

fn object(properties: Value) -> Value {
    json!({"type":"object","properties":properties,"additionalProperties":false})
}
fn live_row_schema(target: Target) -> Value {
    let text = json!({"type":"string"});
    let flag = json!({"type":"boolean"});
    if target == Target::Peers {
        let mut peer = object(
            json!({"type":{"enum":["allstarlink","echolink","phone","webrtc"]},
                "node":text,"call_id":text,"muted":flag,"active":flag,
                "media_binding":{"type":"string","format":"uuid"},
                "connection_generation":status_decimal(false),
                "direction":{"enum":["incoming","outgoing"]},
                "mode":{"enum":["transceive","listen","monitor","local-monitor"]},
                "permanent":flag,"group_selected":flag,
                "state":{"enum":["connected","paused","retrying","disconnected"]},
                "quality":{"enum":["valid","stale","unavailable","fault","warming"]},
                "transmit_keyed":{"type":["boolean","null"]},
                "media":{"type":"object"}
            }),
        );
        peer["required"] = json!(["type", "muted", "active"]);
        peer["oneOf"] = json!([
            {"required":["node"]},{"required":["call_id"]},{"required":["media_binding"]}
        ]);
        peer
    } else {
        let optional = json!({"type":["boolean","null"]});
        let mut call = object(
            json!({"call_id":text,"account":{"type":"string","format":"uuid"},
            "generation":{"type":"integer","minimum":1},"direction":{"enum":["incoming","outgoing"]},
            "phase":{"enum":["private","authenticated","attached"]},"attached":flag,"authenticated":flag,
            "muted":optional,"active":optional}),
        );
        call["required"] = json!([
            "call_id",
            "account",
            "generation",
            "direction",
            "phase",
            "attached",
            "muted",
            "active"
        ]);
        call
    }
}

fn status_decimal(nullable: bool) -> Value {
    let types = if nullable {
        json!(["string", "null"])
    } else {
        json!("string")
    };
    json!({"type":types,"pattern":"^[0-9]+$"})
}

fn physical_audio_status() -> Value {
    let level = json!({
        "type":["object","null"], "required":["peak","rms"], "additionalProperties":false,
        "description":"Latest measured block, in linear full-scale units. Zero is silence.",
        "properties":{"peak":{"type":"number","minimum":0},"rms":{"type":"number","minimum":0}}
    });
    let count = status_decimal(true);
    json!({
        "type":["object","null"], "additionalProperties":false,
        "description":"Physical provider snapshot copied on control, at most four times per second. RX and TX expire independently. TX output is the routed stereo radio render before station mute or analog mixing. RX rail counts are per block; device clip counts are cumulative.",
        "properties":{
            "quality":{"enum":["valid","stale"]},
            "monotonic_ms":status_decimal(false),
            "observed_at":{"type":["string","null"],"format":"date-time"},
            "rx_input":level,"rx_output":level,"tx_program":level,"tx_output":level,
            "rx_input_rail_samples":count,"rx_output_rail_samples":count,
            "device_input_clip_sample_count":count,"device_output_clip_sample_count":count
        }
    })
}

fn site_resource_status() -> Value {
    let quality = json!({"enum":["valid","warming","unavailable","stale","fault"]});
    let timestamp = json!({"type":["string","null"],"format":"date-time"});
    let count = json!({"type":["integer","null"],"minimum":0});
    let decimal = status_decimal(true);
    let cpu = object(json!({"percent":{"type":["number","null"],"minimum":0},
        "window_ms":decimal,"quality":quality}));
    let interface = object(json!({"ifindex":count,"rx_bps":decimal,"tx_bps":decimal,
        "window_ms":decimal,"observed_at":timestamp,"quality":quality}));
    object(json!({
        "observed_at":timestamp,"monotonic_ms":status_decimal(false),
        "cpu":object(json!({"online_count":count,"host":cpu,"process":cpu})),
        "memory":object(json!({
            "host":object(json!({"available_bytes":decimal,"total_bytes":decimal,"quality":quality})),
            "process":object(json!({"resident_bytes":decimal,"quality":quality})),
            "service":object(json!({"current_bytes":decimal,"limit_bytes":decimal,"quality":quality,"limit_quality":quality}))
        })),
        "network":object(json!({"quality":quality,"interfaces":{"type":"object","additionalProperties":interface}}))
    }))
}

fn status_media_correlation() -> Value {
    let binding = json!({"type":"string","format":"uuid"});
    let decimal = status_decimal(false);
    let mut anchor = object(json!({
        "binding":binding,"ssrc":{"type":"integer","minimum":0,"maximum":4294967295_u64},
        "epoch":decimal,"source_generation":decimal,
        "source_sample":decimal,"rtp_timestamp":decimal,
        "time_basis":{"enum":["session_monotonic","tai",null]},
        "time_ns":status_decimal(true),"uncertainty_ns":status_decimal(true)
    }));
    anchor["required"] = json!([
        "binding",
        "ssrc",
        "epoch",
        "source_generation",
        "source_sample",
        "rtp_timestamp",
        "time_basis",
        "time_ns",
        "uncertainty_ns"
    ]);
    let mut window = object(json!({
        "first_sample":decimal,"end_sample":decimal,
        "first_rtp_timestamp":decimal,"end_rtp_timestamp":decimal
    }));
    window["required"] = json!([
        "first_sample",
        "end_sample",
        "first_rtp_timestamp",
        "end_rtp_timestamp"
    ]);
    let mut correlation = object(json!({
        "binding":binding,"track":{"const":"audio"},"direction":{"const":"egress"},
        "quality":{"enum":["valid","unavailable"]},
        "anchor":{"oneOf":[anchor,{"type":"null"}]},"window":window
    }));
    correlation["required"] = json!(["binding", "track", "direction", "quality", "anchor"]);
    correlation
}

fn status_meter_schema() -> Value {
    let decimal = status_decimal(false);
    let level = json!({"type":["number","null"]});
    let mut sample = object(json!({"source_generation":decimal,"end_sample":decimal,
        "rate_hz":{"type":"integer","minimum":1}}));
    sample["required"] = json!(["source_generation", "end_sample", "rate_hz"]);
    object(json!({
        "port_id":{"type":"string","format":"uuid"},
        "chain_id":{"type":"string"},"stage_id":{"type":"string"},"signal":{"type":"string"},
        "entity":object(json!({"type":{"enum":["link","call"]},"id":{"type":"string"},"generation":decimal})),
        "graph_generation":decimal,"measurement_epoch":decimal,
        "observed_at":{"type":["string","null"],"format":"date-time"},"monotonic_ms":decimal,
        "audio_position":{"oneOf":[sample,{"type":"null"}]},
        "media_correlation":status_media_correlation(),
        "quality":{"enum":["valid","warming","unavailable","stale","fault"]},
        "signal_state":{"enum":["present","silence","unknown"]},
        "freshness_ms":{"type":"integer","minimum":0},"valid_samples":decimal,
        "clipped_samples":decimal,"dropped_snapshots":decimal,
        "peak_dbfs":level,"rms_dbfs":level,"lufs":level,"peak_hold_dbfs":level,
        "reason":{"type":"string"},"integrated_lufs":level,"true_peak_dbtp":level,
        "processed_blocks":decimal,"bypassed_blocks":decimal,"failed_blocks":decimal
    }))
}

fn status_schema(kind: Kind, port: bool) -> Value {
    let flag = json!({"type":"boolean"});
    let boolean = json!({"type":["boolean","null"]});
    let number = json!({"type":["number","null"]});
    let uint = json!({"type":"integer","minimum":0});
    let receiver = json!({"type":["object","null"],"properties":{"muted":flag,"active":flag},
                          "required":["muted","active"],"additionalProperties":false});
    let mut p = json!({"active_revision":{"type":["string","null"]},"owner_generation":{"type":["integer","null"],"minimum":0}});
    match kind {
        Kind::Metadata | Kind::Radio if port => {
            p["receiver"] = receiver;
            p["transmit_key_requested"] = boolean;
            let seconds = json!({"type":"integer"});
            let mut gap = object(json!({
                "previous_wall_seconds":seconds,
                "current_wall_seconds":seconds
            }));
            gap["required"] = json!(["previous_wall_seconds", "current_wall_seconds"]);
            p["calendar"] = json!({"type":["object","null"],"properties":{
                "previous_wall_seconds":seconds,"current_wall_seconds":seconds,"last_abnormal_gap":gap
            },"required":["current_wall_seconds"],"additionalProperties":false});
            p["last_disconnect"] = json!({"type":["object","null"],"properties":{
                "selected_count":uint,"removed_count":uint,
                "peer_nodes":{"type":"array","items":{"type":"string"},"maxItems":live::DISCONNECT_PEERS_LIMIT}
            },"required":["selected_count","removed_count","peer_nodes"],"additionalProperties":false});
            p["last_dial"] = json!({"type":["object","null"],"properties":{
                "node":{"type":"string"},"attached":flag
            },"required":["node","attached"],"additionalProperties":false});
        }
        Kind::Metadata => p["resources"] = site_resource_status(),
        Kind::RxSignaling if port => p["receiver"] = receiver,
        Kind::TxSignaling if port => p["transmit_key_requested"] = boolean,
        Kind::RxAudio | Kind::TxAudio if port => {
            p["meter"] = json!({"type":["object","null"],"properties":{
                "timestamp_ms":uint,"samples":uint,"peak":number,"rms":number,
                "clipped_samples":uint,"dropped_snapshots":uint},"additionalProperties":false});
        }
        Kind::Allstarlink | Kind::Echolink | Kind::PhonePatch if port => {
            p["registration"] = object(
                json!({"state":{"enum":["unavailable","disabled","dormant","pending",
                "registered","retry","withdrawn","registering","online","retrying","inactive","starting","retiring","failed"]},
                "generation":uint,"registered":flag,"fresh":flag,"available":flag}),
            );
            if kind != Kind::PhonePatch {
                p["registration"]["properties"]["permanent_links_paused"] =
                    json!({"type":"boolean"});
            }
        }
        Kind::Sensor => {
            for name in ["value", "smoothed", "minimum", "maximum"] {
                p[name] = number.clone();
            }
            p["quality"] = json!({"type":"string"});
            for name in ["observed_at_ms", "minimum_at_ms", "maximum_at_ms"] {
                p[name] = json!({"type":["integer","null"]});
            }
        }
        Kind::Input => {
            p["value"] = boolean;
            p["quality"] = json!({"type":"string"});
            p["observed_at_ms"] = json!({"type":["integer","null"]});
        }
        Kind::Alarm => {
            for name in ["active", "acknowledged", "unsafe", "reset_ready"] {
                p[name] = boolean.clone();
            }
        }
        Kind::Output => {
            for name in ["requested_on", "fault", "readback"] {
                p[name] = boolean.clone();
            }
            p["submitted"] = json!({"type":["object","null"],"properties":{"level":number,"observed_at_ms":uint},"additionalProperties":false});
            p["submission_quality"] = json!({"type":"string"});
            p["pulse_deadline_ms"] = json!({"type":["integer","null"]});
        }
        Kind::Fan => {
            p["requested_duty"] = number;
            p["fault"] = flag;
            p["run_on_until_ms"] = json!({"type":["integer","null"]});
        }
        Kind::Event => {
            p["issue"] = json!({"type":["string","null"]});
            let mut boundary = object(json!({
                "nominal_wall_seconds":{"type":"integer"},
                "observed_wall_seconds":{"type":"integer"},
                "outcome":{"enum":["completed","rejected","cancelled","limit"]}
            }));
            boundary["required"] =
                json!(["nominal_wall_seconds", "observed_wall_seconds", "outcome"]);
            p["last_start"] = boundary.clone();
            p["last_end"] = boundary.clone();
            p["last_warning"] =
                object(json!({"boundary":{"enum":["start","end"]},"result":boundary}));
            p["last_warning"]["required"] = json!(["boundary", "result"]);
        }
        _ => {}
    }
    object(p)
}

fn lease_fields() -> Value {
    let mut cfg = object(
        json!({"active":{"type":"boolean"},"ttl_ms":{"type":"integer","minimum":1,"maximum":60000,"default":30000},"expected_active_revision":{"type":"string"}}),
    );
    cfg["required"] = json!(["active", "expected_active_revision"]);
    cfg
}
fn ids() -> Value {
    json!({"type":"array","uniqueItems":true,"items":{"type":"string","format":"uuid"}})
}
fn field_schema(kind: Kind, port: bool) -> Value {
    let defs = definitions();
    let extracted = |root: &str, field: &str| defs[root]["properties"][field].clone();
    let only = |name: &str, names: &[&str]| {
        let map = names
            .iter()
            .filter_map(|k| Some(((*k).to_owned(), defs[name]["properties"].get(*k)?.clone())))
            .collect::<serde_json::Map<_, _>>();
        object(Value::Object(map))
    };
    let mut config = match kind {
        Kind::Metadata => {
            let name = if port {
                "nodeDefinition"
            } else {
                "siteDefinition"
            };
            let mut schema = only(
                name,
                &["name", "inherit_from", "enabled", "callsign", "language"],
            );
            if !port {
                schema["properties"]["multiport"] = extracted(name, "multiport");
            }
            schema["required"] = json!(["name", "inherit_from"]);
            schema
        }
        Kind::Radio => only(
            "radio",
            &[
                "parrot",
                "timing",
                "startup_memory",
                "offset_magnitude_mhz",
                "duplex_mode",
            ],
        ),
        Kind::RxAudio => defs["receiveAudio"].clone(),
        Kind::TxAudio => defs["transmitAudio"].clone(),
        Kind::RxSignaling => {
            let mut s = extracted("receive", "signaling");
            s["properties"]["timing"] = extracted("receive", "timing");
            s
        }
        Kind::TxSignaling => extracted("transmit", "signaling"),
        Kind::Interface => only(
            "interface",
            &["audio", "gpio", "parallel", "serial", "keyboard"],
        ),
        Kind::PeerAudio => defs["linkProcessing"].clone(),
        Kind::Control | Kind::Power | Kind::Limits => extracted("radio", kind.as_str()),
        Kind::Memories => object(json!({"entries":extracted("radio","memories")})),
        Kind::ScanLists => extracted("radio", "scan_lists"),
        Kind::Allstarlink => only(
            "allstarlink",
            &[
                "allow_nodes",
                "deny_nodes",
                "static_nodes",
                "directory_file",
                "directory_file_contents",
                "lookup_method",
                "iax",
                "status_post",
                "callsign",
                "node_number",
                "jitter",
                "credentials",
            ],
        ),
        Kind::Echolink => {
            let mut v = defs["echolink"].clone();
            v["properties"]
                .as_object_mut()
                .expect("EchoLink profile")
                .remove("proxy");
            v
        }
        Kind::EcholinkProxy => extracted("echolink", "proxy"),
        Kind::PhonePatch => defs["phonePatch"].clone(),
        Kind::Command => only(
            "commandSettings",
            &[
                "admin",
                "muting",
                "regeneration",
                "macro_limits",
                "mappings",
                "terminator",
                "maximum_digits",
                "inactivity_timeout_ms",
            ],
        ),
        Kind::Event => defs["event"].clone(),
        Kind::Macro => defs["commandMacro"].clone(),
        Kind::Message => defs["message"].clone(),
        Kind::TelemetrySettings => only(
            "telemetry",
            &["duck_db", "activity_indicator", "timing", "speech", "morse"],
        ),
        Kind::Identifier | Kind::Announcement | Kind::Tail | Kind::Courtesy => {
            defs[kind.as_str()].clone()
        }
        Kind::PermanentGroup => defs["permanentLink"].clone(),
        _ => defs[kind.as_str()].clone(),
    };
    config["description"] = json!(
        "Recognized public authoring fields. Recoverable invalid values or unknown settings produce warnings and fall back through inheritance."
    );
    config
}

/// Nonzero decimal ICE generation. Text retains the full unsigned 64-bit value.
fn ice_generation() -> Value {
    json!({"type":"string","pattern":"^[1-9][0-9]{0,19}$",
        "description":"Canonical nonzero unsigned 64-bit ICE generation."})
}

fn sdp_offer() -> Value {
    json!({"type":"string","minLength":1,"writeOnly":true,
        "description":"Session description in SDP. The decoded size may not exceed 64 KiB."})
}

pub(super) fn has_site_defaults(route: &Route) -> bool {
    route.path.starts_with("/configuration/site/")
        && matches!(route.target, Target::Section(kind) if super::factory_defaults::SITE_SECTIONS.contains(&kind))
}

pub(super) fn name(route: &Route, create: bool) -> String {
    let prefix = if has_site_defaults(route) {
        "site-"
    } else {
        ""
    };
    let suffix = if create { "-create" } else { "" };
    format!("{prefix}{}{suffix}", route.profile)
}

pub(super) fn response_name(route: &Route) -> String {
    let prefix = match route.view {
        Some(View::Configuration) => "configuration-",
        Some(View::Effective) => "effective-",
        Some(View::Status)
            if route.path.starts_with("/status/site/")
                && matches!(
                    route.target,
                    Target::Section(
                        Kind::Radio
                            | Kind::RxSignaling
                            | Kind::TxSignaling
                            | Kind::RxAudio
                            | Kind::TxAudio
                            | Kind::Allstarlink
                            | Kind::Echolink
                            | Kind::PhonePatch
                    )
                ) =>
        {
            // Site defaults do not expose the observations of a live port.
            "status-site-"
        }
        Some(View::Status) => "status-",
        None => "",
    };
    format!("{prefix}{}-response", route.profile)
}

/// The read envelope is independent of the write instruction schema. Credential slots
/// are excluded before resolving any reusable schema definitions.
fn access_properties(target: Target, read: bool) -> Value {
    let id = json!({"type":"string","format":"uuid"});
    let ids = json!({"type":"array","items":id,"uniqueItems":true});
    let name = json!({"type":"string","minLength":1,"maxLength":80});
    match target {
        Target::AccessUser | Target::AccessUsers => {
            let mut user = json!({
                "roles":ids,
                "role_groups":ids,
                "first_name":{"type":"string","maxLength":64},
                "enabled":{"type":"boolean"}
            });
            if read {
                user["account_id"] = id;
                user["managed"] = json!({"type":"boolean"});
                user["password_configured"] = json!({"type":"boolean"});
            } else {
                user["password"] =
                    json!({"type":"string","minLength":1,"maxLength":512,"writeOnly":true});
            }
            let mut mailbox = json!({"number":{"type":"string","pattern":"^[0-9]{1,32}$"},
                "callsign":{"type":"string","pattern":"^[A-Za-z0-9/-]{1,16}$"},
                "announcement_ports":ids});
            if read {
                mailbox["pin_configured"] = json!({"type":"boolean"});
            } else {
                mailbox["pin"] =
                    json!({"type":"string","pattern":"^[0-9]{4,32}$","writeOnly":true});
            }
            user["mailbox"] =
                json!({"type":["object","null"],"properties":mailbox,"additionalProperties":false});
            if read || target == Target::AccessUsers {
                user["username"] = json!({"type":"string","pattern":"^[a-z_][a-z0-9_-]{0,31}$"});
            }
            user
        }
        Target::AccessRole | Target::AccessRoles => json!({
            "name":name,
            "grants":{"type":"array","uniqueItems":true,"items":{
                "type":"object","additionalProperties":false,"required":["permission"],
                "properties":{
                    "permission":{"enum":[
                        "ssh","sudo","web_console","account_administration","account_lifecycle",
                        "system_administration","site_administration","port_management",
                        "port_configuration","link_control","radio_listen","radio_ptt","radio_dtmf",
                        "voice_messaging","announcement_management"
                    ]},
                    "port":id
                }
            }}
        }),
        Target::AccessRoleGroup | Target::AccessRoleGroups => {
            json!({"name":name,"roles":ids,"users":ids})
        }
        _ => json!({"name":name}),
    }
}

fn voice_properties() -> Value {
    json!({
        "id":{"type":"string","format":"uuid"},
        "provider":{"enum":["sherpa","picotts","espeak-ng","flite","rhvoice","dectalk"]},
        "name":{"type":"string"},"model":{"type":"string"},
        "sample_rate_hz":{"type":"integer","minimum":8000,"maximum":192000},
        "managed":{"type":"boolean"},"ready":{"type":"boolean"},
        "offset":{"type":"integer","minimum":0},"bytes":{"type":"integer","minimum":1}
    })
}

pub(super) fn response_document(route: &Route) -> Value {
    let name = response_name(route);
    let mut s = json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":name,"type":"object"});
    if matches!(route.target, Target::Schema | Target::OpenApi) {
        return s;
    }
    let link = json!({"type":"object","properties":{"href":{"type":"string"},"templated":{"type":"boolean"}},"required":["href"]});
    let mut links = json!({"type":"object","properties":{"self":link,"profile":link,"item":{"type":"array","items":link},"curies":{"type":"array","items":link}},"required":["self","profile","curies"]});
    let text = json!({"type":"string"});
    let id = json!({"type":"string","format":"uuid"});
    if matches!(
        route.target,
        Target::AccessUser | Target::AccessRole | Target::AccessRoleGroup
    ) {
        let mut properties = access_properties(route.target, true);
        if route.target != Target::AccessUser {
            properties["id"] = id;
        }
        properties["etag"] = text;
        properties["_links"] = links;
        s["properties"] = properties;
        s["required"] = json!(["_links", "etag"]);
        return s;
    }
    let signaling_required = match route.target {
        Target::WebRtcSessions => Some(json!(["_links"])),
        Target::WebRtcSession => {
            links["properties"]["rpt:webrtc-candidates"] = link.clone();
            links["properties"]["rpt:close"] = link.clone();
            s["properties"] = json!({
                "session_id":id,"port_id":id,"phase":{"enum":["pending","active","closed"]},
                "ice_generation":ice_generation(),
                "answer":{"type":"string","description":"SDP answer when ready. Available only to the owning browser."}
            });
            Some(json!([
                "_links",
                "session_id",
                "port_id",
                "phase",
                "ice_generation"
            ]))
        }
        Target::WebRtcCandidates => {
            s["properties"] = json!({"ice_generation":ice_generation(),"candidates":{"type":"array","items":{
                "type":"object","properties":{
                    "sequence":{"type":"integer","minimum":0},
                    "candidate":{"type":["string","null"],"description":"Local trickled ICE candidate, or null for end-of-candidates."}
                },"required":["sequence","candidate"],"additionalProperties":false
            }}});
            Some(json!(["_links", "ice_generation", "candidates"]))
        }
        _ => None,
    };
    if let Some(required) = signaling_required {
        links["properties"]["up"] = link;
        s["properties"]["_links"] = links;
        s["required"] = required;
        s["additionalProperties"] = json!(false);
        return s;
    }
    let nullable_text = json!({"type":["string","null"]});
    let flags = object(
        json!({"password_configured":{"type":"boolean"},"pin_configured":{"type":"boolean"},"unlock_configured":{"type":"boolean"},"lock_configured":{"type":"boolean"}}),
    );
    let mut properties = json!({"_links":links,"meta":object(json!({"configuration_revision":text,"resource_version":text,"request_version":id,"secrets_state":{"enum":["ready","locked","error"]},"credentials":flags}))});
    if route.view == Some(View::Effective) {
        let origin = json!({"oneOf":[{"type":"object","properties":{"kind":{"const":"built-in"}},"required":["kind"],"additionalProperties":false},
            {"type":"object","properties":{"kind":{"const":"resource"},"href":{"type":"string","format":"uri-reference"}},"required":["kind","href"],"additionalProperties":false},
            {"type":"object","properties":{"kind":{"const":"derived"},"sources":{"type":"array","items":link,"minItems":1}},"required":["kind","sources"],"additionalProperties":false}]});
        properties["meta"]["properties"]["sources"] = json!({"type":"object","additionalProperties":origin,"description":"Accepted effective leaves by RFC 6901 pointer. Each array has one source."});
        properties["meta"]["properties"]["deferred_relationships"] =
            json!({"type":"array","items":{"type":"string"}});
    }
    match route.target {
        Target::Section(_) | Target::Member(_) | Target::Metadata => {
            let kind = match route.target {
                Target::Section(k) | Target::Member(k) => k,
                _ => Kind::Metadata,
            };
            properties["id"] = id.clone();
            properties["key"] = text;
            if route.view == Some(View::Status) {
                properties["status"] = status_schema(kind, route.path.contains("{port}"));
            } else {
                let mut cfg = field_schema(kind, route.profile == "port");
                if let Some(props) = cfg.get_mut("properties").and_then(Value::as_object_mut) {
                    if route.view == Some(View::Effective) && kind == Kind::Event {
                        props.insert(
                            "replace_permanent".into(),
                            json!({"$ref":"#/$defs/replacementGroupKeys"}),
                        );
                    }
                    if route.view == Some(View::Effective) && kind == Kind::Limits {
                        for key in ["modes", "rx_ranges_mhz"] {
                            props
                                .get_mut(key)
                                .and_then(Value::as_object_mut)
                                .expect("compiled radio limit array")
                                .remove("minItems");
                        }
                    }
                    props.remove("credentials");
                    if kind == Kind::Mailbox {
                        props.remove("pin");
                        props.remove("pin_hash");
                    }
                    if let Some(admin) = props
                        .get_mut("admin")
                        .and_then(|a| a.get_mut("properties"))
                        .and_then(Value::as_object_mut)
                    {
                        admin.remove("lock_hash");
                        admin.remove("unlock_hash");
                    }
                }
                if kind == Kind::Event {
                    if route.view == Some(View::Effective) {
                        properties["meta"]["properties"]["timezones"] = json!({
                            "type":"object",
                            "readOnly":true,
                            "additionalProperties":{"type":"string"},
                            "description":"Effective IANA timezones keyed by JSON pointer to each calendar expression."
                        });
                    }
                    let event_fields = cfg["properties"].as_object_mut().expect("event properties");
                    properties
                        .as_object_mut()
                        .expect("fields")
                        .extend(std::mem::take(event_fields));
                } else {
                    properties[if route.view == Some(View::Effective) {
                        "effective"
                    } else {
                        "configuration"
                    }] = cfg;
                }
            }
        }
        Target::Collection(kind) => {
            if kind == Kind::Device && route.view == Some(View::Configuration) {
                properties["discovered"] =
                    json!({"type":"array","items":{"$ref":"#/$defs/discoveredEquipmentDevice"}});
            }
            properties[if route.view == Some(View::Effective) {
                "effective"
            } else {
                "configuration"
            }] = object(json!({"members":ids()}));
            properties["_embedded"] = object(
                json!({"item":{"type":"array","items":{"type":"object","properties":{"id":id,"_links":{"type":"object"}},"required":["id","_links"]}}}),
            );
        }
        Target::Operation => {
            properties["configuration"] = json!({"type":"object"});
            properties["receipt"] = object(
                json!({"state":{"enum":["draft","submitted","completed","rejected","indeterminate"]},"outcomes":{"type":"array","items":{"type":"object"}}}),
            );
        }
        Target::Peers | Target::Calls => {
            properties["_embedded"] = object(json!({"item":{
                "type":"array","maxItems":100,"items":live_row_schema(route.target)
            }}));
        }
        Target::MaintenanceLease => {
            properties["configuration"] = lease_fields();
            properties["meta"] =
                object(json!({"version":{"type":"integer"},"generation":{"type":"integer"}}));
        }
        Target::RadioPreview(kind) => {
            properties["configuration"] = field_schema(kind, false);
            properties["phase"] = json!({"enum":["applied","restoring"]});
            properties["lease_seconds"] = json!({"type":"integer","minimum":1});
        }
        Target::RigControlOptions => {
            properties["models"] = json!({
                "type":"array","uniqueItems":true,
                "items":{"type":"string","pattern":"^RIG_MODEL_[A-Za-z0-9_]+$"},
                "description":"Model names supplied by the installed Hamlib adapter."
            });
            properties["devices"] = json!({
                "type":"array","uniqueItems":true,
                "items":{"type":"string","pattern":"^/dev/"},
                "description":"Attached local serial device paths, with persistent aliases preferred."
            });
            let options = |models: Value, devices: Value| {
                json!({
                    "type":"object","required":["models","devices"],"additionalProperties":false,
                    "properties":{"models":models,"devices":devices}
                })
            };
            let parallel_devices = json!({
                "type":"array","uniqueItems":true,
                "items":{"type":"string","pattern":"^/dev/parport[0-9]+$"},
                "description":"Attached Linux parallel port device paths."
            });
            let mut hamlib = options(properties["models"].clone(), properties["devices"].clone());
            hamlib["required"] = json!([
                "models",
                "devices",
                "serial_models",
                "model_labels",
                "serial_settings",
                "model_capabilities"
            ]);
            hamlib["properties"]["model_capabilities"] =
                super::rig_control_options::controls_schema(
                    json!({"pattern":"^RIG_MODEL_[A-Za-z0-9_]+$"}),
                );
            hamlib["properties"]["serial_models"] = properties["models"].clone();
            hamlib["properties"]["model_labels"] = json!({
                "type":"object",
                "propertyNames":{"pattern":"^RIG_MODEL_[A-Za-z0-9_]+$"},
                "additionalProperties":{"type":"string","minLength":1}
            });
            hamlib["properties"]["serial_settings"] = json!({
                "type":"object",
                "propertyNames":{"pattern":"^RIG_MODEL_[A-Za-z0-9_]+$"},
                "additionalProperties": {
                    "type":"object",
                    "required":["baud_rates","framing","xcat","defaults"],
                    "additionalProperties":false,
                    "properties": {
                        "baud_rates":{"type":"array","uniqueItems":true,"items":{"type":"integer","minimum":1}},
                        "framing":{"type":"boolean"},
                        "xcat":{"type":"boolean"},
                        "sa818":{"type":"boolean"},
                        "defaults": {
                            "type":"object",
                            "additionalProperties":false,
                            "properties": {
                                "serial_speed":{"type":"string","pattern":"^[1-9][0-9]*$"},
                                "data_bits":{"enum":["7","8"]},
                                "stop_bits":{"enum":["1","2"]},
                                "serial_parity":{"enum":["None","Odd","Even","Mark","Space"]},
                                "serial_handshake":{"enum":["None","XONXOFF","Hardware"]}
                            }
                        }
                    }
                }
            });
            let parallel_models = json!({
                "type":"array","uniqueItems":true,
                "items":{"enum":["rbi-1","rtx","16-channel"]}
            });
            let mut parallel = options(parallel_models.clone(), parallel_devices);
            parallel["required"] = json!(["models", "devices", "model_capabilities"]);
            parallel["properties"]["model_capabilities"] =
                super::rig_control_options::controls_schema(parallel_models["items"].clone());
            properties["backends"] = json!({
                "type":"object","required":["hamlib","parallel"],
                "additionalProperties":false,
                "properties":{"hamlib":hamlib,"parallel":parallel}
            });
        }
        Target::SpeechVoices => {
            properties["upload_supported"] = json!({"type":"boolean"});
            let mut row = voice_properties();
            row["_links"] = links.clone();
            properties["_embedded"] = object(json!({"item":{"type":"array","items":object(row)}}));
        }
        Target::SpeechVoice => {
            properties.as_object_mut().expect("response fields").extend(
                voice_properties()
                    .as_object()
                    .expect("voice fields")
                    .clone(),
            );
        }
        Target::Operations => properties["boot_id"] = id.clone(),
        Target::Active => properties["active_revision"] = nullable_text.clone(),
        Target::LastKnownGood => properties["last_known_good"] = nullable_text.clone(),
        Target::Desired => properties["desired_revision"] = text,
        Target::Storage => {
            properties["storage"] = text;
            properties["secrets_state"] = nullable_text.clone();
            properties["working_fingerprint"] = nullable_text.clone();
        }
        Target::Credentials(_) => properties["id"] = id.clone(),
        Target::Owners => {
            properties["owners"] =
                json!({"type":"object","additionalProperties":{"type":"integer"}})
        }
        Target::Health | Target::Changes => properties["status"] = json!({"type":"object"}),
        _ => {}
    }
    if route.target == Target::StatusSnapshot {
        properties["snapshot_id"] = id.clone();
        properties["boot_id"] = id.clone();
        properties["state_cursor"] = status_decimal(false);
        properties["monotonic_ms"] = status_decimal(false);
        properties["observed_at"] = json!({"type":["string","null"],"format":"date-time"});
        properties["active_revision"] = nullable_text;
        properties["page_index"] = json!({"type":"integer","minimum":0});
        properties["complete"] = json!({"type":"boolean"});
        properties["selection"] = object(json!({
            "site":{"type":"boolean"},
            "all_ports":{"type":"boolean","const":true},
            "ports":{"type":"array","items":id,"uniqueItems":true},
            "topics":{"type":"array","items":{"enum":["radio","links","phone_patch","telemetry","equipment","resources","diagnostics","meters"]},"uniqueItems":true}
        }));
        properties["status"] = object(json!({
            "site":object(json!({"identity":{"type":"object"},"resources":site_resource_status(),"equipment":{"type":"object"}})),
            "ports":{"type":"object","additionalProperties":object(json!({
                "identity":{"type":"object"},"radio":{"type":"object","properties":{"physical_audio":physical_audio_status()}},"links":{"type":"object"},
                "radio_signals":{"type":"object","additionalProperties":{"type":"object"}},
                "link_registrations":{"type":"object"},"phone_patch":{"type":"object"},
                "equipment":{"type":"object"},"telemetry":{"type":"object"},"diagnostics":{"type":"object"},
                "graphs":{"type":"object","additionalProperties":{
                    "type":"object","properties":{"media_correlation":status_media_correlation()}
                }},
                "meters":{"type":"object","additionalProperties":status_meter_schema()}
            }))}
        }));
        s["required"] = json!([
            "_links",
            "snapshot_id",
            "boot_id",
            "state_cursor",
            "monotonic_ms",
            "observed_at",
            "active_revision",
            "page_index",
            "complete",
            "selection",
            "status"
        ]);
    } else if route.target == Target::RigControlOptions {
        s["required"] = json!(["_links", "models", "devices", "backends"]);
    } else if matches!(route.target, Target::RadioPreview(_)) {
        s["required"] = json!(["_links", "configuration", "phase", "lease_seconds"]);
    } else {
        s["required"] = json!(["_links"]);
    }
    s["properties"] = properties;
    let mut defs = serde_json::Map::new();
    dependencies(&s, &mut defs);
    if route.view != Some(View::Effective) {
        sparse_bindings(&mut defs);
    }
    if !defs.is_empty() {
        s["$defs"] = Value::Object(defs);
    }
    s
}

/// Rooted schema with only transitively used reusable definitions.
pub(super) fn document(route: &Route, create: bool) -> Value {
    let mut schema = match route.target {
        Target::Commissioning => json!({"oneOf":[
            {"type":"object","properties":{"existing_port":{"type":"string","format":"uuid"}},
             "required":["existing_port"],"additionalProperties":false},
            {"type":"object","properties":{
                "interface_id":{"type":"string","minLength":1,"maxLength":128},
                "preset":{"enum":crate::commissioning::PresetId::ALL}},
             "required":["interface_id"],"additionalProperties":false},
            {"type":"object","properties":{"manual":{"type":"object","properties":{
                "backend":{"enum":["alsa","usb"]},"device_identifier":{"type":"string","minLength":1,"maxLength":128}},
             "required":["backend","device_identifier"],"additionalProperties":false}},
             "required":["manual"],"additionalProperties":false}
        ]}),
        Target::CommissioningSession => json!({"oneOf":[
            {"type":"object","properties":{"action":{"const":"settings"},"settings":{"type":"object"}},
             "required":["action","settings"],"additionalProperties":false},
            {"type":"object","properties":{"action":{"const":"measure"},"kind":{"enum":["noise","cos","squelch","voice","dtmf","dtmf_full","ctcss","receive"]}},
             "required":["action","kind"],"additionalProperties":false},
            {"type":"object","properties":{"action":{"const":"test"},"signal":{"enum":["carrier","reference","signaling","verify"]}},
             "required":["action","signal"],"additionalProperties":false},
            {"type":"object","properties":{
                 "action":{"enum":["read_sa818","use_sa818"]},
                 "device":{"type":"string","minLength":1,"maxLength":512}},
             "required":["action","device"],"additionalProperties":false},
            {"type":"object","properties":{"action":{"const":"program_sa818"},"channel":{
                "type":"object","properties":{"device":{"type":"string","minLength":1,"maxLength":512},
                    "rx_hz":{"type":"integer","minimum":134000000,"maximum":480000000,"multipleOf":100},
                    "offset_hz":{"type":"integer","multipleOf":100},"bandwidth":{"enum":["wide","narrow"]},
                    "squelch":{"type":"integer","minimum":0,"maximum":8},
                    "rx_tone":{"type":"string","pattern":"^[0-9]{4}$|^[0-7]{3}[NI]$"},
                    "tx_tone":{"type":"string","pattern":"^[0-9]{4}$|^[0-7]{3}[NI]$"}},
                 "required":["device","rx_hz","offset_hz","bandwidth","squelch","rx_tone","tx_tone"],"additionalProperties":false}},
             "required":["action","channel"],"additionalProperties":false},
            {"type":"object","properties":{"action":{"enum":["stop","keepalive","save"]}},
             "required":["action"],"additionalProperties":false}
        ]}),
        Target::WebRtcSessions => json!({
            "type":"object",
            "properties":{"direction":{"enum":["receive_only","transceive"]},"offer":sdp_offer()},
            "required":["direction","offer"],"additionalProperties":false
        }),
        Target::WebRtcSession => {
            let generation = ice_generation();
            json!({"oneOf":[
            {"type":"object","properties":{"action":{"const":"renew"},"ice_generation":generation},
                "required":["action","ice_generation"],"additionalProperties":false},
            {"type":"object","properties":{"action":{"const":"restart"},"ice_generation":generation,"offer":sdp_offer()},
                "required":["action","ice_generation","offer"],"additionalProperties":false}
            ]})
        }
        Target::WebRtcCandidates => json!({
            "type":"object","properties":{
                "ice_generation":ice_generation(),"sequence":{"type":"integer","minimum":0},
                "candidate":{"type":["string","null"],"minLength":1,"writeOnly":true,
                    "description":"ICE candidate up to 4 KiB decoded, or null for end-of-candidates."}
            },"required":["ice_generation","sequence","candidate"],"additionalProperties":false
        }),
        target if target.is_access() => {
            let mut schema = object(access_properties(target, false));
            match target {
                Target::AccessUsers if create => {
                    schema["required"] = json!(["username", "password"])
                }
                Target::AccessRoles | Target::AccessRole => {
                    schema["required"] = json!(["name", "grants"])
                }
                Target::AccessRoleGroups | Target::AccessRoleGroup => {
                    schema["required"] = json!(["name", "roles"])
                }
                _ => {}
            }
            schema
        }
        Target::SpeechVoices => object(json!({"configuration":{
            "type":"object","required":["name","bytes","model_config"],
            "properties":{"name":{"type":"string","minLength":1,"maxLength":63},
                "bytes":{"type":"integer","minimum":1,"maximum":268435456},
                "model_config":{"type":"object"}},
            "additionalProperties":false
        }})),
        Target::SpeechVoice => object(json!({"configuration":{
            "type":"object","required":["offset","chunk"],
            "properties":{"offset":{"type":"integer","minimum":0},
                "chunk":{"type":"string","contentEncoding":"base64","maxLength":699052}},
            "additionalProperties":false
        }})),
        Target::MaintenanceLease => object(json!({"configuration":lease_fields()})),
        Target::RadioPreview(kind) => object(json!({
            "base_etag":{"type":"string"},
            "configuration":field_schema(kind, false),
        })),
        Target::Operation => {
            let mut cfg = object(
                json!({"submitted":{"type":"boolean"},"targets":ids(),"maintenance_lease":{"type":"string","format":"uri-reference"},"expected_active_revision":{"type":"string"},"desired_etag":{"type":"string"},
                "working_fingerprint":{"type":"string","pattern":"^[0-9a-f]{64}$"},"restore":{"enum":["desired","last_known_good"]},
                "action":{"oneOf":[{"$ref":"#/$defs/controllerAction"},{"type":"object","properties":{"action":{"enum":["apply_configuration","reload_configuration","restore_configuration"]}},"required":["action"],"additionalProperties":false}]}}),
            );
            cfg["properties"]["action"]["properties"] = json!({"parameter":{"type":"string","writeOnly":true},"digits":{"type":"string","writeOnly":true},"digit":{"type":"string","writeOnly":true}});
            cfg["description"] = json!(
                "Drafts may omit fields until submission. The live management source and owner restrict submitted actions."
            );
            object(json!({"configuration":cfg}))
        }
        Target::Collection(_) if !create => object(
            json!({"configuration":{"type":"object","properties":{"members":ids()},"required":["members"],"additionalProperties":false}}),
        ),
        Target::Member(k) | Target::Section(k) | Target::Collection(k) => {
            resource(k, route, create)
        }
        Target::Metadata => resource(Kind::Metadata, route, false),
        Target::Credentials(k) => {
            let mut properties = json!({});
            for (path, _) in super::authoring::secrets(k) {
                let field = path.trim_start_matches("/configuration/");
                let private = json!({"type":"string","writeOnly":true});
                if let Some((parent, key)) = field.split_once('/') {
                    if properties.get(parent).is_none() {
                        properties[parent] = object(json!({}));
                    }
                    properties[parent]["properties"][key] = private;
                } else {
                    properties[field] = private;
                }
            }
            object(json!({"configuration":object(properties)}))
        }
        _ => json!({"type":"object","readOnly":true}),
    };
    schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    schema["title"] = json!(name(route, create));
    let has_configuration = schema["properties"].get("configuration").is_some();
    if create && schema["properties"].get("key").is_some() {
        schema["required"] = if has_configuration {
            json!(["key", "configuration"])
        } else {
            json!(["key"])
        };
    } else if matches!(route.target, Target::RadioPreview(_)) {
        schema["required"] = json!(["base_etag", "configuration"]);
    } else if has_configuration
        && (route.methods.contains(&"PUT") || route.target == Target::SpeechVoices)
    {
        schema["required"] = json!(["configuration"]);
    }
    let mut defs = serde_json::Map::new();
    dependencies(&schema, &mut defs);
    sparse_bindings(&mut defs);
    if !defs.is_empty() {
        schema["$defs"] = Value::Object(defs);
    }
    schema
}

fn resource(kind: Kind, route: &Route, create: bool) -> Value {
    use super::factory_defaults::{Catalog, PortProfile};
    let port = route.path.contains("{port}");
    let mut cfg = field_schema(kind, kind == Kind::Metadata && (create || port));
    if create {
        match kind {
            Kind::Metadata => {
                let values = PortProfile::ALL.map(PortProfile::as_str);
                cfg["properties"]["factory_profile"] = json!({
                    "type":"string","enum":values,"default":PortProfile::default().as_str(),
                    "description":"Optional port setup preset. Choose Network Hub (network-hub) for a port driven by network services. Equipment bindings and station details remain local."
                });
            }
            Kind::Identifier => {
                if let Some(catalog) = Catalog::load() {
                    cfg["properties"]["timing"]["properties"]["interval_ms"]["default"] =
                        catalog.identifier_interval().clone();
                }
            }
            Kind::Courtesy => {
                if let Some(catalog) = Catalog::load() {
                    cfg["x-factory-courtesy-tones"] = catalog.courtesy().clone();
                }
            }
            _ => {}
        }
    } else if !port
        && let Some(catalog) = Catalog::load()
        && let Some(defaults) = catalog.site(kind)
    {
        cfg["x-factory-defaults"] = defaults.clone();
    }
    let mut s = if kind == Kind::Event {
        cfg
    } else {
        object(json!({"configuration":cfg}))
    };
    if create && (kind == Kind::Metadata || kind.is_named()) {
        s["properties"]["key"] = json!({"type":"string"});
    }
    s
}

/// Sparse declarations inherit binding companions; effective RX retains its required code.
fn sparse_bindings(defs: &mut serde_json::Map<String, Value>) {
    if let Some(squelch) = defs.get_mut("squelch") {
        for clause in squelch["allOf"]
            .as_array_mut()
            .expect("squelch source rules")
        {
            clause["then"]
                .as_object_mut()
                .expect("source constraint")
                .remove("required");
        }
    }
}

fn dependencies(schema: &Value, out: &mut serde_json::Map<String, Value>) {
    match schema {
        Value::Object(fields) => {
            if let Some(name) = fields
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|reference| reference.strip_prefix("#/$defs/"))
                .map(|pointer| pointer.split_once('/').map_or(pointer, |(name, _)| name))
                .map(|name| name.replace("~1", "/").replace("~0", "~"))
                && !out.contains_key(&name)
                && let Some(child) = definitions().get(name.as_str())
            {
                out.insert(name, child.clone());
                dependencies(child, out);
            }
            for v in fields.values() {
                dependencies(v, out);
            }
        }
        Value::Array(items) => {
            for v in items {
                dependencies(v, out);
            }
        }
        _ => {}
    }
}

pub(super) fn patch() -> Value {
    let pointer = json!({"type":"string","pattern":"^(|/.*)$"});
    let variants = [
        ("add", true, false),
        ("replace", true, false),
        ("test", true, false),
        ("remove", false, false),
        ("move", false, true),
        ("copy", false, true),
    ]
    .into_iter()
    .map(|(op, value, from)| {
        let mut fields = json!({"op":{"const":op},"path":pointer});
        let mut required = vec!["op", "path"];
        if value {
            fields["value"] = json!({});
            required.push("value");
        }
        if from {
            fields["from"] = pointer.clone();
            required.push("from");
        }
        json!({"type":"object","properties":fields,"required":required})
    })
    .collect::<Vec<_>>();
    json!({"type":"array","maxItems":512,"items":{"oneOf":variants}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_first_name_is_advertised_separately_from_login_and_credentials() {
        let routes =
            rpt_advanced_core::management::routes::inventory_with_access(false, false, true);
        let collection = &routes["/access/users/"];
        let member = &routes["/access/users/{username}/"];
        let create = document(collection, true);
        let update = document(member, false);
        let read = response_document(member);
        for schema in [&create, &update, &read] {
            assert_eq!(
                schema["properties"]["first_name"],
                json!({"type":"string","maxLength":64})
            );
        }
        assert!(create["properties"].get("username").is_some());
        assert!(update["properties"].get("username").is_none());
        assert_eq!(
            update["properties"]["mailbox"]["properties"]["pin"]["writeOnly"],
            true
        );
        assert!(
            read["properties"]["mailbox"]["properties"]
                .get("pin")
                .is_none()
        );
    }

    #[test]
    fn user_group_schema_exposes_roles_and_editable_members() {
        let routes =
            rpt_advanced_core::management::routes::inventory_with_access(false, false, true);
        let collection = &routes["/access/role-groups/"];
        let member = &routes["/access/role-groups/{request}/"];
        let member_ids =
            json!({"type":"array","items":{"type":"string","format":"uuid"},"uniqueItems":true});
        let create = document(collection, true);
        let update = document(member, false);
        let read = response_document(member);
        for schema in [&create, &update, &read] {
            assert_eq!(schema["properties"]["roles"], member_ids);
            assert_eq!(schema["properties"]["users"], member_ids);
        }
        assert_eq!(update["required"], json!(["name", "roles"]));
    }

    fn assert_reference_closure(schema: &Value, node: &Value) {
        match node {
            Value::Object(fields) => {
                if let Some(reference) = fields
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|reference| reference.strip_prefix('#'))
                {
                    assert!(
                        schema.pointer(reference).is_some(),
                        "unresolved #{reference}"
                    );
                }
                for child in fields.values() {
                    assert_reference_closure(schema, child);
                }
            }
            Value::Array(items) => {
                for child in items {
                    assert_reference_closure(schema, child);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn schema_dependencies_collect_known_definitions_and_ignore_unknown_references() {
        let schema = json!({"anyOf":[
            {"$ref":"#/$defs/replacementGroupKeys"},
            {"items":{"$ref":"#/$defs/replacementGroupKeys/items"}},
            {"$ref":"#/$defs/test-definition-not-in-the-catalog"},
            {"$ref":"#/properties/embedded"},
            {"$ref":true}
        ]});
        let mut collected = serde_json::Map::new();
        dependencies(&schema, &mut collected);
        assert_eq!(
            collected.get("replacementGroupKeys"),
            definitions().get("replacementGroupKeys")
        );
        assert!(collected.contains_key("replacementGroupKeys"));
        assert!(!collected.contains_key("test-definition-not-in-the-catalog"));
        assert!(!collected.contains_key("embedded"));
    }

    #[test]
    fn every_advertised_schema_has_resolvable_references() {
        let routes =
            rpt_advanced_core::management::routes::inventory_with_voice(true, true, true, true);
        let mut descriptions = std::collections::BTreeMap::new();
        for route in routes.values() {
            descriptions
                .entry(response_name(route))
                .or_insert_with(|| response_document(route));
            descriptions
                .entry(name(route, false))
                .or_insert_with(|| document(route, false));
            if route.methods.contains(&"POST") {
                descriptions
                    .entry(name(route, true))
                    .or_insert_with(|| document(route, true));
            }
        }
        for (title, schema) in descriptions {
            assert_eq!(schema["title"], title);
            assert_eq!(
                schema["$schema"],
                "https://json-schema.org/draft/2020-12/schema"
            );
            assert_reference_closure(&schema, &schema);
        }
    }

    #[test]
    fn signaling_discovery_describes_collection_member_and_candidate_fields() {
        let routes =
            rpt_advanced_core::management::routes::inventory_with_voice(true, true, true, true);
        let collection = &routes["/webrtc/ports/{port}/sessions/"];
        let member = &routes["/webrtc/ports/{port}/sessions/{boot}/{session}/"];
        let candidates = &routes["/webrtc/ports/{port}/sessions/{boot}/{session}/candidates/"];

        assert_eq!(
            document(collection, true)["required"],
            json!(["direction", "offer"])
        );
        let update = document(member, false);
        assert_eq!(
            update["oneOf"][0]["required"],
            json!(["action", "ice_generation"])
        );
        assert_eq!(
            update["oneOf"][1]["required"],
            json!(["action", "ice_generation", "offer"])
        );
        assert_eq!(
            document(candidates, true)["required"],
            json!(["ice_generation", "sequence", "candidate"])
        );

        assert_eq!(response_document(collection)["required"], json!(["_links"]));
        let session = response_document(member);
        let relations = &session["properties"]["_links"]["properties"];
        for relation in ["up", "rpt:webrtc-candidates", "rpt:close"] {
            assert_eq!(relations[relation]["required"], json!(["href"]));
        }
        let page = response_document(candidates);
        assert_eq!(
            page["properties"]["candidates"]["items"]["required"],
            json!(["sequence", "candidate"])
        );
        assert_eq!(
            page["properties"]["ice_generation"],
            session["properties"]["ice_generation"]
        );
    }

    #[test]
    fn live_peer_and_call_schema_describe_different_rows() {
        let routes = rpt_advanced_core::management::routes::inventory();
        let rows = |target| {
            let route = routes
                .values()
                .find(|route| route.target == target)
                .unwrap();
            response_document(route)["properties"]["_embedded"]["properties"]["item"]["items"]
                .clone()
        };
        let peers = rows(Target::Peers);
        assert!(peers["properties"].get("media_binding").is_some());
        assert!(peers["properties"].get("phase").is_none());
        assert_eq!(peers["oneOf"].as_array().unwrap().len(), 3);

        let calls = rows(Target::Calls);
        assert_eq!(
            calls["properties"]["phase"]["enum"],
            json!(["private", "authenticated", "attached"])
        );
        assert!(
            calls["required"]
                .as_array()
                .unwrap()
                .contains(&json!("account"))
        );
        assert!(calls["properties"].get("media_binding").is_none());
    }

    #[test]
    fn collection_request_schemas_distinguish_creation_from_membership_replacement() {
        let routes = rpt_advanced_core::management::routes::inventory();
        let events = &routes["/configuration/site/schedule/events/"];
        let event = document(events, true);
        assert_eq!(event["required"], json!(["key"]));
        assert!(event["properties"].get("start").is_some());
        assert!(event["properties"].get("configuration").is_none());

        let membership = document(events, false);
        assert_eq!(membership["required"], json!(["configuration"]));
        assert_eq!(
            membership["properties"]["configuration"]["required"],
            json!(["members"])
        );

        let macros = document(&routes["/configuration/site/command/macros/"], true);
        assert_eq!(macros["required"], json!(["key", "configuration"]));
        let effective = document(&routes["/effective/site/command/macros/"], false);
        assert!(effective.get("required").is_none());
    }

    #[test]
    fn authored_and_effective_radio_limits_advertise_their_array_bounds() {
        let routes = rpt_advanced_core::management::routes::inventory();
        for scope in ["site", "ports/{port}"] {
            let authored = response_document(&routes[&format!("/configuration/{scope}/limits/")]);
            let effective = response_document(&routes[&format!("/effective/{scope}/limits/")]);
            for field in ["modes", "rx_ranges_mhz"] {
                let mut expected =
                    authored["properties"]["configuration"]["properties"][field].clone();
                assert_eq!(expected["type"], "array", "{scope}/{field}");
                assert_eq!(
                    expected.as_object_mut().unwrap().remove("minItems"),
                    Some(json!(1)),
                    "{scope}/{field}"
                );
                assert_eq!(
                    effective["properties"]["effective"]["properties"][field], expected,
                    "{scope}/{field}"
                );
            }
        }
    }

    #[test]
    fn json_patch_schema_requires_the_exact_operands_for_each_operation() {
        let schema = patch();
        assert_eq!(schema["maxItems"], 512);
        let operations = schema["items"]["oneOf"].as_array().unwrap();
        assert_eq!(operations.len(), 6);
        for (operation, operand) in [
            ("add", Some("value")),
            ("replace", Some("value")),
            ("test", Some("value")),
            ("remove", None),
            ("move", Some("from")),
            ("copy", Some("from")),
        ] {
            let declared = operations
                .iter()
                .find(|variant| variant["properties"]["op"]["const"] == operation)
                .unwrap();
            let required: Vec<_> = ["op", "path"].into_iter().chain(operand).collect();
            assert_eq!(declared["required"], json!(required), "{operation}");
            let properties = declared["properties"].as_object().unwrap();
            assert_eq!(properties.len(), required.len());
            assert_eq!(properties["path"]["pattern"], "^(|/.*)$");
            if operand == Some("from") {
                assert_eq!(properties["from"], properties["path"]);
            }
        }
    }

    #[test]
    fn credential_schemas_preserve_each_write_only_field_path() {
        for route in rpt_advanced_core::management::routes::inventory().values() {
            let Target::Credentials(kind) = route.target else {
                continue;
            };
            let schema = document(route, false);
            for (path, _) in super::super::authoring::secrets(kind) {
                let pointer = path.replace('/', "/properties/");
                assert_eq!(
                    schema.pointer(&pointer),
                    Some(&json!({"type":"string","writeOnly":true})),
                    "{path}"
                );
            }
        }
    }

    #[test]
    fn advertised_command_schemas_resolve_nested_mapping_references() {
        let routes = rpt_advanced_core::management::routes::inventory();
        for scope in ["site", "ports/{port}"] {
            let authored = &routes[&format!("/configuration/{scope}/command/settings/")];
            let effective = &routes[&format!("/effective/{scope}/command/settings/")];
            for schema in [
                document(authored, false),
                response_document(authored),
                response_document(effective),
            ] {
                assert_reference_closure(&schema, &schema);
                let variants = schema["$defs"]["dtmfActionBindingShapes"]["anyOf"]
                    .as_array()
                    .expect("advertised DTMF binding variants");
                for action in ["radio", "call_macro"] {
                    let fields = variants
                        .iter()
                        .find_map(|variant| {
                            let fields = &variant["properties"];
                            let kind = &fields["action"];
                            let kind = kind["$ref"]
                                .as_str()
                                .and_then(|reference| reference.strip_prefix('#'))
                                .and_then(|pointer| schema.pointer(pointer))
                                .unwrap_or(kind);
                            (kind["const"] == action
                                || kind["enum"]
                                    .as_array()
                                    .is_some_and(|values| values.iter().any(|name| name == action)))
                            .then_some(fields)
                        })
                        .unwrap_or_else(|| panic!("missing {action} DTMF binding variant"));
                    assert!(fields.get("command").is_some());
                    assert!(fields.get("binding_enabled").is_some());
                    if action == "call_macro" {
                        assert!(fields.get("macro").is_some());
                    }
                }
            }
        }
    }
}
