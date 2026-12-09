use super::*;
use crate::voice_storage::{Error, Message, VoiceStore};
use access::{Access, Permission};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rpt_advanced_core::config::resources::profiles::mailbox::{PublicMailbox, ScopedMailboxes};
use serde_json::json;

struct Session {
    id: Id,
    mailbox: Id,
    pin_version: Id,
}

impl Session {
    fn matches(&self, id: Option<Id>, mailbox: Id, pin_version: Id) -> bool {
        Some(self.id) == id && self.mailbox == mailbox && self.pin_version == pin_version
    }
}

pub(super) struct Requests {
    send: Option<SyncSender<AdmittedRequest>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Requests {
    pub(super) fn start<R: Runtime>(
        backend: Arc<Backend<R>>,
        access: Arc<Access>,
        store: Arc<VoiceStore>,
        announcements: recorded_announcements::Publisher,
    ) -> Result<Self, Fault> {
        let (send, receive) = mpsc::sync_channel::<AdmittedRequest>(2);
        let worker = thread::Builder::new()
            .name("rpt-voice-messaging".into())
            .spawn(move || {
                let mut sessions = BTreeMap::new();
                while let Ok(req) = receive.recv() {
                    let path = req.target.path();
                    let reply = backend
                        .api
                        .lookup(path)
                        .and_then(|(route, params)| {
                            request(
                                &backend,
                                &access,
                                &store,
                                &announcements,
                                &mut sessions,
                                &req,
                                route,
                                params,
                            )
                        })
                        .unwrap_or_else(|fault| {
                            let route = backend.api.lookup(path).ok().map(|(route, _)| route);
                            let profile =
                                route.map_or("voice-sessions", |route| route.profile.as_str());
                            error_response(
                                &backend.api,
                                &path[backend.api.mount.len()..],
                                profile,
                                fault,
                                route,
                            )
                        });
                    req.respond(reply);
                }
            })
            .map_err(|_| Fault::Unavailable)?;
        Ok(Self {
            send: Some(send),
            worker: Some(worker),
        })
    }

    pub(super) fn submit(
        &self,
        request: AdmittedRequest,
    ) -> Result<(), Box<TrySendError<AdmittedRequest>>> {
        self.send
            .as_ref()
            .expect("running voice request worker")
            .try_send(request)
            .map_err(Box::new)
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        self.send.take();
        let _ = self
            .worker
            .take()
            .expect("running voice request worker")
            .join();
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            elapsed.as_millis().try_into().unwrap_or(u64::MAX)
        })
}

fn failure(error: Error) -> Fault {
    match error {
        Error::Full => Fault::MailboxFull,
        Error::Invalid => Fault::Invalid,
        Error::NotFound => Fault::Missing,
        Error::Storage => Fault::Storage,
        Error::Unavailable => Fault::Unavailable,
    }
}

fn owned_mailbox(mailboxes: &ScopedMailboxes, account: Id) -> Result<&PublicMailbox, Fault> {
    let mut owned = mailboxes
        .effective
        .values()
        .filter(|mailbox| mailbox.owner_account == Some(account));
    let mailbox = owned.next().ok_or(Fault::Forbidden)?;
    if owned.next().is_some() {
        return Err(Fault::Forbidden);
    }
    Ok(mailbox)
}

fn document(api: &Api, path: &str) -> Value {
    json!({ "_links": { "self": api.href(path) } })
}

fn summary(api: &Api, base: &str, message: &Message) -> Value {
    let path = format!("{base}messages/{}/", message.id);
    let mut data = document(api, &path);
    data["_links"]["rpt:voice-audio"] = api.href(&format!("{path}audio/"));
    data["unread"] = json!(message.unread);
    data["saved"] = json!(message.saved);
    data["received_at_ms"] = json!(message.received_at_ms);
    data["duration_ms"] = json!(message.duration_ms);
    data
}

fn hal(status: StatusCode, body: &Value, route: &Route) -> Response<Vec<u8>> {
    json_response(status, body, Some(route), "application/hal+json")
}

fn input(req: &AdmittedRequest) -> Result<Value, Fault> {
    // HTTPS admission already checks the body media type for the method.
    rptadv_json::decode_value(req.body.as_bytes()).map_err(|_| Fault::Malformed)
}

