//! Managed ASL selections on Asterisk-owned IAX2 channels.
use super::*;
use crate::registration::{ManagedRegistrar, RegistrarIdentity, RegistrarState};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::{NonZeroU16, NonZeroU64},
    sync::{Condvar, Mutex},
    thread::JoinHandle,
    time::Duration,
};
const MEDIA_KIND: u32 = 2;
// PBX callbacks drive inbound calls. Pending phase changes and shutdown notify the owner.
const POLL_DELAY: Duration = Duration::from_secs(3600);
type NetworkAccess = fn(NonZeroU16) -> bool;
#[derive(Clone, Copy, PartialEq, Eq)]
struct Authority {
    station: Station,
    account: Station,
    generation: NonZeroU64,
    wire: NonZeroU64,
    port: NonZeroU16,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Delays;
impl Delays {
    fn new(min: u32, initial: u32, max: u32) -> Option<Self> {
        (min <= initial && initial <= max).then_some(Self)
    }
}
#[derive(Default)]
struct Listeners {
    stage: Option<(NonZeroU64, Option<NonZeroU16>)>,
}
impl Listeners {
    fn prepare(
        &mut self,
        _basis: Option<NonZeroU64>,
        ticket: NonZeroU64,
        rows: &[Authority],
    ) -> Result<(), ()> {
        let port = rows.first().map(|r| r.port);
        if self.stage.is_some() || rows.iter().any(|r| Some(r.port) != port) {
            return Err(());
        }
        self.stage = Some((ticket, port));
        Ok(())
    }
    fn publish(&mut self, ticket: NonZeroU64) -> Result<(), ()> {
        self.stage
            .filter(|(t, _)| *t == ticket)
            .map(|_| ())
            .ok_or(())
    }
    fn finish(&mut self, ticket: NonZeroU64) -> Result<(), ()> {
        self.publish(ticket)?;
        self.stage = None;
        Ok(())
    }
    fn reverse(&mut self, ticket: NonZeroU64) -> Result<(), ()> {
        self.publish(ticket)?;
        self.stage = None;
        Ok(())
    }
}
fn prepare_transport(listeners: &mut Listeners, job: &Selection) -> Result<(), ()> {
    let authorities = job
        .next
        .values()
        .map(|row| row.authority)
        .collect::<Vec<_>>();
    listeners.prepare(job.basis, job.attempt, &authorities)
}

fn apply_transport(listeners: &mut Listeners, shared: &Shared, job: &Selection) -> Result<(), ()> {
    let (_, port) = listeners
        .stage
        .filter(|(t, _)| *t == job.attempt)
        .ok_or(())?;
    if port.is_some_and(|p| !(shared.network)(p)) {
        return Err(());
    }
    Ok(())
}
fn poll_transport(_: &mut Listeners, _: &Arc<Shared>, _: abi::rptadv_asl_admission_v1) {}
#[cfg(test)]
fn before_observing_worker() {}
fn frontend<'a>(raw: *mut c_void) -> Option<&'a Frontend> {
    unsafe { raw.cast::<HostContext>().as_ref() }?.asl.as_ref()
}
pub(super) static OPERATIONS: abi::rptadv_asl_provider_v2 = abi::rptadv_asl_provider_v2 {
    struct_size: size_of::<abi::rptadv_asl_provider_v2>() as u32,
    abi_version: 2,
    media_kind: MEDIA_KIND,
    reserved: 0,
    prepare: Some(prepare),
    step: Some(step),
    observe: Some(observe),
    originate: Some(originate),
    prepare_with_codecs: None,
    peer_codec: None,
};
include!("../../../peer-support/frontend/managed_asl.rs");

#[derive(Default)]
struct PeerRegistry {
    next: u64,
    calls: BTreeMap<NonZeroU64, Authority>,
    fenced: BTreeSet<Station>,
    admissions: BTreeMap<Station, usize>,
}
impl PeerRegistry {
    fn fence(&mut self, ids: &BTreeSet<Station>) {
        self.fenced.clone_from(ids);
    }
    fn released(&mut self) {
        self.fenced.clear();
    }
    fn adjust(&mut self, _: &Rows, _: bool) -> Result<bool, ()> {
        Ok(self
            .fenced
            .iter()
            .all(|station| !self.admissions.contains_key(station)))
    }
    fn drained(&self, rows: &Rows) -> bool {
        self.fenced
            .iter()
            .all(|station| !self.admissions.contains_key(station))
            && self.calls.values().all(|a| {
                !self.fenced.contains(&a.station)
                    || rows.get(&a.station).is_some_and(|r| r.authority == *a)
            })
    }
}
fn idle_admissions(peers: &PeerRegistry) -> bool {
    peers.admissions.is_empty()
}
fn selected(state: &State, a: Authority) -> bool {
    state.ingress
        && !state.peers.fenced.contains(&a.station)
        && state
            .published
            .get(&a.station)
            .is_some_and(|r| r.authority == a)
}
/// Pins the frontend while call setup executes outside its registry lock.
pub(crate) struct Handoff {
    shared: Arc<Shared>,
    a: Authority,
    callbacks: abi::rptadv_asl_admission_v1,
}
impl Handoff {
    fn capture(shared: &Arc<Shared>, a: Authority) -> Option<Self> {
        let mut state = shared.lock();
        if !selected(&state, a) {
            return None;
        }
        let callbacks = state.callbacks?;
        let count = state.peers.admissions.entry(a.station).or_default();
        *count = count.checked_add(1)?;
        Some(Self {
            shared: Arc::clone(shared),
            a,
            callbacks,
        })
    }
    fn member(&self) -> Option<Member> {
        let mut state = self.shared.lock();
        if !selected(&state, self.a) {
            return None;
        }
        let id = serial(&mut state.peers.next)?;
        state.peers.calls.insert(id, self.a);
        Some(Member {
            shared: self.shared.clone(),
            id,
        })
    }
    pub(crate) fn answer(
        &self,
        source: &crate::application::IncomingIdentity,
        channel: *mut c_void,
    ) -> Result<(), crate::Error> {
        self.answer_with(source, || unsafe { source.handoff(channel, 4096) })
    }

