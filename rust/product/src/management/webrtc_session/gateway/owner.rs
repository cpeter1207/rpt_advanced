//! Dispatch browser operations only after the station has resolved their scope.
use super::super::{MAX_CANDIDATE_BYTES, MAX_SDP_BYTES, WorkKey, fresh, hal, signaling_text};
use super::{
    Command, Direction, Fault, Grants, Link, Observed, Reply, Route, Session, State, WireKey,
};
use crate::management::{
    AdmittedRequest, Api, Method, Parameters, Response, Route as Resource, StatusCode, Target,
    access::Access, json_response,
};
use std::time::Instant;

const HAL: &str = "application/hal+json";

impl From<WireKey> for WorkKey {
    fn from(key: WireKey) -> Self {
        Self {
            port: key.port.into(),
            session: key.session.into(),
            ice_generation: key.ice_generation,
        }
    }
}

impl WireKey {
    fn expect(self, generation: u64) -> Result<Self, Fault> {
        if self.ice_generation == generation {
            Ok(self)
        } else {
            Err(Fault::Conflict)
        }
    }
}

pub(super) struct Remote {
    pub(super) link: Link,
    pub(super) grants: Grants,
    pub(super) attachments: super::attachments::Attachments,
    last: Option<Observed>,
    revision: u64,
}
impl Remote {
    pub(super) fn new(link: Link) -> Self {
        Self {
            link,
            grants: Grants::default(),
            attachments: Default::default(),
            last: None,
            revision: 0,
        }
    }

    async fn authorize(
        accounts: Option<&std::sync::Arc<Access>>,
        browser: &super::BrowserPrincipal,
        port: super::super::Id,
        direction: Direction,
    ) -> Result<bool, Fault> {
        if let Some(accounts) = accounts {
            let accounts = accounts.clone();
            let browser = browser.clone();
            tokio::task::spawn_blocking(move || {
                hal::authorize(&accounts, &browser, port, direction)
            })
            .await
            .map_err(|_| Fault::Unavailable)??;
        }
        Ok(direction == Direction::Transceive)
    }

    pub(super) async fn refresh(
        &mut self,
        live: &Observed,
        accounts: Option<&std::sync::Arc<Access>>,
    ) -> Result<(), Fault> {
        let changed = self.last.as_ref().is_none_or(|last| {
            last.status_ready != live.status_ready
                || last.active_revision != live.active_revision
                || last.owners != live.owners
        });
        let revision = accounts.map_or(0, |a| a.authority_revision());
        let authority_changed = revision != self.revision;
        for row in self.grants.0.values_mut().filter(|row| !row.closed) {
            let key = row.route.key;
            let stale = !live.status_ready
                || live.active_revision.as_ref() != Some(&row.revision)
                || live.owners.get(&key.port.into()) != Some(&row.route.station_generation)
                || Instant::now() >= row.until;
            let denied = authority_changed
                && Self::authorize(accounts, &row.browser, key.port.into(), row.route.direction)
                    .await
                    .is_err();
            if stale || denied {
                row.closed = true;
                self.attachments.retire(key.session);
                self.link
                    .exchange(&Command::Revalidate {
                        principal: row.principal,
                        port: key.port,
                        listen: false,
                        ptt: false,
                    })
                    .await?
                    .ok()?;
            }
        }
        self.grants.expire(Instant::now());
        self.revision = revision;
        if changed {
            self.link
                .exchange(&Command::Refresh {
                    active: live.into(),
                })
                .await?
                .ok()?;
            self.last = Some(Observed {
                active_revision: live.active_revision.clone(),
                owners: live.owners.clone(),
                status_ready: live.status_ready,
                ..Observed::default()
            });
        }
        Ok(())
    }

    pub(super) fn detach_parent_tails(
        &mut self,
        live: &Observed,
        authority_revision: u64,
    ) -> Option<super::attachments::ParentTails> {
        (self.revision == authority_revision)
            .then(|| self.attachments.detach_parent_tails(&self.grants, live))
    }

    fn broken<T>(&mut self) -> Result<T, Fault> {
        self.link.channel = None;
        Err(Fault::Unavailable)
    }

    async fn session(&mut self, command: Command<'_>) -> Result<Session, Fault> {
        match self.link.exchange(&command).await? {
            Reply::Session(result) => Ok(result),
            Reply::Fault(f) => Err(f),
            _ => self.broken(),
        }
    }