const ANNOUNCEMENT_RATE: u32 = 48_000;
const ANNOUNCEMENT_MAX_FRAMES: usize = ANNOUNCEMENT_RATE as usize * 45;
pub(super) const ANNOUNCEMENT_BASE64_MAX: usize = (2 * ANNOUNCEMENT_MAX_FRAMES).div_ceil(3) * 4;

fn samples(encoded: &Value) -> Result<Vec<f32>, Fault> {
    let data = STANDARD
        .decode(encoded.as_str().ok_or(Fault::Invalid)?)
        .map_err(|_| Fault::Invalid)?;
    if data.is_empty() || data.len() % 2 != 0 {
        return Err(Fault::Invalid);
    }
    Ok(data
        .chunks_exact(2)
        .map(|chunk| f32::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32768.0)
        .collect())
}

fn announcement_audio(value: &Value) -> Result<Vec<u8>, Fault> {
    let (rate, encoded) = match (value.get("pcm_s16le_48000"), value.get("pcm_s16le_8000")) {
        (Some(encoded), None) => (ANNOUNCEMENT_RATE, encoded),
        (None, Some(encoded)) => (8_000, encoded),
        _ => return Err(Fault::Invalid),
    };
    let pcm = samples(encoded)?;
    if rate == ANNOUNCEMENT_RATE && pcm.len() > ANNOUNCEMENT_MAX_FRAMES {
        return Err(Fault::Invalid);
    }
    crate::voice_storage::encode_clip(rate, &pcm).map_err(failure)
}

fn mutation(req: &AdmittedRequest, prior: &Value) -> Result<(bool, bool), Fault> {
    let after = if req.method == Method::PATCH {
        let ops = input(req)?;
        let mut value = json!({"unread": prior["unread"], "saved": prior["saved"]});
        for operation in ops.as_array().ok_or(Fault::Invalid)? {
            let field = match operation["path"].as_str() {
                Some("/unread") => "unread",
                Some("/saved") => "saved",
                _ => return Err(Fault::Invalid),
            };
            match operation["op"].as_str() {
                Some("test") if operation["value"] == value[field] => {}
                Some("test") => return Err(Fault::Conflict),
                Some("replace" | "add") => value[field] = operation["value"].clone(),
                _ => return Err(Fault::Invalid),
            }
        }
        value
    } else {
        input(req)?
    };
    let unread = after["unread"].as_bool().ok_or(Fault::Invalid)?;
    let saved = after["saved"].as_bool().ok_or(Fault::Invalid)?;
    if unread && prior["unread"] == false || !saved && prior["saved"] == true {
        return Err(Fault::Invalid);
    }
    Ok((!unread, saved))
}

