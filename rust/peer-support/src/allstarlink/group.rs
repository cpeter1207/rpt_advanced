//! Bounded account-selection frames for the independent AllStarLink listener.

use super::{
    Authority,
    worker::{EXCHANGE, LIMIT, Worker},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, io::ErrorKind, num::NonZeroU64, sync::Arc};
use uuid::Uuid;

mod inbound;
pub use inbound::{ApprovedMedia, InboundCaller, InboundOffer, InboundTurn, StationMediaOffer};

/// The station keeps the exact table used to authorize each new call.
pub struct ListenerAccount {
    /// One exact controller authority, including the registered generation.
    pub authority: Authority,
    /// Minimum, initial and maximum in milliseconds.
    pub jitter_ms: [u32; 3],
    /// Per-remote codec orders, with the empty key as default.
    pub codecs: BTreeMap<String, Arc<[String]>>,
}

/// A complete bounded selection ready for one grouped transaction.
pub struct Selection {
    ticket: NonZeroU64,
    basis: Option<NonZeroU64>,
    rows: BTreeMap<Uuid, ListenerAccount>,
    body: Value,
}

impl Selection {
    /// Prepare and bound the full wire frame before touching the live worker.
    pub fn new(
        ticket: NonZeroU64,
        basis: Option<NonZeroU64>,
        accounts: impl IntoIterator<Item = ListenerAccount>,
    ) -> io::Result<Self> {
        let mut rows = BTreeMap::new();
        let mut external = serde_json::Map::new();
        for row in accounts {
            let a = row.authority;
            let key = Uuid::from_bytes(a.station);
            let policy = row
                .codecs
                .iter()
                .map(|(key, order)| (key, json!(&**order)))
                .collect::<BTreeMap<_, _>>();
            let record = json!({"node":a.wire,"port":a.port,"account_id":Uuid::from_bytes(a.account),
                "generation":a.generation,"jitter_ms":row.jitter_ms,"codecs":policy});
            external.insert(key.to_string(), record);
            if rows.insert(key, row).is_some() {
                return Err(ErrorKind::InvalidInput.into());
            }
        }
        let body = json!({"ticket":ticket,"phase":"apply","basis":basis.map_or(0,NonZeroU64::get),"rows":external});
        // All four UUIDs have a fixed canonical width.
        let nil = Uuid::nil();
        let grant = json!({"station":nil,"worker":nil,"request_id":nil,"listener_id":nil});
        let mut buffer = [0u8; LIMIT as usize];
        serde_json::to_writer(
            &mut buffer[..],
            &json!({"grant":grant,"op":{"transition":body}}),
        )
        .map_err(|_| ErrorKind::InvalidInput)?;
        Ok(Self {
            ticket,
            basis,
            rows,
            body,
        })
    }
}

impl Selection {
    /// Candidate transaction frame; a listener adds its authenticated worker grant.
    pub fn body(&self) -> &Value {
        &self.body
    }

    /// Candidate transaction identity as selected by Product.
    pub fn ticket(&self) -> NonZeroU64 {
        self.ticket
    }

    /// Last committed transaction, or none for a fresh listener.
    pub fn basis(&self) -> Option<NonZeroU64> {
        self.basis
    }

    /// Account expected for a caller offered to the host by the listener.
    pub fn account(&self, station: &Uuid) -> Option<&ListenerAccount> {
        self.rows.get(station)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU16;

    fn number(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).unwrap()
    }

    fn row() -> ListenerAccount {
        ListenerAccount {
            authority: Authority {
                station: [1; 16],
                account: [2; 16],
                generation: number(3),
                wire: number(524951),
                port: NonZeroU16::new(4569).unwrap(),
            },
            jitter_ms: [40, 80, 160],
            codecs: BTreeMap::from([
                (String::new(), Arc::from(["ulaw".to_owned()])),
                (
                    "55553".to_owned(),
                    Arc::from(["opus".to_owned(), "ulaw".to_owned()]),
                ),
            ]),
        }
    }

    #[test]
    fn frames_preserve_exact_authority_and_current_basis() {
        let station = Uuid::from_bytes(row().authority.station).to_string();
        let selection = Selection::new(number(5), Some(number(4)), [row()]).unwrap();
        assert_eq!(selection.body()["phase"], "apply");
        assert_eq!(selection.body()["ticket"], 5);
        assert_eq!(selection.body()["basis"], 4);
        assert_eq!(
            selection.body()["rows"][station],
            json!({"node":524951,"port":4569,"account_id":Uuid::from_bytes([2;16]),
                "generation":3,"jitter_ms":[40,80,160],
                "codecs":{"":["ulaw"],"55553":["opus","ulaw"]}})
        );
        let empty = Selection::new(number(1), None, []).unwrap();
        assert_eq!(
            empty.body(),
            &json!({"ticket":1,"phase":"apply","basis":0,"rows":{}})
        );
    }

