//! The grouped listener has one ordered control owner; it never runs lease PCM or text.
use super::{Rows, Selection};
use rptadv_peer_support::allstarlink::group::{
    Listener, ListenerAccount, Selection as WireSelection,
};
use rptadv_station_ipc::Activations;
use std::{io, io::ErrorKind, num::NonZeroU64, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

struct Lost {
    ticket: NonZeroU64,
    worker: Uuid,
    due: Instant,
}

struct Polling<'a>(&'a super::Shared);
impl Drop for Polling<'_> {
    fn drop(&mut self) {
        self.0.lock().polling = false;
    }
}

pub(super) struct Transport {
    activations: Activations,
    previous: Option<Uuid>,
    lost: Option<Lost>,
    station: Uuid,
    listener: Option<Listener>,
    attempted: Option<NonZeroU64>,
    #[cfg(test)]
    fixture: Option<(std::path::PathBuf, u32, i32)>,
}

impl Transport {
    pub(super) fn new(station: Uuid) -> Self {
        Self {
            station,
            activations: Activations::default(),
            previous: None,
            lost: None,
            listener: None,
            attempted: None,
            #[cfg(test)]
            fixture: None,
        }
    }

    #[cfg(test)]
    pub(super) fn use_fixture(&mut self, fixture: (std::path::PathBuf, u32, i32)) {
        self.fixture = Some(fixture);
    }