    fn answer_with(
        &self,
        source: &crate::application::IncomingIdentity,
        take_channel: impl FnOnce() -> Result<PeerIo, crate::Error>,
    ) -> Result<(), crate::Error> {
        fn bytes(s: &str) -> abi::rptadv_peer_bytes_v1 {
            abi::rptadv_peer_bytes_v1 {
                data: s.as_ptr(),
                length: s.len(),
            }
        }
        let mut proof = ptr::null_mut();
        let accepted = unsafe {
            self.callbacks.authorize.unwrap()(
                &identity(self.a),
                bytes(&source.remote),
                bytes(&source.address),
                &mut proof,
            )
        };
        if accepted != 0 || proof.is_null() {
            return Err(crate::Error::Admission);
        }
        struct Completion(abi::rptadv_asl_admission_v1, *mut c_void);
        impl Drop for Completion {
            fn drop(&mut self) {
                if !self.1.is_null() {
                    unsafe { self.0.complete.unwrap()(self.1, ptr::null_mut()) };
                }
            }
        }
        let mut completion = Completion(self.callbacks, proof);
        let member = self.member().ok_or(crate::Error::Admission)?;
        let io = take_channel()?;
        if !selected(&self.shared.lock(), self.a) {
            return Err(crate::Error::Admission);
        }
        let peer = wrap(io, &source.local, &source.remote, member);
        let result =
            unsafe { self.callbacks.complete.unwrap()(std::mem::take(&mut completion.1), peer) };
        if result > 0 {
            unsafe { destroy_raw(peer) }
        }
        (result == 0).then_some(()).ok_or(crate::Error::Admission)
    }
}
impl Drop for Handoff {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        let count = state
            .peers
            .admissions
            .get_mut(&self.a.station)
            .expect("captured handoff");
        *count -= 1;
        if *count == 0 {
            state.peers.admissions.remove(&self.a.station);
        }
        drop(state);
        self.shared.wake.notify_one();
    }
}
pub(super) struct Member {
    shared: Arc<Shared>,
    id: NonZeroU64,
}
impl Drop for Member {
    fn drop(&mut self) {
        self.shared.lock().peers.calls.remove(&self.id);
        self.shared.wake.notify_one();
    }
}
impl Frontend {
    pub(super) fn incoming(&self, local: &str) -> Option<Handoff> {
        let wire = local.parse::<NonZeroU64>().ok()?;
        if wire.to_string() != local {
            return None;
        }
        let a = self
            .shared
            .lock()
            .published
            .values()
            .find(|r| r.authority.wire == wire)?
            .authority;
        Handoff::capture(&self.shared, a)
    }
}
fn wrap(io: PeerIo, local: &str, remote: &str, member: Member) -> *mut c_void {
    Box::into_raw(Box::new(PeerHandle::Iax(IaxHandle {
        io,
        local: local.into(),
        remote: remote.into(),
        _member: Some(member),
    })))
    .cast()
}
unsafe extern "C" fn originate(
    host: *mut c_void,
    id: *const abi::rptadv_asl_identity_v1,
    remote: abi::rptadv_peer_bytes_v1,
    endpoint: abi::rptadv_peer_bytes_v1,
    maximum: usize,
    current: abi::rptadv_current_v1,
    context: *mut c_void,
    out: *mut *mut c_void,
) -> i32 {
    boundary(-1, || {
        if out.is_null() || !out.is_aligned() {
            return -1;
        }
        unsafe { out.write(ptr::null_mut()) };
        let (Some(host), Some(id), Some(remote), Some(endpoint), Some(current)) = (
            frontend(host),
            unsafe { id.as_ref() }.and_then(authority),
            unsafe { borrowed(remote, 63) },
            unsafe { borrowed(endpoint, 128) }.and_then(|s| s.parse::<std::net::SocketAddr>().ok()),
            current,
        ) else {
            return -1;
        };
        if maximum == 0
            || endpoint.port() == 0
            || remote.is_empty()
            || !remote.bytes().all(|b| b.is_ascii_digit())
            || unsafe { current(context) } == 0
        {
            return -1;
        }
        let Some(handoff) = Handoff::capture(&host.shared, id) else {
            return -1;
        };
        let destination =
            CString::new(format!("radio@{endpoint}/{remote}")).expect("validated numeric endpoint");
        let local = CString::new(id.wire.to_string()).unwrap();
        let Ok(io) = PeerIo::dial(&destination, &local, maximum, || unsafe {
            current(context) != 0
        }) else {
            return -1;
        };
        if unsafe { current(context) } == 0 {
            return -1;
        }
        let Some(member) = handoff.member() else {
            return -1;
        };
        unsafe { out.write(wrap(io, local.to_str().unwrap(), remote, member)) };
        0
    })
}

