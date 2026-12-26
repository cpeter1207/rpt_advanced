//! Bounded station-side owner. Signaling and worker activation never run in
//! the station scheduler, audio callbacks or the HTTP admission loop.
use super::{
    super::{Id, hal},
    Command, Fault, Link, Observed, Reply,
    owner::Remote,
};
use crate::{
    lifecycle::Engine,
    management::{
        AdmittedRequest, Api, Method, Response, StatusCode, Target, access::Access, error_response,
        json_response,
    },
};
use rptadv_station_ipc::Activations;
use std::{
    net::IpAddr,
    sync::{Arc, Weak},
    thread,
    time::Duration,
};
use tokio::{
    net::UnixStream,
    sync::mpsc,
    time::{Instant as Tick, timeout},
};

struct Socket {
    path: std::path::PathBuf,
    uid: u32,
    pid: i32,
}

pub(crate) struct Setup {
    pub(crate) station: Weak<Engine>,
    pub(crate) bind: IpAddr,
    pub(crate) turn: Option<String>,
}
impl Setup {
    pub(super) fn accepts(&self, link: &Link) -> bool {
        self.bind == link.bind && self.turn == link.turn
    }
}

struct Request {
    admitted: AdmittedRequest,
    present: bool,
    until: Tick,
}

pub(in crate::management) struct Gateway {
    send: Option<mpsc::Sender<Request>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Gateway {
    #[cfg(test)]
    pub(in crate::management) fn disconnected_for_test() -> Self {
        let (send, receive) = mpsc::channel(1);
        drop(receive);
        Self {
            send: Some(send),
            thread: None,
        }
    }

    pub(in crate::management) fn start(
        setup: Setup,
        boot: Id,
        api: Arc<Api>,
        accounts: Option<Arc<Access>>,
    ) -> Result<Self, Fault> {
        Self::on(
            setup,
            boot,
            api,
            accounts,
            Socket {
                path: "/run/rpt-advanced-webrtc-gateway.sock".into(),
                uid: 0,
                pid: 1,
            },
        )
    }

    fn on(
        setup: Setup,
        boot: Id,
        api: Arc<Api>,
        accounts: Option<Arc<Access>>,
        socket: Socket,
    ) -> Result<Self, Fault> {
        super::sdk()?;
        let (send, inbox) = mpsc::channel(8);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Fault::Unavailable)?;
        let supervisor = Supervisor {
            socket,
            setup,
            boot,
            api,
            accounts,
            remote: None,
            tails: tokio::task::JoinSet::new(),
            attempts: Activations::default(),
            retry: Tick::now(),
        };
        let thread = thread::Builder::new()
            .name("rpt-webrtc-ipc".into())
            .spawn(move || {
                runtime.block_on(supervisor.run(inbox));
                runtime.shutdown_background();
            })
            .map_err(|_| Fault::Unavailable)?;
        Ok(Self {
            send: Some(send),
            thread: Some(thread),
        })
    }