    async fn connect(&mut self) -> io::Result<Listener> {
        let now = Instant::now();
        if self.activations.earliest(now) > now {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.activations.record(now);
        let listener = self.open().await?;
        let current = listener.incarnation();
        // A configuration reversal can also open the socket. Check both
        // the last handshake and the lost selection before sending rows.
        if self.previous == Some(current)
            || self
                .lost
                .as_ref()
                .is_some_and(|lost| lost.worker == current)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        self.previous = Some(current);
        Ok(listener)
    }

    async fn open(&self) -> io::Result<Listener> {
        #[cfg(test)]
        if let Some((path, uid, pid)) = &self.fixture {
            return Listener::connect_fixture(self.station, path, *uid, *pid).await;
        }
        Listener::connect(self.station).await
    }

    pub(super) fn take_listener(&mut self) -> Option<Listener> {
        self.listener.take()
    }

    pub(super) fn return_listener(&mut self, listener: Listener) {
        debug_assert!(self.listener.is_none());
        self.listener = Some(listener);
        self.lost = None;
    }

    // Only a fully selected listener used for live traffic may be recovered.
    // A failed transaction must still go through explicit reversal.
    fn lost_selection(&mut self, ticket: NonZeroU64, worker: Uuid) {
        self.lost = Some(Lost {
            ticket,
            worker,
            due: Instant::now() + Duration::from_millis(500),
        });
    }

    pub(super) async fn close(&mut self) {
        self.lost = None;
        if let Some(listener) = self.take_listener() {
            let _ = listener.withdraw().await;
        }
    }

    pub(super) async fn apply(&mut self, desired: &Selection) -> io::Result<bool> {
        if self.attempted.is_some() {
            return Err(ErrorKind::InvalidInput.into());
        }
        if self.listener.is_none() && desired.next.is_empty() && desired.previous.is_empty() {
            return Ok(true);
        }
        let basis = self
            .listener
            .as_ref()
            .and_then(Listener::selected)
            .map(WireSelection::ticket);
        if self.listener.is_some() && basis != desired.basis {
            return Err(ErrorKind::InvalidInput.into());
        }
        if self.listener.is_none() && !desired.previous.is_empty() {
            // Never treat a lost committed worker as an empty selection or
            // implicitly retry a change whose native result was not verified.
            return Err(ErrorKind::NotConnected.into());
        }
        let next = selection(desired.attempt, basis, &desired.next)?;
        let listener = match self.listener.take() {
            Some(listener) => listener,
            None => self.connect().await?,
        };
        self.attempted = Some(desired.attempt);
        let (listener, applied) = listener.apply(next).await?;
        self.return_listener(listener);
        Ok(applied)
    }

    pub(super) async fn publish(&mut self, attempt: NonZeroU64) -> io::Result<()> {
        if let Some(listener) = self.take_attempt(attempt)? {
            let listener = listener.publish(attempt).await?;
            self.return_listener(listener);
        }
        Ok(())
    }

    pub(super) async fn finish(&mut self, attempt: NonZeroU64) -> io::Result<()> {
        if let Some(listener) = self.take_attempt(attempt)? {
            let listener = listener.finish(attempt).await?;
            self.return_listener(listener);
        }
        self.attempted = None;
        Ok(())
    }

    pub(super) async fn reverse(&mut self, desired: &Selection) -> io::Result<()> {
        match self.take_attempt(desired.attempt) {
            Ok(Some(listener)) => {
                let listener = listener.reverse(desired.attempt).await?;
                self.return_listener(listener);
            }
            Ok(None) if self.listener.is_none() => {
                self.restore(desired.basis, &desired.previous).await?;
            }
            Ok(None) => {}
            Err(error) if error.kind() == ErrorKind::NotConnected => {
                self.restore(desired.basis, &desired.previous).await?;
            }
            Err(error) => return Err(error),
        }
        self.attempted = None;
        Ok(())
    }

    pub(super) async fn poll(
        &mut self,
        sdk: &gateway_pcm::Sdk,
        shared: &std::sync::Arc<super::Shared>,
        callbacks: super::abi::rptadv_asl_admission_v1,
        executor: &crate::iax::gateway_inbound_lease::LeaseExecutor,
        edits: tokio::sync::mpsc::Sender<crate::iax::gateway_inbound_lease::OrderedEdit>,
    ) -> io::Result<Option<crate::iax::gateway_inbound_lease::GroupLease>> {
        use rptadv_peer_support::allstarlink::group::InboundTurn;
        let Some(listener) = self.take_listener() else {
            self.rejoin(shared).await?;
            return Ok(None);
        };
        if self.attempted.is_some() {
            self.return_listener(listener);
            return Ok(None);
        }
        let Some(ticket) = listener.selected().map(WireSelection::ticket) else {
            self.return_listener(listener);
            return Ok(None);
        };
        {
            let mut state = shared.lock();
            if !state.ingress || state.polling || state.pending.is_some() {
                self.return_listener(listener);
                return Ok(None);
            }
            state.polling = true;
        }
        let _polling = Polling(shared);
        let expires = sdk
            .now_ns()
            .checked_add(4_000_000_000)
            .and_then(NonZeroU64::new)
            .ok_or(ErrorKind::InvalidInput)?;
        let worker = listener.incarnation();
        let (listener, lease) = async {
            match listener.poll_inbound(expires).await? {
                InboundTurn::Idle(listener) => Ok((listener, None)),
                InboundTurn::Offered(offer) => {
                    super::Admission::new(shared, callbacks)
                        .approve_grouped(sdk, executor, offer, edits)
                        .await
                }
            }
        }
        .await
        .inspect_err(|_| self.lost_selection(ticket, worker))?;
        self.return_listener(listener);
        Ok(lease)
    }

    pub(super) async fn edit(
        &mut self,
        edit: crate::iax::gateway_inbound_lease::OrderedEdit,
    ) -> io::Result<()> {
        if !edit.current() {
            return Ok(());
        }
        let listener = self.take_listener().ok_or(ErrorKind::NotConnected)?;
        let worker = listener.incarnation();
        let ticket = listener.selected().map(WireSelection::ticket);
        let (listener, applied) = listener
            .edit_playout(edit.endpoint, edit.sequence, edit.id, edit.jitter_ms())
            .await
            .inspect_err(|_| {
                if let Some(ticket) = ticket {
                    self.lost_selection(ticket, worker);
                }
            })?;
        self.return_listener(listener);
        edit.complete(applied);
        Ok(())
    }

    // Rebuild only the committed listener rows. Calls, media, pending edits
    // and registrar credentials never cross to the replacement worker.
    async fn rejoin(&mut self, shared: &super::Shared) -> io::Result<()> {
        let Some(lost) = &mut self.lost else {
            return Ok(());
        };
        let now = Instant::now();
        if self.attempted.is_some() || now < self.activations.earliest(lost.due) {
            return Ok(());
        }
        let ticket = lost.ticket;
        let eligible = |state: &super::State| {
            state.ingress
                && !state.shutdown
                && state.pending.is_none()
                && state.committed == Some(ticket)
                && !state.published.is_empty()
        };
        let next = {
            let mut state = shared.lock();
            if state.polling || !eligible(&state) {
                return Ok(());
            }
            let next = selection(ticket, None, &state.published)?;
            state.polling = true;
            next
        };
        let _polling = Polling(shared);
        // Pace refused connections while a stopped worker occupies the
        // sole socket slot. Keep one attempt for after the watchdog fires.
        lost.due = now + Duration::from_secs(8);
        let listener = self.connect().await?;
        if eligible(&shared.lock()) {
            self.install(listener, next).await?;
        }
        Ok(())
    }

    async fn restore(&mut self, basis: Option<NonZeroU64>, previous: &Rows) -> io::Result<()> {
        if previous.is_empty() {
            return Ok(());
        }
        let ticket = basis.ok_or(ErrorKind::InvalidInput)?;
        let selection = selection(ticket, None, previous)?;
        let listener = self.connect().await?;
        self.install(listener, selection).await
    }

    async fn install(&mut self, listener: Listener, selection: WireSelection) -> io::Result<()> {
        let ticket = selection.ticket();
        let (listener, applied) = listener.apply(selection).await?;
        if !applied {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let listener = listener.publish(ticket).await?.finish(ticket).await?;
        self.return_listener(listener);
        Ok(())
    }

    fn take_attempt(&mut self, attempt: NonZeroU64) -> io::Result<Option<Listener>> {
        match self.attempted {
            None => Ok(None),
            Some(selected) if selected == attempt => self
                .take_listener()
                .map(Some)
                .ok_or(ErrorKind::NotConnected.into()),
            Some(_) => Err(ErrorKind::InvalidInput.into()),
        }
    }
}

pub(super) fn selection(
    ticket: NonZeroU64,
    basis: Option<NonZeroU64>,
    rows: &Rows,
) -> io::Result<WireSelection> {
    WireSelection::new(
        ticket,
        basis,
        rows.values().map(|row| ListenerAccount {
            authority: row.authority,
            jitter_ms: row.delays.tuple(),
            codecs: row.codecs.clone(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};
    use serde_json::json;

    #[tokio::test]
    async fn empty_group_needs_no_worker_but_losing_a_committed_group_prevents_removal() {
        use super::super::{Authority, Delays, Row, State, abi};
        use std::{ffi::c_void, num::NonZeroU16};

        unsafe extern "C" fn authorize(
            _: *const abi::rptadv_asl_identity_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: *mut *mut c_void,
        ) -> i32 {
            -1
        }
        unsafe extern "C" fn complete(_: *mut c_void, _: *mut c_void) -> i32 {
            -1
        }

        let callbacks = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(authorize),
            complete: Some(complete),
        };
        let mut transport = Transport::new(Uuid::new_v4());
        let absent = std::env::temp_dir().join(format!("asl-absent-{}.sock", Uuid::new_v4()));
        let pid = std::process::id().try_into().unwrap();
        transport.use_fixture((absent, service_uid(), pid));
        let mut state = State::default();
        // Empty selections have no borrowed account inputs.
        let empty = unsafe { state.selection(0, 1, &[], Default::default(), callbacks) }.unwrap();
        assert!(transport.apply(&empty).await.unwrap());
        transport.reverse(&empty).await.unwrap();
        let empty = unsafe { state.selection(0, 2, &[], Default::default(), callbacks) }.unwrap();
        assert!(transport.apply(&empty).await.unwrap());
        transport.publish(empty.attempt).await.unwrap();
        transport.finish(empty.attempt).await.unwrap();

        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: NonZeroU64::MIN,
        };
        // A lost worker may leave a committed row even with no listener.
        let mut state = State {
            committed: NonZeroU64::new(3),
            last: 3,
            ..State::default()
        };
        state.published.insert(
            authority.station,
            Row {
                authority,
                delays: Delays::new(40, 80, 240).unwrap(),
                codecs: Default::default(),
                registration: None,
                worker: None,
            },
        );
        let remove = unsafe { state.selection(3, 4, &[], Default::default(), callbacks) }.unwrap();
        let error = transport.apply(&remove).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotConnected);

        use super::super::{Pending, Shared, grouped_fixture};
        use std::sync::Arc;

        // A fresh worker can recover the prior rows only under their committed ticket.
        let fixture = grouped_fixture::Fixture::start();
        let mut restored = Transport::new(grouped_fixture::STATION);
        restored.use_fixture(fixture.endpoint());
        let ticket = remove.basis.unwrap();
        let remove = Arc::new(remove);
        let shared = Arc::new(Shared {
            state: std::sync::Mutex::new(state),
            wake: Default::default(),
            network: grouped_fixture::config(),
        });
        let sdk = crate::gateway_pcm_test_sdk();
        let executor = crate::iax::gateway_inbound_lease::LeaseExecutor::new().unwrap();
        let (edits, _ordered) = tokio::sync::mpsc::channel(1);
        assert!(
            restored
                .poll(&sdk, &shared, callbacks, &executor, edits.clone())
                .await
                .unwrap()
                .is_none()
        );
        assert!(restored.listener.is_none());
        restored.lost_selection(ticket, Uuid::new_v4());
        tokio::time::sleep_until(restored.lost.as_ref().unwrap().due).await;
        for veto in [
            "closed", "shutdown", "busy", "pending", "changed", "removed",
        ] {
            {
                let mut state = shared.lock();
                state.ingress = veto != "closed";
                state.shutdown = veto == "shutdown";
                state.polling = veto == "busy";
                state.pending = (veto == "pending").then(|| Pending {
                    selection: Arc::clone(&remove),
                    queued: None,
                    running: false,
                    reply: None,
                });
                state.committed = if veto == "changed" {
                    Some(remove.attempt)
                } else {
                    Some(ticket)
                };
                if veto == "removed" {
                    state.published.clear();
                }
            }
            restored.rejoin(&shared).await.unwrap();
            assert!(restored.listener.is_none(), "rejoined while {veto}");
            assert!(restored.lost.is_some());
        }
        // Explicit reversal must rebuild the real committed rows before the next edit.
        shared.lock().published.clone_from(&remove.previous);
        restored.reverse(&remove).await.unwrap();
        assert!(fixture.observed_transition("finish", ticket.get()));
        assert!(restored.lost.is_none());
        // An already reversed selection is a no-op. Polling must retain
        // the committed local listener while an ordinary host turn is busy.
        restored.reverse(&remove).await.unwrap();
        for guard in ["closed", "busy", "pending"] {
            {
                let mut state = shared.lock();
                state.ingress = guard != "closed";
                state.polling = guard == "busy";
                state.pending = (guard == "pending").then(|| Pending {
                    selection: Arc::clone(&remove),
                    queued: None,
                    running: false,
                    reply: None,
                });
            }
            assert!(
                restored
                    .poll(&sdk, &shared, callbacks, &executor, edits.clone())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                restored.listener.is_some(),
                "discarded listener while {guard}"
            );
        }
        {
            let mut state = shared.lock();
            state.ingress = true;
            state.polling = false;
            state.pending = None;
        }
        assert_eq!(
            restored.apply(&empty).await.unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert!(restored.apply(&remove).await.unwrap());
        assert_eq!(
            restored.apply(&remove).await.unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            restored.reverse(&empty).await.unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        restored.reverse(&remove).await.unwrap();
        assert!(fixture.observed_transition("reverse", remove.attempt.get()));
        restored.close().await;
        fixture.assert_no_reconnect();

        // Recovery uses the same committed rows, but only after its retry time.
        let fresh = grouped_fixture::Fixture::start();
        let mut recovering = Transport::new(grouped_fixture::STATION);
        recovering.use_fixture(fresh.endpoint());
        recovering.lost_selection(ticket, Uuid::new_v4());
        recovering.rejoin(&shared).await.unwrap();
        assert!(recovering.listener.is_none());
        recovering.lost.as_mut().unwrap().due = Instant::now();
        recovering.rejoin(&shared).await.unwrap();
        assert!(recovering.listener.is_some());
        assert!(recovering.lost.is_none());
        assert!(fresh.observed_transition("finish", ticket.get()));
        assert!(!shared.lock().polling);
        recovering.close().await;
        fresh.assert_no_reconnect();
    }

    /// Reuse one worker UUID across repeated handshakes, then lose the socket altogether.
    #[tokio::test]
    async fn repeated_worker_and_failed_connections_consume_the_listener_budget() {
        async fn attempt(owner: &mut Transport) -> Result<Uuid, ErrorKind> {
            owner
                .connect()
                .await
                .map(|listener| listener.incarnation())
                .map_err(|error| error.kind())
        }

        let path = std::env::temp_dir().join(format!("asl-budget-{}.sock", Uuid::new_v4()));
        let socket = tokio::net::UnixListener::bind(&path).unwrap();
        let worker = Uuid::from_bytes([42; 16]);
        let mut owner = Transport::new(Uuid::new_v4());
        let pid = std::process::id().try_into().unwrap();
        owner.use_fixture((path.clone(), service_uid(), pid));
        let peer = async {
            for _ in 0..3 {
                let (stream, _) = socket.accept().await.unwrap();
                let mut pipe = Channel::<8192>::negotiate(stream, service_uid())
                    .await
                    .unwrap();
                pipe.send(&json!({"worker":worker})).await.unwrap();
                let prepare = pipe.receive().await.unwrap();
                let grant = &prepare["grant"];
                assert_eq!(prepare, json!({"grant":grant,"op":"prepare_group"}));
                pipe.send(&json!({"grant":grant,"state":"prepared"}))
                    .await
                    .unwrap();
                assert_eq!(
                    pipe.receive().await.unwrap(),
                    json!({"grant":grant,"op":"activate"})
                );
                pipe.send(&json!({"grant":grant,"state":"active","registration":"off"}))
                    .await
                    .unwrap();
                assert!(matches!(pipe.receive_frame().await, Ok(None)));
            }
        };
        let client = async {
            let first = attempt(&mut owner).await;
            let repeated_handshake = attempt(&mut owner).await;
            owner.previous = None;
            owner.lost_selection(NonZeroU64::MIN, worker);
            let repeated_lost_worker = attempt(&mut owner).await;
            [first, repeated_handshake, repeated_lost_worker]
        };
        let pair =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(peer, client) })
                .await;
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            pair.unwrap().1,
            [
                Ok(worker),
                Err(ErrorKind::InvalidData),
                Err(ErrorKind::InvalidData)
            ]
        );

        // Two more attempts reach the missing path. The sixth must stop before I/O.
        for _ in 0..2 {
            assert_eq!(attempt(&mut owner).await, Err(ErrorKind::NotFound));
        }
        assert_eq!(attempt(&mut owner).await, Err(ErrorKind::WouldBlock));
    }
}

#[cfg(test)]
mod lifecycle_gap_tests {
    use super::super::{Authority, Delays, Row, Shared, abi, grouped_fixture};
    use super::*;
    use std::{num::NonZeroU16, sync::Arc};