    #[test]
    fn ambiguous_or_out_of_frame_account_selections_fail_before_io() {
        assert!(Selection::new(number(5), None, [row(), row()]).is_err());
        let mut oversize = row();
        oversize
            .codecs
            .insert(String::new(), Arc::from(["a".repeat(8192)]));
        assert!(Selection::new(number(5), None, [oversize]).is_err());
    }
}

#[cfg(test)]
mod exchange_tests {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};
    use tokio::net::UnixStream;

    #[tokio::test]
    async fn authenticates_an_empty_listener_and_confirms_withdrawal() {
        let (client, worker) = UnixStream::pair().unwrap();
        let station = Uuid::from_bytes([3; 16]);
        let worker_id = Uuid::from_bytes([4; 16]);
        let server = async move {
            let mut worker = Channel::<LIMIT>::negotiate(worker, service_uid())
                .await
                .unwrap();
            worker.send(&json!({"worker":worker_id})).await.unwrap();
            let prepared = worker.receive().await.unwrap();
            let grant = &prepared["grant"];
            assert_eq!(prepared, json!({"grant":grant,"op":"prepare_group"}));
            assert_eq!(grant["station"], json!(station));
            assert_eq!(grant["worker"], json!(worker_id));
            for key in ["request_id", "listener_id"] {
                assert!(
                    !Uuid::parse_str(grant[key].as_str().unwrap())
                        .unwrap()
                        .is_nil()
                );
            }
            worker
                .send(&json!({"state":"prepared","grant":grant}))
                .await
                .unwrap();
            assert_eq!(
                worker.receive().await.unwrap(),
                json!({"grant":grant,"op":"activate"})
            );
            worker
                .send(&json!({"state":"active","grant":grant,"registration":"off"}))
                .await
                .unwrap();
            assert_eq!(
                worker.receive().await.unwrap(),
                json!({"grant":grant,"op":"observe"})
            );
            worker
                .send(&json!({"state":"active","grant":grant,"registration":"off"}))
                .await
                .unwrap();
            assert_eq!(
                worker.receive().await.unwrap(),
                json!({"grant":grant,"op":"withdraw"})
            );
            worker
                .send(&json!({"state":"withdrawn","grant":grant}))
                .await
                .unwrap();
        };
        let caller = async move {
            let listener = Listener::handshake(
                client,
                service_uid(),
                std::process::id().try_into().unwrap(),
                station,
            )
            .await
            .unwrap();
            assert_eq!(listener.incarnation(), worker_id);
            let listener = listener.observe().await.unwrap();
            assert_eq!(listener.incarnation(), worker_id);
            listener.withdraw().await.unwrap();
        };
        tokio::join!(server, caller);
    }

    #[tokio::test]
    async fn listener_refuses_a_different_local_identity_or_worker_role() {
        let (client, _worker) = UnixStream::pair().unwrap();
        let station = Uuid::from_bytes([3; 16]);
        let pid: i32 = std::process::id().try_into().unwrap();
        let result = Listener::handshake(client, service_uid(), pid + 1, station).await;
        assert!(matches!(result, Err(e) if e.kind() == ErrorKind::PermissionDenied));

        let (client, worker) = UnixStream::pair().unwrap();
        let server = async move {
            let mut worker = Channel::<LIMIT>::negotiate(worker, service_uid())
                .await
                .unwrap();
            worker
                .send(&json!({"worker":Uuid::from_bytes([4; 16]), "role":"dial"}))
                .await
                .unwrap();
        };
        let caller = async move {
            let result = Listener::handshake(client, service_uid(), pid, station).await;
            assert!(matches!(result, Err(e) if e.kind() == ErrorKind::InvalidData));
        };
        tokio::join!(server, caller);
    }
}

use tokio::{net::UnixStream, time::timeout};

/// One authenticated, ordered listener grant retained by the host.
pub struct Listener {
    worker: Worker,
    current: Option<Selection>,
    pending: Option<Pending>,
    call_sequence: u64,
}

impl Listener {
    /// Connect to the packaged socket activated by systemd. The kernel must
    /// report the root/PID 1 listener before the station sends any account data.
    pub async fn connect(station: Uuid) -> io::Result<Self> {
        timeout(EXCHANGE, async {
            let stream = UnixStream::connect("/run/rpt-advanced-asl-gateway.sock").await?;
            Self::handshake(stream, 0, 1, station).await
        })
        .await?
    }