    pub(super) async fn request(
        &mut self,
        req: &AdmittedRequest,
        resource: &Resource,
        params: Parameters<'_>,
        api: &Api,
        live: &Observed,
        access: Option<&std::sync::Arc<Access>>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        let browser = req.browser_principal().ok_or(Fault::Forbidden)?;
        let boot = self.link.station.into();
        let port_id = params.port.ok_or(Fault::Missing)?;
        let port = port_id.uuid();
        let now = Instant::now();
        let (result, status) = if resource.target == Target::WebRtcSessions {
            if req.method != Method::POST {
                return Err(Fault::Method);
            }
            let offer = hal::offer(req.body.as_bytes())?;
            let (_, station_generation) = hal::active_owner(live, port_id)?;
            let ptt = Self::authorize(access, browser, port_id, offer.direction).await?;
            let principal = fresh()?.uuid();
            let result = self
                .session(Command::Offer {
                    principal,
                    port,
                    listen: true,
                    ptt,
                    direction: offer.direction,
                    sdp: signaling_text(&offer.sdp, MAX_SDP_BYTES)?,
                })
                .await?;
            let binding = Route {
                key: result.key,
                binding: result.binding,
                direction: offer.direction,
                station_generation,
                endpoint: None,
            };
            if result.key.port != port
                || matches!(result.state, State::Closed)
                || self
                    .grants
                    .admit(&binding, principal, browser, live, now)
                    .is_err()
            {
                return self.broken();
            }
            (result, StatusCode::CREATED)
        } else {
            if params.boot != Some(boot) {
                return Err(Fault::Gone);
            }
            let session = params.session.ok_or(Fault::Missing)?.uuid();
            let row = self.grants.browser(port, session, browser)?;
            let principal = row.principal;
            let key = row.route.key;
            let binding = row.route.binding;
            let direction = row.route.direction;
            let closed = row.closed;
            let mut expected = key;
            let mut renewing = false;
            let update;
            let command = match (&req.method, resource.target) {
                (&Method::GET, Target::WebRtcSession) => Command::Get {
                    principal,
                    port,
                    session,
                },
                (&Method::DELETE, Target::WebRtcSession) => {
                    key.expect(hal::close_generation(req.target.query())?)?;
                    self.grants.close(key);
                    self.attachments.retire(key.session);
                    Command::Close { principal, key }
                }
                (&Method::PUT, Target::WebRtcSession) => {
                    update = hal::update(req.body.as_bytes())?;
                    if !self.grants.permits(&row.route, live, now) {
                        return Err(Fault::Gone);
                    }
                    let ptt = Self::authorize(access, browser, port_id, direction)
                        .await
                        .inspect_err(|_| {
                            self.grants.close(key);
                            self.attachments.retire(key.session);
                        })?;
                    renewing = true;
                    match update {
                        hal::Update::Renew { ice_generation } => Command::Renew {
                            principal,
                            key: key.expect(ice_generation)?,
                            listen: true,
                            ptt,
                        },
                        hal::Update::Restart {
                            ice_generation,
                            ref sdp,
                        } => {
                            key.expect(ice_generation)?;
                            expected.ice_generation =
                                key.ice_generation.checked_add(1).ok_or(Fault::Conflict)?;
                            Command::Restart {
                                principal,
                                key,
                                listen: true,
                                ptt,
                                sdp: signaling_text(sdp, MAX_SDP_BYTES)?,
                            }
                        }
                    }
                }
                (&Method::GET | &Method::POST, Target::WebRtcCandidates) => {
                    if !self.grants.permits(&row.route, live, now) {
                        return Err(Fault::Gone);
                    }
                    let candidate;
                    let op = if req.method == Method::POST {
                        candidate = hal::candidate(req.body.as_bytes())?;
                        Command::Candidate {
                            principal,
                            key: key.expect(candidate.ice_generation)?,
                            sequence: candidate.sequence,
                            contents: candidate
                                .contents
                                .as_ref()
                                .map(|bytes| signaling_text(bytes, MAX_CANDIDATE_BYTES))
                                .transpose()?,
                        }
                    } else {
                        Command::Candidates {
                            principal,
                            port,
                            session,
                        }
                    };
                    return match self.link.exchange(&op).await? {
                        Reply::Candidates(actual, items) if actual == key => {
                            hal::candidates_reply(api, boot, resource, key.into(), &items)
                        }
                        Reply::Fault(f) => Err(f),
                        _ => self.broken(),
                    };
                }
                _ => return Err(Fault::Method),
            };
            let result = self.session(command).await?;
            if expected != key || matches!(result.state, State::Closed) {
                self.attachments.retire(key.session);
            }
            if !result.matches(expected, binding)
                || ((closed || req.method == Method::DELETE)
                    && !matches!(result.state, State::Closed))
            {
                return self.broken();
            }
            if matches!(result.state, State::Closed) {
                self.grants.close(key);
            } else if renewing {
                self.grants
                    .reauthorize(key, expected, principal, live, now)?;
            }
            (result, StatusCode::OK)
        };
        let key = result.key.into();
        let doc = hal::session_document(api, boot, key, &result.state)?;
        let mut reply = json_response(status, &doc, Some(resource), HAL);
        if status == StatusCode::CREATED {
            reply.headers_mut().insert(
                "location",
                hal::session_location(api, boot, key)
                    .parse()
                    .expect("canonical session location"),
            );
        }
        Ok(reply)
    }
}