    fn callbacks() -> abi::rptadv_asl_admission_v1 {
        abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: None,
            complete: None,
        }
    }

    #[tokio::test]
    async fn an_open_listener_without_committed_rows_waits_for_configuration() {
        let fixture = grouped_fixture::Fixture::start();
        let mut transport = Transport::new(grouped_fixture::STATION);
        transport.use_fixture(fixture.endpoint());
        let listener = transport.connect().await.unwrap();
        assert!(listener.selected().is_none());
        transport.return_listener(listener);

        let shared = Arc::new(Shared {
            state: Default::default(),
            wake: Default::default(),
            network: grouped_fixture::config(),
        });
        shared.lock().ingress = true;
        let executor = crate::iax::gateway_inbound_lease::LeaseExecutor::new().unwrap();
        let (edits, mut ordered) = tokio::sync::mpsc::channel(1);
        let sdk = crate::gateway_pcm_test_sdk();

        assert!(
            transport
                .poll(&sdk, &shared, callbacks(), &executor, edits)
                .await
                .unwrap()
                .is_none()
        );
        assert!(transport.listener.as_ref().unwrap().selected().is_none());
        assert!(!shared.lock().polling);
        assert!(fixture.observed.try_recv().is_err());
        assert!(ordered.try_recv().is_err());
        transport.close().await;
        assert_eq!(
            fixture
                .observed
                .recv_timeout(Duration::from_secs(2))
                .unwrap()["op"],
            "withdraw"
        );
        fixture.assert_no_reconnect();
    }