#[allow(clippy::too_many_arguments)]
fn request<R: Runtime>(
    backend: &Backend<R>,
    access: &Access,
    store: &VoiceStore,
    announcements: &recorded_announcements::Publisher,
    sessions: &mut BTreeMap<Id, Session>,
    req: &AdmittedRequest,
    route: &Route,
    params: Parameters<'_>,
) -> Result<Response<Vec<u8>>, Fault> {
    let account = access.voice_user(req.browser_principal().ok_or(Fault::Forbidden)?)?;
    if !route.methods.contains(&req.method.as_str()) {
        return Err(Fault::Method);
    }
    let api = &backend.api;
    let path = &req.target.path()[api.mount.len()..];
    if route.target == Target::VoiceAnnouncements {
        if req.method == Method::GET {
            return Ok(hal(StatusCode::OK, &document(api, path), route));
        }
        let value = input(req)?;
        let binding = |key| -> Result<Option<Id>, Fault> {
            if value[key].is_null() {
                return Ok(None);
            }
            value[key]
                .as_str()
                .ok_or(Fault::Invalid)?
                .parse()
                .map(Some)
                .map_err(|_| Fault::Invalid)
        };
        let port = binding("port")?;
        if !account.permits(Permission::AnnouncementManagement, port) {
            return Err(Fault::Forbidden);
        }
        let site = backend
            .cached
            .read()
            .map_err(|_| Fault::Unavailable)?
            .as_ref()
            .map(|snapshot| snapshot.registry.site_id())
            .ok_or(Fault::Unavailable)?;
        let member = binding("member")?;
        let minutes = value["minutes"]
            .as_u64()
            .and_then(|minutes| u32::try_from(minutes).ok())
            .filter(|minutes| *minutes != 0)
            .ok_or(Fault::Invalid)?;
        let data = announcement_audio(&value)?;
        let member = announcements.submit(recorded_announcements::Edit {
            owner: account.id,
            scope: port.map_or(Scope::Site(site), Scope::Port),
            member,
            minutes,
            data,
        })?;
        let owner = port.map_or_else(
            || "/configuration/site".to_owned(),
            |port| format!("/configuration/ports/{port}"),
        );
        let mut reply = document(api, path);
        reply["_links"]["rpt:announcement"] =
            api.href(&format!("{owner}/telemetry/announcements/{member}/"));
        return Ok(hal(StatusCode::CREATED, &reply, route));
    }
    if !account.permits(Permission::VoiceMessaging, None) {
        return Err(Fault::Forbidden);
    }
    if route.target == Target::VoiceSessions && req.method == Method::GET {
        let active = backend.runtime.observed().active_revision;
        let mailbox = {
            let cached = backend.cached.read().map_err(|_| Fault::Unavailable)?;
            let snapshot = cached.as_deref().ok_or(Fault::Unavailable)?;
            if active.as_deref() != Some(snapshot.revision.as_str()) {
                return Err(Fault::Unavailable);
            }
            let runtime = snapshot
                .views
                .result
                .as_ref()
                .map_err(|_| Fault::Unavailable)?
                .runtime();
            let site = Scope::Site(snapshot.registry.site_id());
            let scope = runtime.scopes.get(&site).ok_or(Fault::Unavailable)?;
            owned_mailbox(&scope.mailboxes, account.id)?.binding.id
        };
        let mut body = document(api, path);
        body["unread_count"] = json!(store.unread(mailbox, now_ms()).map_err(failure)?);
        return Ok(hal(StatusCode::OK, &body, route));
    }
    let (mailbox_id, number, pin_version) = {
        let guard = backend
            .store
            .files
            .try_edit()
            .map_err(|_| Fault::Unavailable)?;
        let selected = Transaction::new(&guard, backend.store.limits)
            .with_write_key(&backend.key)
            .inspect()?;
        let revision = selected.desired.manifest().revision().as_str();
        if backend.runtime.observed().active_revision.as_deref() != Some(revision) {
            return Err(Fault::Unavailable);
        }
        let candidate = selected
            .desired
            .assemble_candidate()
            .map_err(|_| Fault::Invalid)?;
        let site = Scope::Site(candidate.registry().site_id());
        let mailboxes = candidate
            .mailbox_profiles(site)
            .map_err(|_| Fault::Invalid)?;
        let mailbox = owned_mailbox(&mailboxes, account.id)?;
        let pin = selected
            .private
            .credentials()
            .map_err(|_| Fault::Unavailable)?
            .retain(mailbox.binding.id, CredentialSlot::Pin)
            .ok_or(Fault::Forbidden)?;
        (
            mailbox.binding.id,
            mailbox.number.as_str().to_owned(),
            pin.version(),
        )
    };

    if route.target == Target::VoiceSessions {
        let settings = input(req)?;
        if !settings.as_object().is_some_and(|fields| fields.is_empty()) {
            return Err(Fault::Invalid);
        }
        let id = fresh()?;
        sessions.insert(
            account.id,
            Session {
                id,
                mailbox: mailbox_id,
                pin_version,
            },
        );
        let href = format!("{path}{id}/");
        let mut reply = hal(StatusCode::CREATED, &document(api, &href), route);
        reply.headers_mut().insert(
            "location",
            format!("{}{href}", api.mount)
                .parse()
                .map_err(|_| Fault::Invalid)?,
        );
        return Ok(reply);
    }

    let session = sessions.get(&account.id).ok_or(Fault::Forbidden)?;
    if !session.matches(params.session, mailbox_id, pin_version) {
        return Err(Fault::Forbidden);
    }
    let base = format!("/voice-messaging/sessions/{}/", session.id);
    let now = now_ms();

    match (route.target, &req.method) {
        (Target::VoiceSession, &Method::GET) => {
            let rows = store.list(mailbox_id, now).map_err(failure)?;
            let mut data = document(api, path);
            data["number"] = json!(number);
            data["_links"]["rpt:voice-deposits"] = api.href(&format!("{base}deposits/"));
            data["_embedded"]["items"] = Value::Array(
                rows.iter()
                    .map(|message| summary(api, &base, message))
                    .collect(),
            );
            Ok(hal(StatusCode::OK, &data, route))
        }
        (Target::VoiceSession, &Method::DELETE) => {
            sessions.remove(&account.id);
            Ok(Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Vec::new())
                .expect("empty session response"))
        }
        (Target::VoiceDeposits, &Method::GET) => {
            Ok(hal(StatusCode::OK, &document(api, path), route))
        }
        (Target::VoiceDeposits, &Method::POST) => {
            let value = input(req)?;
            let target = value["number"].as_str().ok_or(Fault::Invalid)?;
            let samples = samples(&value["pcm_s16le_8000"])?;
            let destination = {
                let guard = backend
                    .store
                    .files
                    .try_edit()
                    .map_err(|_| Fault::Unavailable)?;
                let selected = Transaction::new(&guard, backend.store.limits)
                    .with_write_key(&backend.key)
                    .inspect()?;
                if backend.runtime.observed().active_revision.as_deref()
                    != Some(selected.desired.manifest().revision().as_str())
                {
                    return Err(Fault::Unavailable);
                }
                let candidate = selected
                    .desired
                    .assemble_candidate()
                    .map_err(|_| Fault::Invalid)?;
                let site = Scope::Site(candidate.registry().site_id());
                let mailboxes = candidate
                    .mailbox_profiles(site)
                    .map_err(|_| Fault::Invalid)?;
                let mailbox = mailboxes
                    .effective
                    .values()
                    .find(|item| item.number.as_str() == target)
                    .ok_or(Fault::Missing)?;
                access.account_authority(mailbox.owner_account.ok_or(Fault::Missing)?)?;
                mailbox.binding.id
            };
            store
                .deposit(destination, mailbox_id, 8000, &samples, now)
                .map_err(failure)?;
            Ok(hal(StatusCode::CREATED, &document(api, path), route))
        }
        (Target::VoiceAudio, &Method::GET) => {
            let bytes = store
                .audio(mailbox_id, params.member.ok_or(Fault::Missing)?, now)
                .map_err(failure)?;
            Ok(Response::builder()
                .header("content-type", "audio/ogg")
                .header("cache-control", "no-store")
                .body(bytes)
                .expect("voice audio response"))
        }
        (Target::VoiceMessage, method) => {
            let id = params.member.ok_or(Fault::Missing)?;
            let message = store
                .list(mailbox_id, now)
                .map_err(failure)?
                .into_iter()
                .find(|message| message.id == id)
                .ok_or(Fault::Missing)?;
            let data = summary(api, &base, &message);
            let tag = validator(path, &session.id.to_string(), &data);
            if *method == Method::GET {
                let mut response = hal(StatusCode::OK, &data, route);
                response
                    .headers_mut()
                    .insert("etag", tag.parse().expect("strong validator"));
                return Ok(response);
            }
            require(&req.headers, &tag)?;
            if *method == Method::DELETE {
                store.delete(mailbox_id, id, now).map_err(failure)?;
                return Ok(Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Vec::new())
                    .expect("empty remove response"));
            }
            let (read, saved) = mutation(req, &data)?;
            let mut updated = message;
            if read && updated.unread {
                store.mark_played(mailbox_id, id, now).map_err(failure)?;
                updated.unread = false;
            }
            if saved && !updated.saved {
                store.save(mailbox_id, id, now).map_err(failure)?;
                updated.saved = true;
            }
            let data = summary(api, &base, &updated);
            let mut response = hal(StatusCode::OK, &data, route);
            response.headers_mut().insert(
                "etag",
                validator(path, &session.id.to_string(), &data)
                    .parse()
                    .expect("strong validator"),
            );
            Ok(response)
        }
        _ => Err(Fault::Method),
    }
}