    /// Connect the normal authenticated grouped actor to a synthetic fixture endpoint.
    #[cfg(feature = "allstarlink-fixture")]
    pub async fn connect_fixture(
        station: Uuid,
        path: &std::path::Path,
        uid: u32,
        pid: i32,
    ) -> io::Result<Self> {
        timeout(EXCHANGE, async {
            Self::handshake(UnixStream::connect(path).await?, uid, pid, station).await
        })
        .await?
    }

    async fn handshake(stream: UnixStream, uid: u32, pid: i32, station: Uuid) -> io::Result<Self> {
        let mut worker = Worker::authenticate(stream, uid, pid, station, None).await?;
        worker.grant["listener_id"] = json!(Uuid::new_v4());
        worker.send("prepare_group").await?;
        worker.receipt("prepared").await?;
        worker.send("activate").await?;
        require_active(&mut worker).await?;
        Ok(Self {
            worker,
            current: None,
            pending: None,
            call_sequence: 0,
        })
    }

    /// The authenticated worker process, not a station or endpoint identifier.
    pub fn incarnation(&self) -> Uuid {
        self.worker.incarnation
    }

    /// Refresh the exact listener grant without changing its selected routes.
    /// The caller must retire the listener if the exchange fails or is cancelled.
    pub async fn observe(mut self) -> io::Result<Self> {
        timeout(EXCHANGE, async {
            self.worker.send("observe").await?;
            require_active(&mut self.worker).await
        })
        .await??;
        Ok(self)
    }

    /// Apply a live playout edit on one already-issued leg. This consumes the
    /// sole ordered group owner while waiting; an uncertain exchange retires
    /// the socket and is never replayed. Exact native refusal retains it.
    pub async fn edit_playout(
        mut self,
        endpoint: Uuid,
        sequence: NonZeroU64,
        id: NonZeroU64,
        jitter_ms: [u32; 3],
    ) -> io::Result<(Self, bool)> {
        let [minimum, initial, maximum] = jitter_ms;
        if endpoint.is_nil()
            || sequence.get() > self.call_sequence
            || minimum > initial
            || initial > maximum
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        let edit = json!({"endpoint":endpoint,"sequence":sequence,"id":id,"jitter_ms":jitter_ms});
        let grant = &self.worker.grant;
        let channel = &mut self.worker.channel;
        let applied = timeout(EXCHANGE, async {
            channel
                .send(&json!({"grant":grant,"op":{"playout":edit}}))
                .await?;
            let reply = channel.receive().await?;
            if reply == json!({"grant":grant,"state":"applied","playout":edit}) {
                return Ok::<_, io::Error>(true);
            }
            if reply == json!({"grant":grant,"state":"refused","playout":edit}) {
                return Ok(false);
            }
            Err(ErrorKind::InvalidData.into())
        })
        .await??;
        Ok((self, applied))
    }

    /// Close the listener grant only after the worker confirms its withdrawal.
    pub async fn withdraw(self) -> io::Result<()> {
        self.worker.withdraw().await
    }
}

#[cfg(test)]
mod transaction_tests {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};

    #[tokio::test]
    async fn publishes_the_exact_candidate_and_reverses_a_refused_replacement() {
        let (client, worker) = UnixStream::pair().unwrap();
        let uid = service_uid();
        let pid = std::process::id().try_into().unwrap();
        let grant = json!({"test":"worker grant"});
        let mut worker = {
            let (client, worker) = tokio::join!(
                Channel::<LIMIT>::connect(client, uid, Some(pid)),
                Channel::<LIMIT>::negotiate(worker, uid)
            );
            (client.unwrap(), worker.unwrap())
        };
        let listener = Listener {
            worker: Worker {
                channel: worker.0,
                grant: grant.clone(),
                incarnation: Uuid::from_bytes([4; 16]),
            },
            current: None,
            pending: None,
            call_sequence: 0,
        };
        let server = async move {
            for (ticket, phase, result) in [
                (1, "apply", "applied"),
                (1, "publish", "published"),
                (1, "finish", "finished"),
                (2, "apply", "refused"),
                (2, "reverse", "reversed"),
            ] {
                let body = worker.1.receive().await.unwrap();
                let step = &body["op"]["transition"];
                assert_eq!(body["grant"], grant);
                assert_eq!(step["phase"], phase);
                assert_eq!(step["ticket"], ticket);
                if phase == "apply" {
                    assert_eq!(step["basis"], ticket - 1);
                }
                worker
                    .1
                    .send(&json!({"grant":grant,"state":result,"ticket":ticket}))
                    .await
                    .unwrap();
            }
        };
        let caller = async move {
            let number = |value| NonZeroU64::new(value).unwrap();
            let first = Selection::new(number(1), None, []).unwrap();
            let (listener, applied) = listener.apply(first).await.unwrap();
            assert!(applied && listener.selected().is_none());
            let listener = listener.publish(number(1)).await.unwrap();
            assert!(listener.selected().is_none());
            let listener = listener.finish(number(1)).await.unwrap();
            assert_eq!(listener.selected().unwrap().ticket(), number(1));
            let second = Selection::new(number(2), Some(number(1)), []).unwrap();
            let (listener, applied) = listener.apply(second).await.unwrap();
            assert!(!applied && listener.selected().is_none());
            let listener = listener.reverse(number(2)).await.unwrap();
            assert_eq!(listener.selected().unwrap().ticket(), number(1));
        };
        timeout(EXCHANGE, async {
            tokio::join!(server, caller);
        })
        .await
        .unwrap();
    }
}