    #[tokio::test]
    async fn reversal_restores_committed_rows_after_the_attempt_listener_closes() {
        let ticket = NonZeroU64::MIN;
        let attempt = NonZeroU64::new(2).unwrap();
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let rows = Rows::from([(
            authority.station,
            Row {
                authority,
                delays: Delays::new(40, 80, 240).unwrap(),
                codecs: Default::default(),
                registration: None,
                worker: None,
            },
        )]);
        let desired = Selection {
            attempt,
            basis: Some(ticket),
            next: Rows::new(),
            previous: rows.clone(),
            affected: Default::default(),
            callbacks: callbacks(),
        };

        let fixture = grouped_fixture::Fixture::start();
        let mut transport = Transport::new(grouped_fixture::STATION);
        transport.use_fixture(fixture.endpoint());
        let listener = transport.connect().await.unwrap();
        transport
            .install(listener, selection(ticket, None, &rows).unwrap())
            .await
            .unwrap();
        assert!(fixture.observed_transition("finish", ticket.get()));
        assert!(transport.apply(&desired).await.unwrap());
        assert!(fixture.observed_transition("apply", attempt.get()));
        transport.close().await;
        assert_eq!(transport.attempted, Some(attempt));
        assert!(transport.listener.is_none());
        fixture.assert_no_reconnect();

        let replacement = grouped_fixture::Fixture::start();
        transport.use_fixture(replacement.endpoint());
        transport.reverse(&desired).await.unwrap();
        assert_eq!(
            transport
                .listener
                .as_ref()
                .unwrap()
                .selected()
                .unwrap()
                .ticket(),
            ticket
        );
        assert!(transport.attempted.is_none());
        assert!(replacement.observed_transition("finish", ticket.get()));
        transport.close().await;
        replacement.assert_no_reconnect();
    }
}