#[cfg(test)]
mod recording_tests {
    use super::*;

    #[test]
    fn voice_session_requires_one_mailbox_and_the_current_session_identity() {
        use rpt_advanced_core::config::resources::{PortKey, candidate::ResourceBinding};

        let account = fresh().unwrap();
        let scope = Scope::Site(fresh().unwrap());
        let mailbox = |number: &str| PublicMailbox {
            binding: ResourceBinding {
                id: fresh().unwrap(),
                scope,
                kind: Kind::Mailbox,
            },
            number: rpt_advanced_core::link::MailboxId::new(number).unwrap(),
            first_name: "Recorder".into(),
            callsign: "N0TEST".into(),
            owner_account: Some(account),
            announcement_ports: None,
        };
        let selected = mailbox("2742");
        let session = Session {
            id: fresh().unwrap(),
            mailbox: selected.binding.id,
            pin_version: fresh().unwrap(),
        };
        let mut profiles = ScopedMailboxes {
            effective: BTreeMap::from([(PortKey::new("2742"), selected)]),
            warnings: Vec::new(),
        };
        assert_eq!(
            owned_mailbox(&profiles, account).unwrap().binding.id,
            session.mailbox
        );
        assert!(matches!(
            owned_mailbox(&profiles, fresh().unwrap()),
            Err(Fault::Forbidden)
        ));
        assert!(session.matches(Some(session.id), session.mailbox, session.pin_version));
        for (id, binding, version) in [
            (None, session.mailbox, session.pin_version),
            (Some(fresh().unwrap()), session.mailbox, session.pin_version),
            (Some(session.id), fresh().unwrap(), session.pin_version),
            (Some(session.id), session.mailbox, fresh().unwrap()),
        ] {
            assert!(!session.matches(id, binding, version));
        }
        profiles
            .effective
            .insert(PortKey::new("2743"), mailbox("2743"));
        assert!(matches!(
            owned_mailbox(&profiles, account),
            Err(Fault::Forbidden)
        ));
    }

