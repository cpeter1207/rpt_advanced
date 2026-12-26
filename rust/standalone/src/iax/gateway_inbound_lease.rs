//! Per-call ownership after a grouped worker's exact attached receipt.
use super::{
    gateway_inbound::Prepared,
    gateway_outbound::{LeaseMedia, run_pcm},
    playout::{Command, Receiver},
};
use gateway_pcm::{Pump, Sdk};
use serde_json::Value;
use std::{
    future::Future,
    io,
    num::NonZeroU64,
    pin::Pin,
    sync::{Arc, Weak},
    thread::JoinHandle,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use uuid::Uuid;

const LIMIT: usize = 16;
type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

/// One local async reactor for confirmed grouped legs. A blocked Product
/// admission/currency check on the single group owner cannot starve this reactor.
pub(crate) struct LeaseExecutor {
    queue: mpsc::Sender<Job>,
    slots: Arc<Semaphore>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

pub(crate) struct Reservation<'a> {
    queue: mpsc::Permit<'a, Job>,
    slot: OwnedSemaphorePermit,
}

impl LeaseExecutor {
    pub(crate) fn new() -> io::Result<Self> {
        let (queue, mut jobs) = mpsc::channel::<Job>(LIMIT);
        let (stop, mut closed) = oneshot::channel();
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("rpt-asl-inbound".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                // The synchronous constructor retains the receiver until recv().
                let _ = ready.send(Ok(()));
                runtime.block_on(async {
                    let mut active = tokio::task::JoinSet::new();
                    loop {
                        tokio::select! {
                            biased;
                            _ = &mut closed => break,
                            Some(job) = jobs.recv() => { active.spawn(job); },
                            _ = active.join_next(), if !active.is_empty() => {},
                        }
                    }
                });
            })?;
        started.recv().map_err(|_| io::ErrorKind::BrokenPipe)??;
        Ok(Self {
            queue,
            slots: Arc::new(Semaphore::new(LIMIT)),
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    /// Reserve capacity before Product consumes a prepared peer. No network
    /// activity, await, or Product callback occurs under a queue reservation.
    pub(crate) fn reserve(&self) -> io::Result<Reservation<'_>> {
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        // Every queued or reserved job already owns a slot. Acquiring
        // a new slot proves queue capacity; only closure can fail here.
        let queue = self
            .queue
            .try_reserve()
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(Reservation { queue, slot })
    }
}

impl Drop for LeaseExecutor {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// An edit to be processed by the *one* group control owner, never by a lease.
pub(crate) struct OrderedEdit {
    pub(crate) endpoint: Uuid,
    pub(crate) sequence: NonZeroU64,
    pub(crate) id: NonZeroU64,
    lease: Weak<()>,
    command: Option<Command>,
}

impl OrderedEdit {
    pub(crate) fn current(&self) -> bool {
        self.lease.strong_count() != 0
    }

    pub(crate) fn jitter_ms(&self) -> [u32; 3] {
        self.command.as_ref().expect("uncompleted edit").tuple()
    }

    /// Complete only with the result of this exact scoped native receipt.
    pub(crate) fn complete(mut self, applied: bool) {
        self.command
            .take()
            .expect("uncompleted edit")
            .complete(applied);
    }
}

impl Drop for OrderedEdit {
    fn drop(&mut self) {
        if let Some(command) = self.command.take() {
            command.complete(false);
        }
    }
}

/// Retained by the selected group. Dropping this guard retires only this leg.
#[must_use]
pub(crate) struct GroupLease {
    _stop: oneshot::Sender<()>,
    live: Weak<()>,
}

impl GroupLease {
    pub(crate) fn current(&self) -> bool {
        self.live.strong_count() != 0
    }
}

/// Not yet exposed as a running route. Product may enqueue startup work when
/// accepting the candidate, but must consume the exact proof before we pump.
pub(crate) struct Pending {
    sdk: Sdk,
    pump: Pump,
    text: super::gateway_text::DetachedTransport,
    grant: Value,
    endpoint: Uuid,
    sequence: u64,
    edits: Receiver,
    released_by_product: oneshot::Receiver<()>,
}

impl Pending {
    pub(crate) fn stage(sdk: Sdk, prepared: Prepared) -> io::Result<(LeaseMedia, Self)> {
        let Prepared {
            media,
            pump,
            text,
            grant,
            endpoint,
            sequence,
        } = prepared;
        let (edits, control) = Receiver::pair();
        let (stop, released_by_product) = oneshot::channel();
        Ok((
            LeaseMedia {
                media,
                control,
                stop,
            },
            Self {
                sdk,
                pump,
                text: text.detach()?,
                grant,
                endpoint,
                sequence,
                edits,
                released_by_product,
            },
        ))
    }

    /// The Product proof has already been consumed. Child text, PCM, and
    /// handing edits to the single group owner advance independently.
    pub(crate) fn start(
        self,
        reservation: Reservation<'_>,
        ordered: mpsc::Sender<OrderedEdit>,
    ) -> GroupLease {
        let Self {
            sdk,
            pump,
            text,
            grant,
            endpoint,
            sequence,
            edits,
            released_by_product,
        } = self;
        let (stop, closed) = oneshot::channel();
        let active = Arc::new(());
        let live = Arc::downgrade(&active);
        let scoped = live.clone();
        let Reservation { queue, slot } = reservation;
        queue.send(Box::pin(async move {
            let _slot = slot;
            tokio::select! {
                biased;
                _ = closed => {},
                _ = released_by_product => {},
                _ = run_pcm(pump, &sdk, || false) => {},
                _ = text.run(&sdk, &grant, endpoint, sequence) => {},
                _ = forward_edits(edits, ordered, scoped, endpoint, sequence) => {},
            }
            drop(active);
        }));
        GroupLease { _stop: stop, live }
    }
}

async fn forward_edits(
    edits: Receiver,
    ordered: mpsc::Sender<OrderedEdit>,
    lease: Weak<()>,
    endpoint: Uuid,
    sequence: u64,
) -> io::Result<()> {
    let sequence = NonZeroU64::new(sequence).ok_or(io::ErrorKind::InvalidData)?;
    let mut id = 0_u64;
    loop {
        let command = edits.next().await;
        id = id.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
        let request = NonZeroU64::new(id).ok_or(io::ErrorKind::InvalidData)?;
        ordered
            .send(OrderedEdit {
                endpoint,
                sequence,
                id: request,
                lease: lease.clone(),
                command: Some(command),
            })
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iax::{gateway_outbound::Media, gateway_text, playout::Delays};
    use gateway_pcm::PcmGrant;
    use serde_json::json;
    use std::{
        os::fd::AsFd,
        sync::mpsc as sync,
        time::{Duration, Instant},
    };
    use tokio::net::UnixStream;

    #[test]
    fn inbound_reactor_reservations_are_bounded_and_reject_closed_owner() {
        let mut executor = LeaseExecutor::new().unwrap();
        let reservations: Vec<_> = (0..LIMIT).map(|_| executor.reserve().unwrap()).collect();
        assert!(
            matches!(executor.reserve(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
        drop(reservations);
        assert!(executor.reserve().is_ok());
        executor.stop.take();
        executor.thread.take().unwrap().join().unwrap();
        assert!(
            matches!(executor.reserve(), Err(error) if error.kind() == io::ErrorKind::BrokenPipe)
        );
    }

    #[test]
    fn blocked_group_thread_does_not_starve_pcm_text_or_exact_ordered_edits() {
        let sdk = crate::gateway_pcm_test_sdk();
        let group = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let executor = LeaseExecutor::new().unwrap();
        let (ordered, mut owner) = mpsc::channel(2);
        let (witness, arrived) = sync::sync_channel(1);
        let (release, shutdown) = oneshot::channel();
        let endpoint = Uuid::from_bytes([3; 16]);
        let sequence = 7;
        let grant = json!({"listener_id":"fixture-group"});
        let (prepared, mut provider, mut remote_audio, child) = group.block_on(async {
            let (parent, provider_socket) = UnixStream::pair().unwrap();
            let now = sdk.now_ns();
            let pcm = PcmGrant {
                station: [1; 16],
                worker: [2; 16],
                endpoint: *endpoint.as_bytes(),
                generation: sequence,
                downlink: 0,
                uplink: 0,
                expires: u64::MAX,
                rate: 8000,
            };
            let offer = sdk.offer(parent.as_fd(), &pcm).unwrap();
            let (provider, remote_audio) = sdk.accept_offer(provider_socket.as_fd(), &pcm).unwrap();
            let (mut pump, audio) = offer.confirm().unwrap();
            let (station, service) = UnixStream::pair().unwrap();
            let child = gateway_text::offer(&station).unwrap();
            let service = gateway_text::Child::accept_child_stream(&service, b'T').unwrap();
            let (text, text_peer) = gateway_text::Transport::attached(child);
            let media = Media {
                audio,
                events: pump.open_events().unwrap(),
                scheduled: pump.open_scheduled_send().unwrap(),
                text: text_peer,
                codec: "ulaw".into(),
                rate: 8000,
                origin_ns: now,
                endpoint,
            };
            (
                Prepared {
                    media,
                    pump,
                    text,
                    grant: grant.clone(),
                    endpoint,
                    sequence,
                },
                provider,
                remote_audio,
                service.detach().unwrap(),
            )
        });
        let (mut media, pending) = Pending::stage(sdk.clone(), prepared).unwrap();
        let clock = sdk.clone();
        let peer = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut channel=child.bind().unwrap();
                let now=clock.now_ns();
                assert!(remote_audio.publish(now,0,now+2_000_000_000,&[0.25]));
                provider.turn(now).unwrap();
                let relay=async {
                    let mut announced=false;
                    loop {
                        let request=channel.receive().await.unwrap();
                        assert_eq!(request["grant"],grant);
                        let text=&request["op"]["text"];
                        assert_eq!(text["endpoint"],json!(endpoint));
                        assert_eq!(text["sequence"],sequence);
                        let mut response=json!({"grant":grant,"endpoint":endpoint,"sequence":sequence,"state":"text"});
                        if let Some(send)=text.get("send") {
                            assert!(!announced);
                            assert_eq!(send["bytes_b64"],"IU5FV0tFWTEh");
                            response["sent"]=json!({"token":send["token"],"accepted":true});
                            response["received"]=json!({"token":1,"expires":clock.now_ns()+2_000_000_000,
                                "offset":0,"length":6,"bytes_b64":"bmF0aXZl"});
                            announced=true;
                            witness.send(()).unwrap();
                        }
                        channel.send(&response).await.unwrap();
                    }
                };
                tokio::select! { biased; _ = shutdown => {}, () = relay => {} }
            });
        });
        assert!(media.media.text.send(sdk.now_ns(), b"!NEWKEY1!"));
        let reservation = executor.reserve().unwrap();
        let lease = pending.start(reservation, ordered);
        // This is deliberately a synchronous wait with the original group's
        // Tokio reactor idle, like a blocking Product authorization callback.
        arrived.recv_timeout(Duration::from_secs(1)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut received_text = false;
        let mut received_pcm = false;
        while !received_text || !received_pcm {
            assert!(Instant::now() < deadline);
            if let Some(body) = media.media.text.receive(sdk.now_ns()) {
                assert_eq!(body, b"native");
                received_text = true;
            }
            if let Some(block) = media.media.audio.receive(sdk.now_ns()).unwrap() {
                assert_eq!((block.position(), block.samples()), (0, &[0.25][..]));
                received_pcm = true;
            }
            std::thread::yield_now();
        }
        let edit = Delays::new(20, 40, 80).unwrap();
        for id in 1..=2 {
            let receipt = media.control.request(edit).unwrap();
            let deadline = Instant::now() + Duration::from_secs(1);
            let issued = loop {
                match owner.try_recv() {
                    Ok(request) => break request,
                    Err(mpsc::error::TryRecvError::Empty) => {
                        assert!(Instant::now() < deadline);
                        std::thread::yield_now();
                    }
                    Err(err) => panic!("{err}"),
                }
            };
            assert!(issued.current());
            assert_eq!(
                (
                    issued.endpoint,
                    issued.sequence.get(),
                    issued.id.get(),
                    issued.jitter_ms()
                ),
                (endpoint, sequence, id, [20, 40, 80])
            );
            if id == 1 {
                issued.complete(true);
                assert_eq!(receipt.applied(), Some(true));
            } else {
                drop(issued);
                assert_eq!(receipt.applied(), Some(false));
            }
        }
        assert!(lease.current());
        let _ = release.send(());
        peer.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while lease.current() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(media.stop.is_closed());
    }
}

#[cfg(test)]
mod ordered_release_tests {
    use super::*;
    use crate::iax::playout::Delays;
    use std::time::Duration;

    #[tokio::test]
    async fn closing_ordered_playout_owner_completes_pending_edit_as_retired() {
        let (edits, mut control) = Receiver::pair();
        let (ordered, mut owner) = mpsc::channel(1);
        let live = Arc::new(());
        let delays = Delays::new(20, 40, 80).unwrap();
        let changed = Delays::new(20, 60, 80).unwrap();
        let accepted = control.request(delays).unwrap();
        let (result, retired) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                forward_edits(edits, ordered, Arc::downgrade(&live), Uuid::new_v4(), 1),
                async {
                    let first = owner.recv().await.unwrap();
                    assert_eq!(first.jitter_ms(), [20, 40, 80]);
                    first.complete(true);
                    assert_eq!(accepted.applied(), Some(true));
                    let second = control.request(changed).unwrap();
                    // The sole ordered owner stops before applying this edit.
                    drop(owner);
                    second
                }
            )
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(accepted.applied(), Some(true));
        assert_eq!(retired.applied(), Some(false));
        assert!(control.request(changed).is_none());
    }
}

/// Unit-test fixture: put a real playout request through the ordinary ordered
/// forwarding queue, with a locally owned lifetime witness.
#[cfg(test)]
pub(crate) async fn local_ordered_edit_for_test(
    endpoint: Uuid,
) -> (
    OrderedEdit,
    super::playout::Receipt,
    Arc<()>,
    tokio::task::JoinHandle<io::Result<()>>,
) {
    let (receiver, mut control) = Receiver::pair();
    let receipt = control
        .request(super::playout::Delays::new(20, 40, 80).unwrap())
        .unwrap();
    let active = Arc::new(());
    let (send, mut receive) = mpsc::channel(1);
    let task = tokio::spawn(forward_edits(
        receiver,
        send,
        Arc::downgrade(&active),
        endpoint,
        1,
    ));
    let edit = tokio::time::timeout(std::time::Duration::from_secs(1), receive.recv())
        .await
        .unwrap()
        .unwrap();
    (edit, receipt, active, task)
}