#[cfg(test)]
mod recovery_refusal_tests {
    use super::super::{Authority, Delays, Row};
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};
    use serde_json::json;
    use std::num::NonZeroU16;

    #[tokio::test]
    async fn refused_recovery_install_never_publishes_a_listener() {
        let ticket = NonZeroU64::MIN;
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let rows = Rows::from([(
            authority.station,
            Row {
                authority,
                delays: Delays::new(40, 80, 240).unwrap(),
                codecs: Default::default(),
                registration: None,
                worker: None,
            },
        )]);
        let path = std::env::temp_dir().join(format!("asl-refused-{}.sock", Uuid::new_v4()));
        let socket = tokio::net::UnixListener::bind(&path).unwrap();
        let station = Uuid::new_v4();
        let worker = Uuid::new_v4();
        let mut transport = Transport::new(station);
        transport.use_fixture((
            path.clone(),
            service_uid(),
            std::process::id().try_into().unwrap(),
        ));

        let peer = async {
            let (stream, _) = socket.accept().await.unwrap();
            let mut pipe = Channel::<8192>::negotiate(stream, service_uid())
                .await
                .unwrap();
            pipe.send(&json!({"worker":worker})).await.unwrap();
            let prepare = pipe.receive().await.unwrap();
            let grant = &prepare["grant"];
            assert_eq!(grant["station"], json!(station));
            assert_eq!(prepare, json!({"grant":grant,"op":"prepare_group"}));
            pipe.send(&json!({"grant":grant,"state":"prepared"}))
                .await
                .unwrap();
            assert_eq!(
                pipe.receive().await.unwrap(),
                json!({"grant":grant,"op":"activate"})
            );
            pipe.send(&json!({"grant":grant,"state":"active","registration":"off"}))
                .await
                .unwrap();
            let apply = pipe.receive().await.unwrap();
            assert_eq!(apply["grant"], *grant);
            assert_eq!(apply["op"]["transition"]["phase"], "apply");
            assert_eq!(apply["op"]["transition"]["ticket"], ticket.get());
            pipe.send(&json!({"grant":grant,"state":"refused","ticket":ticket.get()}))
                .await
                .unwrap();
            assert!(
                matches!(pipe.receive_frame().await, Ok(None)),
                "refused install must close without publish or finish"
            );
        };
        let caller = async {
            let listener = transport.connect().await.unwrap();
            let error = transport
                .install(listener, selection(ticket, None, &rows).unwrap())
                .await
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            assert!(transport.listener.is_none());
            assert!(transport.attempted.is_none());
        };
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(peer, caller);
        })
        .await;
        std::fs::remove_file(path).unwrap();
        result.unwrap();
    }
}