/// Match a PBX process-owned UDP socket and check an IAX2 PONG on that exact address.
/// The driver retains its fd and its global bind configuration.
pub(super) fn bound_endpoint(port: NonZeroU16) -> bool {
    fn sockets() -> BTreeSet<String> {
        std::fs::read_dir("/proc/self/fd")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| std::fs::read_link(e.path()).ok())
            .filter_map(|p| {
                p.to_str()?
                    .strip_prefix("socket:[")?
                    .strip_suffix(']')
                    .map(str::to_owned)
            })
            .collect()
    }
    let owned = sockets();
    let table = std::fs::read_to_string("/proc/self/net/udp").unwrap_or_default();
    for (inode, destination) in table
        .lines()
        .skip(1)
        .filter_map(|line| owned_destination(line, &owned, port))
    {
        if confirms_listener(destination, port).unwrap_or(false) {
            return sockets().contains(inode);
        }
    }
    false
}

fn owned_destination<'a>(
    line: &'a str,
    owned: &BTreeSet<String>,
    port: NonZeroU16,
) -> Option<(&'a str, std::net::Ipv4Addr)> {
    use std::net::Ipv4Addr;
    let mut fields = line.split_whitespace();
    let (ip, p) = fields.nth(1)?.split_once(':')?;
    let inode = fields.nth(7)?;
    if !owned.contains(inode) || u16::from_str_radix(p, 16).ok() != Some(port.get()) {
        return None;
    }
    let address = Ipv4Addr::from(u32::from_str_radix(ip, 16).ok()?.to_ne_bytes());
    Some((
        inode,
        if address.is_unspecified() {
            Ipv4Addr::LOCALHOST
        } else {
            address
        },
    ))
}