struct Pending {
    selection: Selection,
    phase: Phase,
}

#[derive(PartialEq, Eq)]
enum Phase {
    Refused,
    Applied,
    Published,
}

impl Listener {
    /// The selected accounts are visible only after exact completion or reversal.
    pub fn selected(&self) -> Option<&Selection> {
        self.current.as_ref().filter(|_| self.pending.is_none())
    }

    /// Prepare a worker-side candidate without retiring incumbent memberships.
    /// An explicit refusal still requires reversal; an uncertain reply drops
    /// the grant, not an automatic retry on the old connection.
    pub async fn apply(mut self, selection: Selection) -> io::Result<(Self, bool)> {
        if self.pending.is_some()
            || selection.basis() != self.current.as_ref().map(Selection::ticket)
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        let applied = self.transition(selection.body(), "applied").await?;
        let phase = if applied {
            Phase::Applied
        } else {
            Phase::Refused
        };
        self.pending = Some(Pending { selection, phase });
        Ok((self, applied))
    }

    /// Confirm candidate publication while leaving incoming admission fenced.
    pub async fn publish(mut self, ticket: NonZeroU64) -> io::Result<Self> {
        self.step(ticket, Some(Phase::Applied), "publish", "published")
            .await?;
        self.pending.as_mut().unwrap().phase = Phase::Published;
        Ok(self)
    }

    /// Retire the prior membership once Product has committed the candidate.
    pub async fn finish(mut self, ticket: NonZeroU64) -> io::Result<Self> {
        self.step(ticket, Some(Phase::Published), "finish", "finished")
            .await?;
        self.current = self.pending.take().map(|pending| pending.selection);
        Ok(self)
    }

    /// Confirm restoration of the previous membership before lifting its fence.
    pub async fn reverse(mut self, ticket: NonZeroU64) -> io::Result<Self> {
        self.step(ticket, None, "reverse", "reversed").await?;
        self.pending = None;
        Ok(self)
    }

    async fn step(
        &mut self,
        ticket: NonZeroU64,
        required: Option<Phase>,
        phase: &str,
        success: &str,
    ) -> io::Result<()> {
        if !self.pending.as_ref().is_some_and(|pending| {
            pending.selection.ticket() == ticket
                && required.is_none_or(|phase| pending.phase == phase)
        }) {
            return Err(ErrorKind::InvalidInput.into());
        }
        if !self
            .transition(&json!({"ticket":ticket,"phase":phase}), success)
            .await?
        {
            return Err(io::Error::other(
                "AllStarLink worker refused the selected transition",
            ));
        }
        Ok(())
    }

    async fn transition(&mut self, body: &Value, success: &str) -> io::Result<bool> {
        let grant = &self.worker.grant;
        let result = timeout(EXCHANGE, async {
            self.worker
                .channel
                .send(&json!({"grant":grant,"op":{"transition":body}}))
                .await?;
            self.worker.channel.receive().await
        })
        .await??;
        let ticket = &body["ticket"];
        if result == json!({"grant":grant,"state":success,"ticket":ticket}) {
            return Ok(true);
        }
        if result == json!({"grant":grant,"state":"refused","ticket":ticket}) {
            return Ok(false);
        }
        Err(ErrorKind::InvalidData.into())
    }
}