#[cfg(test)]
mod ordered_edit_tests {
    use super::super::{Authority, Delays, Row};
    use super::*;
    use crate::iax::gateway_inbound_lease::local_ordered_edit_for_test;
    use rptadv_station_ipc::{Channel, service_uid};
    use serde_json::json;
    use std::num::NonZeroU16;

    #[tokio::test]
    async fn retired_edit_is_discarded_and_never_needs_a_listener() {
        let (edit, receipt, lifetime, task) = local_ordered_edit_for_test(Uuid::new_v4()).await;
        assert!(edit.current());
        drop(lifetime);
        assert!(!edit.current());
        let mut transport = Transport::new(Uuid::new_v4());
        transport.edit(edit).await.unwrap();
        assert_eq!(receipt.applied(), Some(false));
        assert!(transport.listener.is_none());
        assert!(transport.lost.is_none());
        task.abort();
    }

    #[tokio::test]
    async fn stale_ordered_edit_retires_only_the_selected_listener() {
        let ticket = NonZeroU64::MIN;
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let rows = Rows::from([(
            authority.station,
            Row {
                authority,
                delays: Delays::new(40, 80, 240).unwrap(),
                codecs: Default::default(),
                registration: None,
                worker: None,
            },
        )]);
        for selected in [false, true] {
            let path = std::env::temp_dir().join(format!("asl-stale-edit-{}.sock", Uuid::new_v4()));
            let socket = tokio::net::UnixListener::bind(&path).unwrap();
            let station = Uuid::new_v4();
            let worker = Uuid::new_v4();
            let mut transport = Transport::new(station);
            transport.use_fixture((
                path.clone(),
                service_uid(),
                std::process::id().try_into().unwrap(),
            ));
            let peer = async {
                let (stream, _) = socket.accept().await.unwrap();
                let mut pipe = Channel::<8192>::negotiate(stream, service_uid())
                    .await
                    .unwrap();
                pipe.send(&json!({"worker":worker})).await.unwrap();
                let prepare = pipe.receive().await.unwrap();
                let grant = &prepare["grant"];
                assert_eq!(prepare, json!({"grant":grant,"op":"prepare_group"}));
                pipe.send(&json!({"grant":grant,"state":"prepared"}))
                    .await
                    .unwrap();
                assert_eq!(
                    pipe.receive().await.unwrap(),
                    json!({"grant":grant,"op":"activate"})
                );
                pipe.send(&json!({"grant":grant,"state":"active","registration":"off"}))
                    .await
                    .unwrap();
                if selected {
                    for (phase, state) in [
                        ("apply", "applied"),
                        ("publish", "published"),
                        ("finish", "finished"),
                    ] {
                        let request = pipe.receive().await.unwrap();
                        assert_eq!(request["grant"], *grant);
                        assert_eq!(request["op"]["transition"]["phase"], phase);
                        assert_eq!(request["op"]["transition"]["ticket"], ticket.get());
                        pipe.send(&json!({"grant":grant,"state":state,"ticket":ticket.get()}))
                            .await
                            .unwrap();
                    }
                }
                // This new listener has issued no call, so it may not receive a stale
                // predecessor's ordered edit. The caller must close its ownership.
                assert!(matches!(pipe.receive_frame().await, Ok(None)));
            };
            let caller = async {
                let listener = transport.connect().await.unwrap();
                if selected {
                    transport
                        .install(listener, selection(ticket, None, &rows).unwrap())
                        .await
                        .unwrap();
                } else {
                    transport.return_listener(listener);
                }
                let (edit, receipt, _lifetime, task) =
                    local_ordered_edit_for_test(Uuid::new_v4()).await;
                assert!(edit.current());
                assert_eq!(
                    transport.edit(edit).await.unwrap_err().kind(),
                    ErrorKind::InvalidInput
                );
                assert_eq!(receipt.applied(), Some(false));
                assert!(transport.listener.is_none());
                if selected {
                    let lost = transport.lost.as_ref().unwrap();
                    assert_eq!((lost.ticket, lost.worker), (ticket, worker));
                } else {
                    assert!(transport.lost.is_none());
                }
                task.abort();
            };
            let result = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(peer, caller);
            })
            .await;
            std::fs::remove_file(path).unwrap();
            result.unwrap();
        }
    }
}