fn confirms_listener(destination: std::net::Ipv4Addr, port: NonZeroU16) -> std::io::Result<bool> {
    use std::io::ErrorKind;
    use std::net::{Ipv4Addr, UdpSocket};
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect((destination, port.get()))?;
    socket.set_read_timeout(Some(Duration::from_millis(300)))?;
    let local = socket.local_addr()?;
    let number = 1 + (local.port() & 0x3fff);
    let mut poke = [0u8; 12];
    poke[..2].copy_from_slice(&(0x8000 | number).to_be_bytes());
    poke[4..8].copy_from_slice(&(local.port() as u32).to_be_bytes());
    poke[10] = 6;
    poke[11] = 30;
    let mut reply = [0u8; 512];
    // Asterisk's UDP worker can miss one readiness probe while starting.
    // Retransmit only on silence and keep the same reply correlation.
    for _ in 0..2 {
        socket.send(&poke)?;
        let received = match socket.recv(&mut reply) {
            Ok(n) => n,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                continue;
            }
            Err(error) => return Err(error),
        };
        if received >= 12
            && reply[0] & 0x80 != 0
            && (u16::from_be_bytes([reply[2], reply[3]]) & 0x7fff) == number
            && reply[4..8] == poke[4..8]
            && reply[10..12] == [6, 3]
        {
            // chan_iax2 answers POKE without allocating a call number.
            return Ok(true);
        }
        break;
    }
    Ok(false)
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    use std::{
        cell::Cell,
        net::{Ipv4Addr, UdpSocket},
        time::Instant,
    };

    #[test]
    fn only_the_selected_process_listener_is_probed() {
        let owned = BTreeSet::from(["431".to_owned()]);
        let port = NonZeroU16::new(4569).unwrap();
        let record = |host: &str, number: &str, inode: &str| {
            format!("1: {host}:{number} 00000000:0000 07 0:0 00:0 0 0 0 {inode}")
        };
        for line in ["", "1: 00000000:11D9", "1: missing-address"] {
            assert_eq!(owned_destination(line, &owned, port), None);
        }
        for line in [
            record("unavailable", "11D9", "431"),
            record("00000000", "11D9", "888"),
            record("00000000", "11DA", "431"),
        ] {
            assert_eq!(owned_destination(&line, &owned, port), None);
        }
        let listener = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        listener
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let bound = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
        std::thread::scope(|scope| {
            let responder = scope.spawn(|| answer_probe(&listener, ProbeReply::Pong));
            assert!(
                bound_endpoint(bound),
                "a PBX bound to all addresses must answer on local loopback"
            );
            responder.join().unwrap();
        });
    }

    fn loopback_listener() -> UdpSocket {
        let listener = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        listener
    }

    #[derive(Clone, Copy, Debug)]
    enum ProbeReply {
        Pong,
        NoReply,
        MiniFrame,
        ShortMiniFrame,
        WrongCall,
        WrongTimestamp,
        Ack,
    }

    fn answer_probe(listener: &UdpSocket, reply: ProbeReply) {
        let mut poke = [0u8; 64];
        let (length, from) = listener.recv_from(&mut poke).unwrap();
        assert!(from.ip().is_loopback());
        assert_eq!(length, 12);
        assert_eq!(&poke[10..12], &[6, 30]);
        let request_call = u16::from_be_bytes([poke[0], poke[1]]) & 0x7fff;
        let mut pong = [0u8; 12];
        pong[..2].copy_from_slice(&0x8001u16.to_be_bytes());
        pong[2..4].copy_from_slice(&request_call.to_be_bytes());
        pong[4..8].copy_from_slice(&poke[4..8]);
        pong[10..12].copy_from_slice(&[6, 3]);
        match reply {
            ProbeReply::Pong => {}
            ProbeReply::NoReply => return,
            ProbeReply::MiniFrame => pong[0] &= 0x7f,
            ProbeReply::ShortMiniFrame => {
                // A mini frame has a four-byte header and does not confirm an IAX control probe.
                pong[0] &= 0x7f;
                assert_eq!(listener.send_to(&pong[..4], from).unwrap(), 4);
                return;
            }
            ProbeReply::WrongCall => pong[3] ^= 1,
            ProbeReply::WrongTimestamp => pong[7] ^= 1,
            ProbeReply::Ack => pong[11] = 4,
        }
        assert_eq!(listener.send_to(&pong, from).unwrap(), pong.len());
    }

    #[test]
    fn local_iax_listener_must_return_a_matching_pong_before_adoption() {
        for (reply, matching) in [
            (ProbeReply::WrongCall, false),
            (ProbeReply::ShortMiniFrame, false),
            (ProbeReply::Pong, true),
        ] {
            let listener = loopback_listener();
            let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
            std::thread::scope(|scope| {
                let responder = scope.spawn(|| answer_probe(&listener, reply));
                assert_eq!(bound_endpoint(port), matching);
                responder.join().unwrap();
            });
        }
    }

    #[test]
    fn a_connected_udp_owner_without_an_iax_listener_refuses_readiness() {
        let owner = loopback_listener();
        let address = owner.local_addr().unwrap();
        // The port stays reserved, but this owner can receive only from its own port.
        // The kernel reports refusal to the independently bound readiness socket.
        owner.connect(address).unwrap();
        let port = NonZeroU16::new(address.port()).unwrap();
        assert_eq!(
            confirms_listener(Ipv4Addr::LOCALHOST, port)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::ConnectionRefused
        );
        assert!(!bound_endpoint(port));
    }

    #[test]
    fn local_iax_listener_can_answer_a_retransmitted_readiness_probe() {
        let listener = loopback_listener();
        let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
        std::thread::scope(|scope| {
            let responder = scope.spawn(|| {
                answer_probe(&listener, ProbeReply::NoReply);
                answer_probe(&listener, ProbeReply::Pong);
            });
            assert!(
                bound_endpoint(port),
                "a lost readiness probe must be retried"
            );
            responder.join().unwrap();
        });
    }

    #[test]
    fn listener_replacement_reverses_on_failed_probe_and_drains_the_old_peer() {
        thread_local! {
            static PEER: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
            static GRANT: Cell<bool> = const { Cell::new(true) };
            static CANCELLATIONS: Cell<usize> = const { Cell::new(0) };
        }
        unsafe extern "C" fn authorize(
            _: *const abi::rptadv_asl_identity_v1,
            remote: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            proof: *mut *mut c_void,
        ) -> i32 {
            // SAFETY: the frontend borrows the incoming node string for this callback.
            if unsafe { borrowed(remote, 63) } != Some("2000") {
                return -1;
            }
            // SAFETY: this fixture is registered for the one permitted incoming call.
            if GRANT.get() {
                unsafe { proof.write(ptr::dangling_mut::<u8>().cast()) };
            }
            0
        }
        unsafe extern "C" fn complete(_: *mut c_void, peer: *mut c_void) -> i32 {
            if peer.is_null() {
                CANCELLATIONS.set(CANCELLATIONS.get() + 1);
            }
            PEER.set(peer);
            0
        }

        crate::fixture::reset();
        let mut host = HostServicesOwner::new();
        host.install_asl().unwrap();
        let context = host.descriptor().context;
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(authorize),
            complete: Some(complete),
        };
        let incumbent = loopback_listener();
        let replacement = loopback_listener();
        let account = |listener: &UdpSocket, wire, generation| {
            // SAFETY: absent registration uses empty spans and no version.
            let mut row: abi::rptadv_asl_account_v2 = unsafe { std::mem::zeroed() };
            row.struct_size = size_of::<abi::rptadv_asl_account_v2>() as u32;
            row.abi_version = 2;
            row.id = identity(Authority {
                station: [1; 16],
                account: [2; 16],
                generation: NonZeroU64::new(generation).unwrap(),
                wire: NonZeroU64::new(wire).unwrap(),
                port: NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap(),
            });
            row.jitter_min_ms = 20;
            row.jitter_initial_ms = 40;
            row.jitter_max_ms = 100;
            row
        };
        let prepare = |basis, attempt, rows: &[abi::rptadv_asl_account_v2]| {
            let mut token = ptr::null_mut();
            assert_eq!(
                unsafe {
                    OPERATIONS.prepare.unwrap()(
                        context,
                        basis,
                        attempt,
                        rows.as_ptr(),
                        rows.len(),
                        &admission,
                        &mut token,
                    )
                },
                0
            );
            assert!(!token.is_null());
            token
        };
        let step = |token, phase| unsafe { OPERATIONS.step.unwrap()(context, token, phase) };
        let finish = |token, phase| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let status = step(token, phase);
                if status != 1 {
                    break status;
                }
                assert!(Instant::now() < deadline, "phase {phase} did not finish");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let apply = |token, listener: &UdpSocket, reply| {
            std::thread::scope(|scope| {
                let responder = scope.spawn(|| {
                    answer_probe(listener, reply);
                    if matches!(reply, ProbeReply::NoReply) {
                        answer_probe(listener, reply);
                    }
                });
                let result = finish(token, 1);
                responder.join().unwrap();
                result
            })
        };

        let original = account(&incumbent, 1000, 1);
        let mut transport = Listeners::default();
        let original_authority = authority(&original.id).unwrap();
        let first_ticket = NonZeroU64::new(1).unwrap();
        let second_ticket = NonZeroU64::new(2).unwrap();
        transport
            .prepare(None, first_ticket, &[original_authority])
            .unwrap();
        assert!(transport.prepare(None, second_ticket, &[]).is_err());
        assert!(transport.reverse(second_ticket).is_err());
        transport.finish(first_ticket).unwrap();
        transport
            .prepare(Some(first_ticket), second_ticket, &[])
            .unwrap();
        transport.reverse(second_ticket).unwrap();
        let first = prepare(0, 1, std::slice::from_ref(&original));
        assert_eq!(step(first, 0), -1);
        assert_eq!(apply(first, &incumbent, ProbeReply::Pong), 0);
        assert_eq!(finish(first, 2), 0);
        assert_eq!(finish(first, 4), 0);
        // Every rejected replacement clears its token and leaves the original account observable.
        let reject = |rows: *const abi::rptadv_asl_account_v2,
                      count: usize,
                      table: *const abi::rptadv_asl_admission_v1| {
            let mut token = ptr::from_ref(&original).cast_mut().cast::<c_void>();
            assert_eq!(
                unsafe {
                    OPERATIONS.prepare.unwrap()(context, 1, 2, rows, count, table, &mut token)
                },
                -1
            );
            assert!(token.is_null());
            let mut status = u32::MAX;
            assert_eq!(
                unsafe { OPERATIONS.observe.unwrap()(context, &original.id, &mut status) },
                0
            );
            assert_eq!(status, 0);
        };
        let next = account(&replacement, 1000, 2);
        for change in [
            (|r: &mut abi::rptadv_asl_account_v2| r.struct_size -= 1) as fn(&mut _),
            |r| r.abi_version = 1,
            |r| r.jitter_authored = 2,
            |r| r.admission_changed = 2,
            |r| r.id.reserved = 1,
            |r| r.id.station_uuid = [0; 16],
            |r| r.id.account_uuid = [0; 16],
            |r| r.registration_credential.length = 1,
        ] {
            let mut row = next;
            change(&mut row);
            reject(&row, 1, &admission);
        }
        let long_url = vec![b'a'; 4 * 1024 * 1024 + 1];
        let mut row = next;
        row.registration_url = abi::rptadv_peer_bytes_v1 {
            data: long_url.as_ptr(),
            length: long_url.len(),
        };
        reject(&row, 1, &admission);
        let mut observed = u32::MAX;
        assert_eq!(
            unsafe { OPERATIONS.observe.unwrap()(context, ptr::null(), &mut observed) },
            -1
        );
        assert_eq!(observed, 0);
        assert_eq!(
            unsafe { OPERATIONS.observe.unwrap()(context, &original.id, ptr::null_mut()) },
            -1
        );
        assert_eq!(
            unsafe {
                OPERATIONS.prepare.unwrap()(context, 1, 2, &next, 1, &admission, ptr::null_mut())
            },
            -1
        );
        reject(&next, 1, ptr::null());
        // Each offset still has a full record of storage. Only its alignment is invalid;
        // the ABI must reject it before reading input or writing either output.
        fn byte_offset<T>(storage: *const T) -> *const T {
            storage.cast::<u8>().wrapping_add(1).cast()
        }
        let rows = [next; 2];
        let tables = [admission; 2];
        reject(byte_offset(rows.as_ptr()), 1, &admission);
        reject(&next, 1, byte_offset(tables.as_ptr()));
        let mut tokens = [ptr::from_ref(&original).cast_mut().cast::<c_void>(); 2];
        let original_tokens = tokens;
        let output = tokens.as_mut_ptr().cast::<u8>().wrapping_add(1).cast();
        assert_eq!(
            unsafe { OPERATIONS.prepare.unwrap()(context, 1, 2, &next, 1, &admission, output) },
            -1
        );
        assert_eq!(tokens, original_tokens);
        let mut status = [u32::MAX; 2];
        let output = status.as_mut_ptr().cast::<u8>().wrapping_add(1).cast();
        assert_eq!(
            unsafe { OPERATIONS.observe.unwrap()(context, &original.id, output) },
            -1
        );
        assert_eq!(status, [u32::MAX; 2]);
        let over_limit = vec![next; 32_769];
        reject(over_limit.as_ptr(), over_limit.len(), &admission);
        reject(ptr::null(), 1, &admission);
        assert_eq!(
            unsafe { OPERATIONS.step.unwrap()(ptr::null_mut(), ptr::null_mut(), 1) },
            -1
        );
        for change in [
            (|t: &mut abi::rptadv_asl_admission_v1| t.struct_size -= 1) as fn(&mut _),
            |t| t.abi_version = 2,
            |t| t.authorize = None,
            |t| t.complete = None,
        ] {
            let mut table = admission;
            change(&mut table);
            reject(&next, 1, &table);
        }
        let handoff = host.asl_incoming("1000").unwrap();
        let source = crate::application::IncomingIdentity {
            local: "1000".into(),
            remote: "2000".into(),
            address: "127.0.0.1".into(),
        };
        let unlisted = crate::application::IncomingIdentity {
            local: source.local.clone(),
            remote: "2001".into(),
            address: source.address.clone(),
        };
        assert!(
            handoff
                .answer(&unlisted, ptr::dangling_mut::<u8>().cast())
                .is_err()
        );
        assert_eq!(CANCELLATIONS.get(), 0);
        crate::fixture::host(|state| state.clean());
        GRANT.set(false);
        assert!(
            handoff
                .answer(&source, ptr::dangling_mut::<u8>().cast())
                .is_err()
        );
        assert_eq!(CANCELLATIONS.get(), 0);
        crate::fixture::host(|state| state.clean());
        GRANT.set(true);
        let answer = handoff.answer(&source, ptr::dangling_mut::<u8>().cast());
        let raw = PEER.replace(ptr::null_mut());
        // SAFETY: the completed handoff transfers one owned wrapper to this fixture.
        let peer = (!raw.is_null()).then(|| unsafe { Box::from_raw(raw.cast::<PeerHandle>()) });
        assert!(answer.is_ok());
        let peer = peer.expect("accepted incumbent peer");
        drop(handoff);
        crate::fixture::host(|state| assert_eq!(state.channels, 1));

        // One chan_iax2 owner cannot publish a second listener port for another station.
        let mut other = account(&replacement, 1200, 2);
        other.id.station_uuid = [3; 16];
        other.id.account_uuid = [4; 16];
        let incompatible = prepare(1, 2, &[account(&incumbent, 1000, 1), other]);
        assert_eq!(finish(incompatible, 1), -1);
        assert!(host.asl_incoming("1000").is_some());
        assert!(host.asl_incoming("1200").is_none());
        assert!(host.asl_incoming("01000").is_none());
        assert_eq!(finish(incompatible, 3), 0);
        assert_eq!(finish(incompatible, 4), 0);
        crate::fixture::host(|state| assert_eq!(state.channels, 1));

        let a = authority(&original.id).unwrap();
        let frontend = frontend(context).unwrap();
        let rows = frontend.shared.lock().published.clone();
        let other_station = [3; 16];
        {
            let mut registry = PeerRegistry::default();
            registry.calls.insert(NonZeroU64::new(1).unwrap(), a);
            registry.fence(&BTreeSet::from([other_station]));
            assert!(
                registry.drained(&rows),
                "an unaffected live call cannot delay another station"
            );
            registry.fence(&BTreeSet::from([a.station]));
            registry.admissions.insert(a.station, 1);
            assert!(
                !registry.drained(&rows),
                "a captured incoming call still holds the fence"
            );
            registry.admissions.remove(&a.station);
            assert!(
                registry.drained(&rows),
                "a retained authority keeps its published call"
            );
        }
        let next = account(&replacement, 1200, 2);
        for (attempt, reply) in [
            (3, ProbeReply::WrongCall),
            (4, ProbeReply::NoReply),
            (5, ProbeReply::MiniFrame),
            (6, ProbeReply::WrongTimestamp),
            (7, ProbeReply::Ack),
        ] {
            let failed = prepare(1, attempt, std::slice::from_ref(&next));
            assert_eq!(apply(failed, &replacement, reply), -1, "{reply:?}");
            assert!(host.asl_incoming("1000").is_none());
            assert!(host.asl_incoming("1200").is_none());
            assert_eq!(finish(failed, 3), 0);
            assert_eq!(finish(failed, 4), 0);
            assert!(host.asl_incoming("1000").is_some());
            assert!(host.asl_incoming("1200").is_none());
            crate::fixture::host(|state| assert_eq!(state.channels, 1));
        }

        let retry = prepare(1, 8, std::slice::from_ref(&next));
        assert_eq!(apply(retry, &replacement, ProbeReply::Pong), 0);
        assert_eq!(finish(retry, 2), 0);
        assert_eq!(step(retry, 4), 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while frontend
            .shared
            .lock()
            .pending
            .as_ref()
            .and_then(|p| p.reply)
            != Some((4, 1))
        {
            assert!(
                Instant::now() < deadline,
                "old peer did not defer listener finalization"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(peer);
        crate::fixture::host(|state| state.clean());
        assert_eq!(finish(retry, 4), 0);
        assert!(host.asl_incoming("1000").is_none());
        assert!(host.asl_incoming("1200").is_some());
        // Each incoming dialplan channel has its own PBX thread and fixture accounting.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let handoff = frontend.incoming("1200").unwrap();
                    let source = crate::application::IncomingIdentity {
                        local: "1200".into(),
                        ..source
                    };
                    let cancelled = handoff.answer_with(&source, || {
                        let io = unsafe { source.handoff(ptr::dangling_mut::<u8>().cast(), 4096) }?;
                        assert!(!frontend.close_ingress());
                        Ok(io)
                    });
                    assert!(cancelled.is_err());
                    assert!(PEER.get().is_null());
                    assert_eq!(CANCELLATIONS.get(), 1);
                    crate::fixture::host(|state| state.clean());
                    drop(handoff);
                })
                .join()
                .unwrap();
        });
        assert!(
            frontend.close_ingress(),
            "the retiring call released its captured admission"
        );
        frontend.open_ingress();
        // Keep an actual HTTPS exchange in flight across reversal of the PBX listener receipt.
        let registrar = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        registrar.set_nonblocking(true).unwrap();
        let url = format!("https://{}/", registrar.local_addr().unwrap());
        let span = |value: &[u8]| abi::rptadv_peer_bytes_v1 {
            data: value.as_ptr(),
            length: value.len(),
        };
        let registered = abi::rptadv_asl_account_v2 {
            registration_url: span(url.as_bytes()),
            registration_credential: span(b"fixture-only"),
            registration_interval_s: 600,
            record_version: [3; 16],
            ..next
        };
        let ticket = prepare(8, 9, &[registered]);
        assert_eq!(apply(ticket, &replacement, ProbeReply::Pong), 0);
        assert_eq!(finish(ticket, 2), 0);
        assert_eq!(finish(ticket, 4), 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match registrar.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "registrar did not connect");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("registrar accept failed: {e}"),
            }
        };
        let removal = prepare(9, 10, &[]);
        for phase in [1, 3] {
            assert_eq!(step(removal, phase), 1);
            let deadline = Instant::now() + Duration::from_secs(5);
            while frontend
                .shared
                .lock()
                .pending
                .as_ref()
                .and_then(|p| p.reply)
                != Some((phase, 1))
            {
                assert!(Instant::now() < deadline, "expected pending phase {phase}");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        for phase in [1, 2, 4] {
            assert_eq!(finish(removal, phase), -1);
        }
        let previous_serial = frontend.shared.lock().registrar_serial;
        frontend.shared.lock().next_registrar_start = Some(ManagedRegistrar::refuse_worker_start);
        drop(stream);
        drop(registrar);
        assert_eq!(finish(removal, 3), -1);
        let restored_serial = frontend.shared.lock().registrar_serial;
        assert_eq!(restored_serial, previous_serial + 1);
        assert_eq!(finish(removal, 4), -1);
        assert_eq!(finish(removal, 3), 0);
        assert_eq!(frontend.shared.lock().registrar_serial, restored_serial);
        assert_eq!(finish(removal, 4), 0);
        let mut status = 0;
        assert_eq!(unsafe { observe(context, &next.id, &mut status) }, 0);
        assert!(matches!(status, 2 | 4));
        check_originate_retirement(&host, &original.id, &next.id, &replacement);
    }

    fn check_originate_retirement(
        host: &HostServicesOwner,
        previous: &abi::rptadv_asl_identity_v1,
        selected: &abi::rptadv_asl_identity_v1,
        replacement: &UdpSocket,
    ) {
        enum DialPermit<'a> {
            Keep,
            CancelBeforeDial,
            CancelAfterNegotiation,
            Retire(&'a HostServicesOwner, &'a Cell<Option<bool>>),
        }

        unsafe extern "C" fn current(context: *mut c_void) -> u32 {
            // SAFETY: the originate call synchronously borrows the retained permit.
            let action = unsafe { &*context.cast::<DialPermit<'_>>() };
            match action {
                DialPermit::CancelBeforeDial => 0,
                _ if !crate::fixture::host(|state| !state.write_rates.is_empty()) => 1,
                DialPermit::Keep => 1,
                DialPermit::CancelAfterNegotiation => 0,
                DialPermit::Retire(host, ready) => {
                    ready.set(Some(host.close_asl_ingress()));
                    1
                }
            }
        }

        let endpoint = replacement.local_addr().unwrap().to_string();
        let bytes = |value: &str| abi::rptadv_peer_bytes_v1 {
            data: value.as_ptr(),
            length: value.len(),
        };
        // C callers must supply writable, pointer-aligned result storage. Neither error
        // may consult the owner or start dialing.
        #[repr(align(16))]
        struct ResultBytes([u8; 32]);
        let mut guard = ResultBytes([0x5a; 32]);
        let unaligned = guard.0[1..].as_mut_ptr().cast::<*mut c_void>();
        assert!(!unaligned.is_aligned());
        for out in [ptr::null_mut(), unaligned] {
            let code = unsafe {
                OPERATIONS.originate.unwrap()(
                    host.descriptor().context,
                    selected,
                    bytes("2000"),
                    bytes(&endpoint),
                    960,
                    Some(current),
                    ptr::from_ref(&DialPermit::Keep).cast_mut().cast(),
                    out,
                )
            };
            assert_eq!(code, -1);
            assert_eq!(guard.0, [0x5a; 32]);
            crate::fixture::host(|state| state.clean());
        }
        let dial_with = |id, destination: &str, remote: &str, maximum, action: &DialPermit<'_>| {
            crate::fixture::host(|state| state.write_rates.clear());
            let mut raw = ptr::null_mut();
            // SAFETY: the call borrows live identity, route and callback state synchronously.
            let code = unsafe {
                OPERATIONS.originate.unwrap()(
                    host.descriptor().context,
                    id,
                    bytes(remote),
                    bytes(destination),
                    maximum,
                    Some(current),
                    ptr::from_ref(action).cast_mut().cast(),
                    &mut raw,
                )
            };
            // SAFETY: a non-null result transfers one unique Asterisk peer wrapper.
            let peer = (!raw.is_null()).then(|| unsafe { Box::from_raw(raw.cast::<PeerHandle>()) });
            (code, peer)
        };
        let dial = |id, destination: &str, action: &DialPermit<'_>| {
            dial_with(id, destination, "2000", 960, action)
        };
        let refused = |(code, peer): (i32, Option<Box<PeerHandle>>)| {
            assert_eq!(code, -1);
            assert!(peer.is_none());
            crate::fixture::host(|state| state.clean());
        };

        crate::fixture::host(|state| {
            state.dial_target = Some((format!("radio@{endpoint}/2000"), "1200".into()));
            state.native = 3;
        });
        for (remote, maximum) in [("2000", 0), ("", 960), ("node", 960)] {
            refused(dial_with(
                selected,
                &endpoint,
                remote,
                maximum,
                &DialPermit::Keep,
            ));
            crate::fixture::host(|state| assert!(state.write_rates.is_empty()));
        }
        // A directory host without a resolved port cannot reserve a native channel.
        for unresolved in ["127.0.0.1", "127.0.0.1:0"] {
            refused(dial(selected, unresolved, &DialPermit::Keep));
            crate::fixture::host(|state| assert!(state.write_rates.is_empty()));
        }
        refused(dial(selected, &endpoint, &DialPermit::CancelBeforeDial));
        crate::fixture::host(|state| assert!(state.write_rates.is_empty()));
        refused(dial(previous, &endpoint, &DialPermit::Keep));
        crate::fixture::host(|state| {
            assert!(state.write_rates.is_empty());
            state.failure = 20;
        });
        refused(dial(selected, &endpoint, &DialPermit::Keep));
        crate::fixture::host(|state| {
            assert!(state.write_rates.is_empty());
            state.failure = 0;
        });
        refused(dial(
            selected,
            &endpoint,
            &DialPermit::CancelAfterNegotiation,
        ));
        crate::fixture::host(|state| assert_eq!(state.write_rates.len(), 1));

        let (code, peer) = dial(selected, &endpoint, &DialPermit::Keep);
        assert_eq!(code, 0);
        let peer = peer.unwrap();
        let PeerHandle::Iax(call) = peer.as_ref() else {
            panic!("expected negotiated IAX peer");
        };
        assert_eq!(
            (call.local.as_str(), call.remote.as_str()),
            ("1200", "2000")
        );
        assert_eq!(call.io.rate(), 8_000);
        drop(peer);
        crate::fixture::host(|state| state.clean());

        let held = host.asl_incoming("1200").unwrap();
        let ready = Cell::new(None);
        refused(dial(selected, &endpoint, &DialPermit::Retire(host, &ready)));
        assert_eq!(ready.get(), Some(false));
        assert!(host.asl_incoming("1200").is_none());
        assert!(
            !host.close_asl_ingress(),
            "the other handoff still owns ingress"
        );
        drop(held);
        let until = Instant::now() + Duration::from_secs(5);
        while !host.close_asl_ingress() {
            assert!(
                Instant::now() < until,
                "retired dial did not release its admission"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn configured_playout_is_rejected_before_native_adoption_and_inherited_defaults_remain_dormant()
    {
        unsafe extern "C" fn authorize(
            _: *const abi::rptadv_asl_identity_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: *mut *mut c_void,
        ) -> i32 {
            -1
        }
        unsafe extern "C" fn complete(_: *mut c_void, _: *mut c_void) -> i32 {
            1
        }
        let table = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(authorize),
            complete: Some(complete),
        };
        let mut state = State::default();
        let mut row: abi::rptadv_asl_account_v2 = unsafe { std::mem::zeroed() };
        row.struct_size = size_of::<abi::rptadv_asl_account_v2>() as u32;
        row.abi_version = 2;
        row.id.station_uuid = [1; 16];
        row.id.account_uuid = [2; 16];
        row.id.generation = 1;
        row.id.wire = 1000;
        row.id.udp_port = 4569;
        row.jitter_min_ms = 20;
        row.jitter_initial_ms = 40;
        row.jitter_max_ms = 100;
        row.jitter_authored = 1;
        assert!(unsafe { state.selection(0, 1, &[row], CodecOrders::new(), table) }.is_none());
        row.jitter_authored = 0;
        for initial in [10, 101] {
            row.jitter_initial_ms = initial;
            assert!(unsafe { state.selection(0, 1, &[row], CodecOrders::new(), table) }.is_none());
            assert!(state.published.is_empty());
        }
        row.jitter_initial_ms = 40;
        assert!(unsafe { state.selection(0, 1, &[row], CodecOrders::new(), table) }.is_some());
        assert!(state.published.is_empty());
    }
}