    #[test]
    fn voice_store_errors_keep_distinct_operator_responses() {
        for (problem, response) in [
            (Error::Full, Fault::MailboxFull),
            (Error::Invalid, Fault::Invalid),
            (Error::NotFound, Fault::Missing),
            (Error::Storage, Fault::Storage),
            (Error::Unavailable, Fault::Unavailable),
        ] {
            assert_eq!(failure(problem), response);
        }
    }

    #[test]
    fn announcement_preserves_wideband_detail_and_level_at_48_khz() {
        let tone = |frame: usize| (frame as f32 * std::f32::consts::FRAC_PI_4).sin();
        let payload = STANDARD.encode(
            (0..ANNOUNCEMENT_RATE as usize)
                .flat_map(|frame| ((tone(frame) * 4096.0).round() as i16).to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let encoded = announcement_audio(&json!({"pcm_s16le_48000": payload})).unwrap();
        let decoded =
            crate::voice_storage::decode_clip(&encoded, ANNOUNCEMENT_RATE as usize).unwrap();
        assert_eq!(decoded.rate, ANNOUNCEMENT_RATE);
        assert_eq!(decoded.samples.len(), ANNOUNCEMENT_RATE as usize);
        // At 48 kHz this is a 6 kHz tone. Ignore the codec's startup and tail.
        let stable = &decoded.samples[4_800..43_200];
        let amplitude = stable
            .iter()
            .enumerate()
            .map(|(frame, sample)| tone(frame) * sample)
            .sum::<f32>()
            * 2.0
            / stable.len() as f32;
        assert!((0.10..0.15).contains(&amplitude), "amplitude {amplitude}");
    }

    #[test]
    fn announcement_accepts_the_legacy_rate_and_rejects_ambiguous_or_oversized_pcm() {
        let legacy = STANDARD.encode(vec![0; 1600]);
        let encoded = announcement_audio(&json!({"pcm_s16le_8000": legacy})).unwrap();
        let decoded = crate::voice_storage::decode_clip(&encoded, 4_800).unwrap();
        assert_eq!(decoded.samples.len(), 4_800);
        let too_long = STANDARD.encode(vec![0; 2 * (ANNOUNCEMENT_MAX_FRAMES + 1)]);
        for input in [
            json!({"pcm_s16le_48000": too_long}),
            json!({"pcm_s16le_48000": legacy, "pcm_s16le_8000": legacy}),
            json!({}),
        ] {
            assert!(matches!(announcement_audio(&input), Err(Fault::Invalid)));
        }
    }
}