#[cfg(test)]
mod recovery_race_regression {
    use super::super::{Authority, Delays, Row, Shared, State, grouped_fixture};
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};
    use serde_json::json;
    use std::{num::NonZeroU16, sync::Arc};

    #[tokio::test]
    async fn closing_ingress_during_real_rejoin_discards_prepared_listener() {
        let ticket = NonZeroU64::MIN;
        let row = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: ticket,
        };
        let mut state = State {
            committed: Some(ticket),
            last: ticket.get(),
            ingress: true,
            ..State::default()
        };
        state.published.insert(
            row.station,
            Row {
                authority: row,
                delays: Delays::new(40, 80, 240).unwrap(),
                codecs: Default::default(),
                registration: None,
                worker: None,
            },
        );
        let shared = Arc::new(Shared {
            state: std::sync::Mutex::new(state),
            wake: Default::default(),
            network: grouped_fixture::config(),
        });
        let path = std::env::temp_dir().join(format!("asl-rejoin-close-{}.sock", Uuid::new_v4()));
        let socket = tokio::net::UnixListener::bind(&path).unwrap();
        let mut transport = Transport::new(Uuid::new_v4());
        transport.use_fixture((path.clone(), service_uid(), std::process::id() as i32));
        transport.lost_selection(ticket, Uuid::new_v4());
        tokio::time::sleep_until(transport.lost.as_ref().unwrap().due).await;
        let peer = async {
            let (stream, _) = socket.accept().await.unwrap();
            let mut pipe = Channel::<8192>::negotiate(stream, service_uid())
                .await
                .unwrap();
            pipe.send(&json!({"worker":Uuid::new_v4()})).await.unwrap();
            let prepare = pipe.receive().await.unwrap();
            let grant = &prepare["grant"];
            assert_eq!(prepare, json!({"grant":grant,"op":"prepare_group"}));
            pipe.send(&json!({"grant":grant,"state":"prepared"}))
                .await
                .unwrap();
            assert_eq!(
                pipe.receive().await.unwrap(),
                json!({"grant":grant,"op":"activate"})
            );
            // The host closes normal ingress while the real listener activation
            // receipt is in flight; the selected rows must not be replayed.
            {
                let mut state = shared.lock();
                assert!(state.polling && state.ingress);
                state.ingress = false;
            }
            pipe.send(&json!({"grant":grant,"state":"active","registration":"off"}))
                .await
                .unwrap();
            assert!(matches!(pipe.receive_frame().await, Ok(None)));
        };
        let caller = async {
            transport.rejoin(&shared).await.unwrap();
            assert!(transport.listener.is_none());
            assert!(transport.lost.is_some());
            let state = shared.lock();
            assert!(!state.ingress && !state.polling);
            assert_eq!(state.committed, Some(ticket));
            assert_eq!(state.published.len(), 1);
        };
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(peer, caller);
        })
        .await;
        std::fs::remove_file(path).unwrap();
        result.unwrap();
    }
}