async fn require_active(worker: &mut Worker) -> io::Result<()> {
    if worker.channel.receive().await?
        != json!({"state":"active","grant":worker.grant,"registration":"off"})
    {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(())
}

#[cfg(test)]
mod staged_inbound_test {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};
    use std::{cell::Cell, num::NonZeroU16};

    struct PendingMedia<'a> {
        endpoint: Uuid,
        dropped: &'a Cell<bool>,
    }

    impl Drop for PendingMedia<'_> {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    #[tokio::test]
    async fn an_inbound_offer_is_scoped_to_the_current_port_and_can_be_refused() {
        fixture(Case::Deny).await;
    }

    #[tokio::test]
    async fn an_approved_inbound_offer_uses_exact_station_media_fields() {
        fixture(Case::Approve).await;
    }

    #[tokio::test]
    async fn authenticated_attachment_refusal_preserves_the_listener() {
        fixture(Case::DescriptorRefused).await;
    }

    #[tokio::test]
    async fn late_local_proof_change_drops_pending_media_and_retires_the_listener() {
        fixture(Case::StaleAfterAttach).await;
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Case {
        Deny,
        Approve,
        DescriptorRefused,
        StaleAfterAttach,
        BadReady,
        BadOffer,
        InvalidCaller(&'static str),
        BadDeny,
        StaleBeforeAllow,
        RefusedBeforeAnswer,
        StaleBeforeDescriptor,
        BadAttach,
    }

    #[tokio::test]
    async fn inbound_refusal_and_failure_boundaries_are_exact() {
        use Case::*;
        for case in [
            BadReady,
            BadOffer,
            InvalidCaller(""),
            InvalidCaller("555x3"),
            InvalidCaller("1234567890123456789012345678901234567890123456789012345678901234"),
            BadDeny,
            StaleBeforeAllow,
            RefusedBeforeAnswer,
            StaleBeforeDescriptor,
            BadAttach,
        ] {
            fixture(case).await;
        }
    }

    async fn assert_control_closed(server: &mut Channel<LIMIT>) {
        let closed = timeout(EXCHANGE, server.receive())
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(closed.kind(), ErrorKind::UnexpectedEof);
    }

    async fn fixture(case: Case) {
        use Case::*;
        let direct_deny = matches!(case, Deny | BadDeny);
        let retry = matches!(
            case,
            DescriptorRefused | StaleBeforeAllow | RefusedBeforeAnswer
        );
        let (client, server) = UnixStream::pair().unwrap();
        let uid = service_uid();
        let pid = std::process::id().try_into().unwrap();
        let (client, server) = tokio::join!(
            Channel::<LIMIT>::connect(client, uid, Some(pid)),
            Channel::<LIMIT>::negotiate(server, uid)
        );
        let mut server = server.unwrap();
        let station = Uuid::from_bytes([9; 16]);
        let worker_id = Uuid::from_bytes([4; 16]);
        let grant = json!({"listener":"fixture","station":station});
        let authority = Authority {
            station: *station.as_bytes(),
            generation: NonZeroU64::new(3).unwrap(),
            account: [8; 16],
            wire: NonZeroU64::new(524951).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        };
        let ticket = NonZeroU64::new(7).unwrap();
        let listener = Listener {
            worker: Worker {
                channel: client.unwrap(),
                grant: grant.clone(),
                incarnation: worker_id,
            },
            current: Some(
                Selection::new(
                    ticket,
                    None,
                    [ListenerAccount {
                        authority,
                        jitter_ms: [20, 40, 80],
                        codecs: BTreeMap::from([(
                            String::new(),
                            Arc::from([String::from("ulaw")]),
                        )]),
                    }],
                )
                .unwrap(),
            ),
            pending: None,
            call_sequence: 0,
        };
        let expires = NonZeroU64::new(10_000).unwrap();
        let worker = async move {
            let request = server.receive().await.unwrap();
            let endpoint = request["op"]["listen"]["endpoint"].clone();
            assert_eq!(
                request,
                json!({"grant":grant,"op":{"listen":{"endpoint":endpoint,"sequence":1,
                    "expires":expires,"ticket":ticket,"lease":"shared","events":"asl-v2","text":"asl-radio-ingress-v1"}}})
            );
            let mut receipt = json!({"grant":grant,"endpoint":endpoint,"sequence":1,
                "ticket":ticket,"lease":"shared","state":"listening"});
            if case == BadReady {
                receipt["sequence"] = json!(2);
                server.send(&receipt).await.unwrap();
                assert_control_closed(&mut server).await;
                return;
            }
            server.send(&receipt).await.unwrap();
            let mut offer = receipt.clone();
            offer["state"] = json!("authorize");
            offer["port_id"] = json!(station);
            offer["remote"] = json!(match case {
                InvalidCaller(label) => label,
                _ => "55553",
            });
            offer["source"] = json!("127.0.0.1");
            if case == BadOffer {
                offer["ticket"] = json!(8);
            }
            server.send(&offer).await.unwrap();
            if matches!(case, BadOffer | InvalidCaller(_)) {
                assert_control_closed(&mut server).await;
                return;
            }
            let deny_on_wire = direct_deny || case == StaleBeforeAllow;
            offer["state"] = json!(if deny_on_wire { "deny" } else { "allow" });
            assert_eq!(server.receive().await.unwrap(), offer);
            if !deny_on_wire && case != RefusedBeforeAnswer {
                let mut refused = receipt.clone();
                refused["state"] = json!("refused");
                receipt["state"] = json!("answered");
                receipt["port_id"] = json!(station);
                receipt["codec"] = json!("ulaw");
                receipt["rate"] = json!(8000);
                receipt["origin_ns"] = json!(90);
                receipt["events"] = json!("asl-v2");
                receipt["text"] = json!("asl-radio-ingress-v1");
                server.send(&receipt).await.unwrap();
                if case == StaleBeforeDescriptor {
                    assert_control_closed(&mut server).await;
                    return;
                }
                receipt["state"] = json!("attached");
                if case == DescriptorRefused {
                    receipt = refused;
                } else if case == BadAttach {
                    receipt["rate"] = json!(16000);
                }
            } else {
                receipt["state"] = json!("refused");
                if case == BadDeny {
                    receipt["lease"] = json!("foreign");
                }
            }
            server.send(&receipt).await.unwrap();
            if matches!(case, StaleAfterAttach | BadAttach | BadDeny) {
                assert_control_closed(&mut server).await;
            } else if retry {
                let next = server.receive().await.unwrap();
                let listen = &next["op"]["listen"];
                assert_eq!(listen["sequence"], 2);
                server
                    .send(&json!({"grant":grant,"endpoint":listen["endpoint"],
                    "sequence":2,"ticket":ticket,"lease":"shared","state":"refused"}))
                    .await
                    .unwrap();
            }
        };
        let host = async move {
            let polled = listener.poll_inbound(expires).await;
            if matches!(case, BadReady | BadOffer | InvalidCaller(_)) {
                let Err(error) = polled else {
                    panic!("{case:?}: malformed turn cannot return a listener");
                };
                assert_eq!(error.kind(), ErrorKind::InvalidData, "{case:?}");
                return;
            }
            let InboundTurn::Offered(offer) = polled.unwrap() else {
                panic!("{case:?}: expected a scoped offer");
            };
            assert_eq!(offer.caller().authority, authority);
            assert_eq!(offer.caller().remote, "55553");
            assert_eq!(
                offer.caller().source,
                "127.0.0.1".parse::<std::net::IpAddr>().unwrap()
            );
            let listener = if !direct_deny {
                let mut checks = 0;
                let created = Cell::new(false);
                let dropped = Cell::new(false);
                let result = offer
                    .approve(
                        || {
                            checks += 1;
                            checks
                                <= match case {
                                    StaleBeforeAllow => 0,
                                    StaleBeforeDescriptor => 1,
                                    StaleAfterAttach => 2,
                                    _ => 3,
                                }
                        },
                        || 100,
                        |_, offer| {
                            assert_eq!(offer.station, station);
                            assert_eq!(offer.worker, worker_id);
                            assert!(!offer.endpoint.is_nil());
                            assert_eq!(offer.generation.get(), 1);
                            assert_eq!(offer.rate, 8000);
                            created.set(true);
                            Ok(PendingMedia {
                                endpoint: offer.endpoint,
                                dropped: &dropped,
                            })
                        },
                    )
                    .await;
                if matches!(case, StaleBeforeDescriptor | StaleAfterAttach | BadAttach) {
                    let Err(error) = result else {
                        panic!("{case:?}: uncertain receipt cannot return a listener");
                    };
                    let (kind, expected_checks, pending) = match case {
                        StaleBeforeDescriptor => (ErrorKind::PermissionDenied, 2, false),
                        StaleAfterAttach => (ErrorKind::PermissionDenied, 3, true),
                        BadAttach => (ErrorKind::InvalidData, 2, true),
                        _ => unreachable!(),
                    };
                    assert_eq!(error.kind(), kind, "{case:?}");
                    assert_eq!(checks, expected_checks, "{case:?}");
                    assert_eq!(
                        (created.get(), dropped.get()),
                        (pending, pending),
                        "{case:?}"
                    );
                    return;
                }
                let (listener, accepted) = result.unwrap();
                if retry {
                    let pending = case == DescriptorRefused;
                    assert_eq!(
                        (created.get(), dropped.get()),
                        (pending, pending),
                        "{case:?}"
                    );
                    assert!(accepted.is_none(), "{case:?}");
                    let InboundTurn::Idle(listener) = listener.poll_inbound(expires).await.unwrap()
                    else {
                        panic!("{case:?}: an exact refusal must preserve the listener");
                    };
                    assert_eq!(listener.selected().unwrap().ticket(), ticket);
                    return;
                }
                let accepted = accepted.expect("accepted route");
                assert!(!accepted.handle.endpoint.is_nil());
                assert!(!dropped.get());
                assert_eq!(
                    (accepted.codec.as_str(), accepted.rate, accepted.origin_ns),
                    ("ulaw", 8000, 90)
                );
                listener
            } else {
                let result = offer.deny().await;
                if case == BadDeny {
                    let Err(error) = result else {
                        panic!("{case:?}: uncertain denial cannot return a listener");
                    };
                    assert_eq!(error.kind(), ErrorKind::InvalidData);
                    return;
                }
                result.unwrap()
            };
            assert_eq!(listener.selected().unwrap().ticket(), ticket);
        };
        tokio::join!(worker, host);
    }
}

#[cfg(test)]
mod playout_tests {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};

    #[tokio::test]
    async fn scoped_playout_refusal_retains_owner_but_mismatched_receipt_is_terminal() {
        let (station, remote) = UnixStream::pair().unwrap();
        let uid = service_uid();
        let pid = std::process::id().try_into().unwrap();
        let (station, remote) = tokio::join!(
            Channel::<LIMIT>::connect(station, uid, Some(pid)),
            Channel::<LIMIT>::negotiate(remote, uid)
        );
        let mut remote = remote.unwrap();
        let grant =
            json!({"listener_id":Uuid::from_bytes([1;16]),"station":Uuid::from_bytes([2;16])});
        let endpoint = Uuid::from_bytes([3; 16]);
        let sequence = NonZeroU64::new(7).unwrap();
        let mut listener = Listener {
            worker: Worker {
                channel: station.unwrap(),
                grant: grant.clone(),
                incarnation: Uuid::from_bytes([4; 16]),
            },
            current: None,
            pending: None,
            call_sequence: sequence.get(),
        };
        let server = async {
            for (id, state) in [(1, "refused"), (2, "applied"), (3, "wrong")] {
                let playout =
                    json!({"endpoint":endpoint,"sequence":sequence,"id":id,"jitter_ms":[20,40,80]});
                assert_eq!(
                    remote.receive().await.unwrap(),
                    json!({"grant":grant,"op":{"playout":playout}})
                );
                let mut reply = json!({"grant":grant,"state":state,"playout":playout});
                if state == "wrong" {
                    reply["state"] = json!("applied");
                    reply["playout"]["id"] = json!(78);
                }
                remote.send(&reply).await.unwrap();
            }
            assert!(
                remote.receive().await.is_err(),
                "unknown receipt left the owner open"
            );
        };
        let edits = async move {
            for (id, expected) in [(1, false), (2, true)] {
                let (same, applied) = listener
                    .edit_playout(
                        endpoint,
                        sequence,
                        NonZeroU64::new(id).unwrap(),
                        [20, 40, 80],
                    )
                    .await
                    .unwrap();
                assert_eq!(applied, expected);
                listener = same;
            }
            assert!(
                matches!(listener.edit_playout(endpoint,sequence,NonZeroU64::new(3).unwrap(),[20,40,80]).await,Err(e) if e.kind()==ErrorKind::InvalidData)
            );
        };
        tokio::join!(server, edits);
    }
}