    pub(in crate::management) fn enqueue(
        &self,
        admitted: AdmittedRequest,
        present: bool,
    ) -> Option<AdmittedRequest> {
        let request = Request {
            admitted,
            present,
            until: Tick::now() + Duration::from_secs(3),
        };
        self.send
            .as_ref()
            .expect("running WebRTC dispatcher")
            .try_send(request)
            .err()
            .map(|e| e.into_inner().admitted)
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        self.send.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Supervisor {
    socket: Socket,
    setup: Setup,
    boot: Id,
    api: Arc<Api>,
    accounts: Option<Arc<Access>>,
    remote: Option<Remote>,
    tails: tokio::task::JoinSet<()>,
    attempts: Activations,
    retry: Tick,
}

impl Supervisor {
    fn retire(&mut self) {
        self.retry = Tick::now() + Duration::from_secs(1);
        let Some(mut remote) = self.remote.take() else {
            return;
        };
        if !remote.link.parent_routes_eof {
            return;
        }
        let Ok(live) = self.observed() else { return };
        let accounts = self.accounts.clone();
        let revision = accounts.as_ref().map_or(0, |a| a.authority_revision());
        let Some(mut tails) = remote.detach_parent_tails(&live, revision) else {
            return;
        };
        if !tails.retain_current(&live) {
            return;
        }
        // This owns only old local finish tokens. A hung replacement worker
        // cannot stall local cutoffs, and dropping the Supervisor aborts all.
        let station = self.setup.station.clone();
        self.tails.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let Some(station) = station.upgrade() else {
                    break;
                };
                if accounts.as_ref().map_or(0, |a| a.authority_revision()) != revision
                    || !tails.retain_current(&station.modular_observed())
                {
                    break;
                }
            }
        });
    }

    fn observed(&self) -> Result<Observed, Fault> {
        self.setup
            .station
            .upgrade()
            .map(|e| e.modular_observed())
            .ok_or(Fault::Unavailable)
    }

    async fn connect(&mut self, live: &Observed) -> Result<(), Fault> {
        let now = Tick::now();
        if now < self.attempts.earliest(self.retry) {
            return Err(Fault::Unavailable);
        }
        self.attempts.record(now);
        self.retry = now + Duration::from_secs(1);
        let stream = timeout(super::EXCHANGE, UnixStream::connect(&self.socket.path))
            .await
            .map_err(|_| Fault::Unavailable)?
            .map_err(|_| Fault::Unavailable)?;
        let link = Link::configured(
            stream,
            self.socket.uid,
            Some(self.socket.pid),
            self.boot.uuid(),
            live,
            self.setup.bind,
            self.setup.turn.as_deref(),
        )
        .await?;
        if !self.setup.accepts(&link) {
            return Err(Fault::Unavailable);
        }
        self.remote = Some(Remote::new(link));
        Ok(())
    }

    async fn dispatch(&mut self, request: &Request) -> Result<Response<Vec<u8>>, Fault> {
        let req = &request.admitted;
        let api = self.api.clone();
        let (resource, params) = api.lookup(req.target.path())?;
        req.browser_principal().ok_or(Fault::Forbidden)?;
        let port = params.port.ok_or(Fault::Missing)?;
        if req.target.query().is_some() && req.method != Method::DELETE {
            return Err(Fault::Malformed);
        }
        if resource.target == Target::WebRtcSessions {
            if !request.present {
                return Err(Fault::Missing);
            }
            if req.method == Method::GET {
                return Ok(json_response(
                    StatusCode::OK,
                    &hal::collection_document(&api, port),
                    Some(resource),
                    "application/hal+json",
                ));
            }
        } else if params.boot != Some(self.boot) {
            return Err(Fault::Gone);
        }
        let mut live = self.observed()?;
        if self.remote.is_none() {
            if resource.target != Target::WebRtcSessions {
                return Err(Fault::Gone);
            }
            hal::active_owner(&live, port)?;
            self.connect(&live).await?;
            live = self.observed()?;
        }
        let remote = self.remote.as_mut().expect("connected worker");
        remote.refresh(&live, self.accounts.as_ref()).await?;
        remote
            .request(req, resource, params, &api, &live, self.accounts.as_ref())
            .await
    }

    async fn respond(&mut self, request: Request) {
        if !request.admitted.connection.is_alive() {
            return;
        }
        let result = if Tick::now() >= request.until {
            Err(Fault::Unavailable)
        } else {
            match tokio::time::timeout_at(request.until, self.dispatch(&request)).await {
                Ok(result) => result,
                Err(_) => {
                    self.retire();
                    Err(Fault::Unavailable)
                }
            }
        };
        if self
            .remote
            .as_ref()
            .is_some_and(|r| r.link.channel.is_none())
        {
            self.retire()
        }
        let req = request.admitted;
        let reply = result.unwrap_or_else(|fault| {
            let path = req.target.path();
            match self.api.lookup(path) {
                Ok((resource, _)) => error_response(
                    &self.api,
                    &path[self.api.mount.len()..],
                    &resource.profile,
                    fault,
                    Some(resource),
                ),
                Err(e) => error_response(&self.api, "/", "api", e, None),
            }
        });
        req.respond(reply);
    }

    async fn tick(&mut self) -> Result<(), Fault> {
        let live = self.observed()?;
        let remote = self.remote.as_mut().expect("active worker");
        remote.refresh(&live, self.accounts.as_ref()).await?;
        let Reply::Routes(routes) = remote.link.exchange(&Command::Routes {}).await? else {
            return Err(Fault::Unavailable);
        };
        remote
            .attachments
            .sync(
                &mut remote.link,
                &self.setup.station,
                routes.iter().map(|report| &report.route),
                &remote.grants,
                &live,
            )
            .await?;
        remote.attachments.observe(routes);
        Ok(())
    }

    async fn run(mut self, mut inbox: mpsc::Receiver<Request>) {
        let mut due = Tick::now();
        while !inbox.is_closed() {
            tokio::select! {
                biased;
                _=tokio::time::sleep_until(due), if self.remote.is_some()=>{
                    if !matches!(timeout(Duration::from_secs(2),self.tick()).await,Ok(Ok(()))){
                        self.retire();
                    }
                    let idle=self.remote.as_ref().is_none_or(|r|r.grants.0.values().all(|row|row.closed));
                    due=Tick::now()+Duration::from_millis(if idle{250}else{10});
                }
                _=self.tails.join_next(), if !self.tails.is_empty()=>{},
                next=inbox.recv()=>{
                    let Some(request)=next else{break};
                    self.respond(request).await;
                    due=Tick::now();
                }
            }
        }
        self.tails.abort_all();
        while self.tails.join_next().await.is_some() {}
        if let Some(mut remote) = self.remote.take() {
            drop(remote.attachments);
            let _ = remote.link.exchange(&Command::Stop {}).await;
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