#[cfg(test)]
mod pending_edit_rejoin_tests {
    use super::super::{Authority, Delays, Row, Shared, State, abi, grouped_fixture};
    use super::*;
    use std::{num::NonZeroU16, sync::Arc};

    #[tokio::test]
    async fn native_asl_pending_attempt_prevents_rejoin_after_listener_loss() {
        let ticket = NonZeroU64::MIN;
        let emptied = NonZeroU64::new(2).unwrap();
        let attempt = NonZeroU64::new(3).unwrap();
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            port: NonZeroU16::new(4569).unwrap(),
            wire: NonZeroU64::new(716703).unwrap(),
            generation: ticket,
        };
        let rows = Rows::from([(
            authority.station,
            Row {
                authority,
                delays: Delays::new(40, 80, 240).unwrap(),
                codecs: Default::default(),
                registration: None,
                worker: None,
            },
        )]);
        let callbacks = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: None,
            complete: None,
        };
        let remove = Selection {
            attempt: emptied,
            basis: Some(ticket),
            next: Rows::new(),
            previous: rows.clone(),
            affected: Default::default(),
            callbacks,
        };
        let add = Selection {
            attempt,
            basis: Some(emptied),
            next: rows.clone(),
            previous: Rows::new(),
            affected: Default::default(),
            callbacks,
        };
        let fixture = grouped_fixture::Fixture::start();
        let mut owner = Transport::new(grouped_fixture::STATION);
        owner.use_fixture(fixture.endpoint());
        let listener = owner.connect().await.unwrap();
        owner
            .install(listener, selection(ticket, None, &rows).unwrap())
            .await
            .unwrap();
        assert!(fixture.observed_transition("finish", ticket.get()));
        assert!(owner.apply(&remove).await.unwrap());
        owner.publish(emptied).await.unwrap();
        owner.finish(emptied).await.unwrap();
        assert!(fixture.observed_transition("finish", emptied.get()));
        assert!(owner.attempted.is_none());

        // Polling a genuinely selected empty group can lose that worker.
        let shared = Arc::new(Shared {
            state: std::sync::Mutex::new(State {
                committed: Some(emptied),
                last: emptied.get(),
                ingress: true,
                published: Rows::new(),
                ..State::default()
            }),
            wake: Default::default(),
            network: grouped_fixture::config(),
        });
        let sdk = grouped_fixture::sdk();
        let executor = crate::iax::gateway_inbound_lease::LeaseExecutor::new().unwrap();
        let (edits, _ordered) = tokio::sync::mpsc::channel(1);
        fixture
            .offers
            .send(grouped_fixture::Offer {
                port: Uuid::from_bytes(authority.station),
                attachment: grouped_fixture::Attachment::DropListener,
            })
            .unwrap();
        assert!(
            owner
                .poll(&sdk, &shared, callbacks, &executor, edits)
                .await
                .is_err()
        );
        assert_eq!(owner.lost.as_ref().unwrap().ticket, emptied);
        assert!(owner.listener.is_none());

        // The next real worker exits during apply, before its receipt. This
        // leaves a lost incumbent marker together with the attempted ticket.
        let replacement = grouped_fixture::Fixture::start();
        replacement.drop_apply(attempt.get());
        owner.use_fixture(replacement.endpoint());
        assert!(owner.apply(&add).await.is_err());
        assert_eq!(owner.attempted, Some(attempt));
        assert_eq!(owner.lost.as_ref().unwrap().ticket, emptied);
        tokio::time::sleep_until(owner.lost.as_ref().unwrap().due).await;
        owner.rejoin(&shared).await.unwrap();
        assert!(owner.listener.is_none());
        assert_eq!(owner.attempted, Some(attempt));
        owner.reverse(&add).await.unwrap();
        assert!(owner.attempted.is_none());
        owner.close().await;
        eprintln!("ACTUAL_PENDING_ATTEMPT_PREVENTED_ASL_REJOIN");
    }
}