#[cfg(test)]
mod listener_boundary_tests {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};

    async fn pair() -> (Listener, Channel<LIMIT>) {
        let (station, remote) = UnixStream::pair().unwrap();
        let uid = service_uid();
        let pid = std::process::id().try_into().unwrap();
        let (station, remote) = tokio::join!(
            Channel::<LIMIT>::connect(station, uid, Some(pid)),
            Channel::<LIMIT>::negotiate(remote, uid)
        );
        let listener = Listener {
            worker: Worker {
                channel: station.unwrap(),
                grant: json!({"test": "listener transaction"}),
                incarnation: Uuid::from_bytes([4; 16]),
            },
            current: None,
            pending: None,
            call_sequence: 1,
        };
        (listener, remote.unwrap())
    }

    #[tokio::test]
    async fn invalid_playout_scope_or_bounds_never_reach_the_listener() {
        let endpoint = Uuid::from_bytes([3; 16]);
        for (id, sequence, jitter) in [
            (Uuid::nil(), 1, [20, 40, 80]),
            (endpoint, 2, [20, 40, 80]),
            (endpoint, 1, [50, 40, 80]),
            (endpoint, 1, [20, 90, 80]),
        ] {
            let (listener, mut remote) = pair().await;
            let result = listener
                .edit_playout(
                    id,
                    NonZeroU64::new(sequence).unwrap(),
                    NonZeroU64::MIN,
                    jitter,
                )
                .await;
            assert!(matches!(result, Err(e) if e.kind() == ErrorKind::InvalidInput));
            assert!(remote.receive_frame().await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn publication_requires_the_exact_applied_ticket_and_receipt() {
        let one = NonZeroU64::MIN;
        let two = NonZeroU64::new(2).unwrap();
        let (listener, mut remote) = pair().await;
        let foreign = Selection::new(two, Some(one), []).unwrap();
        assert!(
            matches!(listener.apply(foreign).await, Err(e) if e.kind() == ErrorKind::InvalidInput)
        );
        assert!(remote.receive_frame().await.unwrap().is_none());

        for (case, expected) in [
            ("second apply", ErrorKind::InvalidInput),
            ("wrong ticket", ErrorKind::InvalidInput),
            ("premature finish", ErrorKind::InvalidInput),
            ("refused", ErrorKind::Other),
            ("stale", ErrorKind::InvalidData),
        ] {
            let (listener, mut remote) = pair().await;
            let grant = listener.worker.grant.clone();
            let worker = async {
                let apply = remote.receive().await.unwrap();
                assert_eq!(apply["op"]["transition"]["phase"], "apply");
                remote
                    .send(&json!({"grant":grant,"state":"applied","ticket":1}))
                    .await
                    .unwrap();
                if matches!(case, "refused" | "stale") {
                    let publish = remote.receive().await.unwrap();
                    assert_eq!(
                        publish["op"]["transition"],
                        json!({"ticket":1,"phase":"publish"})
                    );
                    let response = if case == "stale" {
                        json!({"grant":grant,"state":"published","ticket":2})
                    } else {
                        json!({"grant":grant,"state":"refused","ticket":1})
                    };
                    remote.send(&response).await.unwrap();
                }
                assert!(remote.receive_frame().await.unwrap().is_none());
            };
            let caller = async {
                let (listener, applied) = listener
                    .apply(Selection::new(one, None, []).unwrap())
                    .await
                    .unwrap();
                assert!(applied);
                let result = match case {
                    "second apply" => listener
                        .apply(Selection::new(two, None, []).unwrap())
                        .await
                        .map(|_| ()),
                    "wrong ticket" => listener.publish(two).await.map(|_| ()),
                    "premature finish" => listener.finish(one).await.map(|_| ()),
                    _ => listener.publish(one).await.map(|_| ()),
                };
                assert_eq!(result.unwrap_err().kind(), expected, "{case}");
            };
            timeout(EXCHANGE, async {
                tokio::join!(worker, caller);
            })
            .await
            .unwrap();
        }
    }
}

#[cfg(test)]
mod handshake_state_tests {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};

    #[tokio::test]
    async fn listener_never_activates_without_a_current_station_and_exact_receipts() {
        let pid = i32::try_from(std::process::id()).unwrap();
        let (client, _worker) = UnixStream::pair().unwrap();
        assert!(matches!(
            Listener::handshake(client, service_uid(), pid, Uuid::nil()).await,
            Err(error) if error.kind() == ErrorKind::InvalidInput
        ));

        for invalid_prepare in [true, false] {
            let (client, worker) = UnixStream::pair().unwrap();
            let station = Uuid::new_v4();
            let worker_id = Uuid::new_v4();
            let server = async move {
                let mut worker = Channel::<LIMIT>::negotiate(worker, service_uid())
                    .await
                    .unwrap();
                worker.send(&json!({"worker":worker_id})).await.unwrap();
                let request = worker.receive().await.unwrap();
                let grant = &request["grant"];
                assert_eq!(request["op"], "prepare_group");
                assert_eq!(grant["station"], json!(station));
                if invalid_prepare {
                    worker
                        .send(&json!({"state":"refused","grant":grant}))
                        .await
                        .unwrap();
                } else {
                    worker
                        .send(&json!({"state":"prepared","grant":grant}))
                        .await
                        .unwrap();
                    assert_eq!(
                        worker.receive().await.unwrap(),
                        json!({"op":"activate","grant":grant})
                    );
                    worker
                        .send(&json!({"state":"active","grant":grant,"registration":"pending"}))
                        .await
                        .unwrap();
                }
                assert!(matches!(worker.receive_frame().await, Ok(None)));
            };
            let caller = async move {
                let result = Listener::handshake(client, service_uid(), pid, station).await;
                assert!(matches!(result, Err(error) if error.kind() == ErrorKind::InvalidData));
            };
            timeout(EXCHANGE, async {
                tokio::join!(server, caller);
            })
            .await
            .unwrap();
        }
    }
}
