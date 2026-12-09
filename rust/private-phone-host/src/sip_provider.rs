//! Thread-confined SIP registration and incoming-call contexts and retained neutral descriptor leases.
//! The composition owns the servicing thread and must join it before dropping its provider.
use libloading::Library;
use std::{cell::Cell, ffi::c_void, fmt, mem::size_of, path::Path, ptr::NonNull, sync::Arc};

/// Redacted provider failure; no native reason, endpoint or credential is retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The selected shared object could not be opened.
    Load,
    /// The descriptor or returned record violates the neutral contract.
    Contract,
    /// The provider rejected an operation with its numeric ABI status.
    Status(i32),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load => f.write_str("cannot load SIP registration provider"),
            Self::Contract => f.write_str("invalid SIP registration provider contract"),
            Self::Status(code) => write!(f, "SIP registration provider returned {code}"),
        }
    }
}
impl std::error::Error for Error {}

#[repr(C)]
#[derive(Clone, Copy)]
struct Span {
    data: *const u8,
    length: usize,
}
impl From<&str> for Span {
    fn from(s: &str) -> Self {
        Self {
            data: s.as_ptr(),
            length: s.len(),
        }
    }
}
#[repr(C)]
struct Config {
    struct_size: u32,
    expires: u32,
    generation: u64,
    bind: Span,
    next_hop: Span,
    registrar: Span,
    aor: Span,
    username: Span,
    password: Span,
}

/// Borrowed preparation input; create copies every retained value without sending REGISTER.
pub struct Settings<'a> {
    /// Nonzero immutable account generation.
    pub generation: u64,
    /// Requested registration lifetime, in seconds.
    pub expires: u16,
    /// Numeric local SocketAddr; port zero selects an ephemeral port.
    pub bind: &'a str,
    /// Prepared numeric remote SocketAddr.
    pub next_hop: &'a str,
    /// SIP registrar authority, distinct from its resolved transport endpoint.
    pub registrar: &'a str,
    /// SIP address of record, with any username URI escaping already applied.
    pub aor: &'a str,
    /// Literal Digest username.
    pub username: &'a str,
    /// Literal private credential, never formatted in diagnostics.
    pub password: &'a str,
}

/// Authoritative numeric snapshot. State values follow the versioned provider header.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// Complete writable record size.
    pub struct_size: u32,
    /// Prepared=0, registering=1, registered=2, removing=3, removed=4,
    /// failed=5, stopping=6, stopped=7, shutdown-failed=8.
    pub state: u32,
    /// Immutable account generation.
    pub generation: u64,
    /// Monotonic provider observation sequence.
    pub sequence: u64,
    /// Numeric SIP response, never untrusted reason text.
    pub sip_status: u32,
    /// Last accepted matching Contact expiry, in seconds.
    pub accepted_expires: u32,
    /// Saturating successful initial/refresh response count.
    pub registrations: u32,
    /// Saturating count of replaced events in the provider's bounded queue.
    pub events_dropped: u32,
}
impl Default for Status {
    fn default() -> Self {
        Self {
            struct_size: size_of::<Self>() as u32,
            state: 0,
            generation: 0,
            sequence: 0,
            sip_status: 0,
            accepted_expires: 0,
            registrations: 0,
            events_dropped: 0,
        }
    }
}

/// Current call ownership, retained independently of registration observations.
#[repr(C)]
#[derive(Clone)]
pub struct Call {
    struct_size: u32,
    /// Invited=1, answered=2, established=3, closing=4, terminated=5.
    pub state: u32,
    /// Immutable account generation.
    pub generation: u64,
    /// Nonzero token, never reused within this account generation.
    pub call: u64,
    /// Numeric SIP status; no untrusted reason/header text.
    pub sip_status: u32,
    offer_length: u32,
    offer: [u8; 4096],
    source_family: u16,
    source_port: u16,
    source: [u8; 16],
    /// Incoming=0, outgoing=1; direction is not mailbox/control authority.
    pub direction: u32,
    /// The exact pending outgoing INVITE has received a real 180 response.
    pub alerting_seen: u32,
    /// Terminal INVITE rejection retained across later teardown notifications.
    pub invite_failure_status: u32,
}
impl Default for Call {
    fn default() -> Self {
        Self {
            struct_size: size_of::<Self>() as u32,
            state: 0,
            generation: 0,
            call: 0,
            sip_status: 0,
            offer_length: 0,
            offer: [0; 4096],
            source_family: 0,
            source_port: 0,
            source: [0; 16],
            direction: 0,
            alerting_seen: 0,
            invite_failure_status: 0,
        }
    }
}
impl Call {
    /// Remote offer, provisional description or final answer, scoped to this call.
    pub fn offer(&self) -> &[u8] {
        &self.offer[..self.offer_length as usize]
    }

    /// Actual source socket address copied from the native transport, never Via or Caller-ID.
    pub fn source(&self) -> Result<std::net::SocketAddr, Error> {
        let ip = match self.source_family {
            4 => std::net::IpAddr::V4(std::net::Ipv4Addr::from(
                <[u8; 4]>::try_from(&self.source[..4]).expect("fixed address extent"),
            )),
            6 => std::net::IpAddr::V6(std::net::Ipv6Addr::from(self.source)),
            _ => return Err(Error::Contract),
        };
        if self.source_port == 0 {
            return Err(Error::Contract);
        }
        Ok(std::net::SocketAddr::new(ip, self.source_port))
    }

    fn validate(&self, generation: u64) -> Result<(), Error> {
        let absent_answer = self.direction == 1
            && matches!(self.state, 1 | 4 | 5)
            && self.offer_length == 0
            && self.source_family == 0
            && self.source_port == 0
            && self.source == [0; 16];
        if self.struct_size != size_of::<Self>() as u32
            || self.generation != generation
            || self.call == 0
            || !(1..=5).contains(&self.state)
            || self.direction > 1
            || self.alerting_seen > 1
            || (self.direction == 0 && (self.alerting_seen != 0 || self.invite_failure_status != 0))
            || (self.invite_failure_status != 0
                && (self.state < 4 || !(300..=699).contains(&self.invite_failure_status)))
            || self.offer_length as usize > self.offer.len()
            || (!absent_answer && (self.source().is_err() || self.offer_length == 0))
        {
            return Err(Error::Contract);
        }
        Ok(())
    }
}

type CallOriginate = unsafe extern "C" fn(*mut c_void, u64, Span, Span, *mut u64) -> i32;
type ProvisionalRead = unsafe extern "C" fn(*mut c_void, u64, u64, *mut Call) -> i32;
type CallRead = unsafe extern "C" fn(*mut c_void, u64, *mut Call) -> i32;
type CallResponse = unsafe extern "C" fn(*mut c_void, u64, u64, u32, Span) -> i32;
type CallAction = unsafe extern "C" fn(*mut c_void, u64, u64) -> i32;
type Action = unsafe extern "C" fn(*mut c_void, u64) -> i32;
type Read = unsafe extern "C" fn(*mut c_void, u64, *mut Status) -> i32;
#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    struct_size: u32,
    abi_version: u32,
    capability: [u8; 16],
    create: Option<unsafe extern "C" fn(*const Config, *mut *mut c_void) -> i32>,
    service: Option<Action>,
    next_event: Option<Read>,
    status: Option<Read>,
    register_account: Option<Action>,
    unregister_account: Option<Action>,
    shutdown: Option<Action>,
    destroy: Option<Action>,
    next_call: Option<CallRead>,
    respond_call: Option<CallResponse>,
    hangup_call: Option<CallAction>,
    release_call: Option<CallAction>,
    originate_call: Option<CallOriginate>,
    acknowledge_call: Option<CallAction>,
    first_provisional: Option<ProvisionalRead>,
}
impl Descriptor {
    unsafe fn read(pointer: *const Self) -> Result<Self, Error> {
        if pointer.is_null() {
            return Err(Error::Contract);
        }
        let size = unsafe { std::ptr::addr_of!((*pointer).struct_size).read_unaligned() } as usize;
        if size < size_of::<Self>() {
            return Err(Error::Contract);
        }
        if unsafe { std::ptr::addr_of!((*pointer).abi_version).read_unaligned() } != 2 {
            return Err(Error::Contract);
        }
        let api = unsafe { pointer.read_unaligned() };
        if api.capability != *b"rptadv.sip\0\0\0\0\0\0"
            || api.originate_call.is_none()
            || api.acknowledge_call.is_none()
            || api.first_provisional.is_none()
            || ![
                api.create.is_some(),
                api.service.is_some(),
                api.next_event.is_some(),
                api.status.is_some(),
                api.register_account.is_some(),
                api.unregister_account.is_some(),
                api.shutdown.is_some(),
                api.destroy.is_some(),
                api.next_call.is_some(),
                api.respond_call.is_some(),
                api.hangup_call.is_some(),
                api.release_call.is_some(),
            ]
            .into_iter()
            .all(|present| present)
        {
            return Err(Error::Contract);
        }
        Ok(api)
    }
}

/// Immutable operations and their code lease, shareable before any context is created.
pub struct Provider {
    api: Descriptor,
    _library: Library,
}
impl Provider {
    /// Every loaded v2 provider supports originating and acknowledging calls.
    pub fn can_originate(&self) -> bool {
        true
    }
    /// Load the complete neutral ABI without creating a socket, context or thread.
    /// # Safety
    /// `path` identifies trusted native code. Keep this lease until all servicing
    /// threads are joined, including after the last successful context destruction.
    pub unsafe fn load(path: &Path) -> Result<Arc<Self>, Error> {
        let library = unsafe { Library::new(path) }.map_err(|_| Error::Load)?;
        let get = unsafe {
            library.get::<unsafe extern "C" fn() -> *const Descriptor>(
                b"rptadv_sip_adapter_descriptor_v2\0",
            )
        }
        .map_err(|_| Error::Contract)?;
        let api = unsafe { Descriptor::read(get()) }?;
        Ok(Arc::new(Self {
            api,
            _library: library,
        }))
    }
    /// Prepare one account on its sole future servicing thread; no REGISTER is sent.
    pub fn prepare(self: &Arc<Self>, settings: &Settings<'_>) -> Result<Account, Error> {
        let config = Config {
            struct_size: size_of::<Config>() as u32,
            expires: u32::from(settings.expires),
            generation: settings.generation,
            bind: settings.bind.into(),
            next_hop: settings.next_hop.into(),
            registrar: settings.registrar.into(),
            aor: settings.aor.into(),
            username: settings.username.into(),
            password: settings.password.into(),
        };
        let mut context = std::ptr::null_mut();
        let code = unsafe { self.api.create.unwrap()(&config, &mut context) };
        let context = prepared_owner(code, NonNull::new(context), || {
            // A failed provider can still hold native resources in this context.
            std::mem::forget(Arc::clone(self));
        })?;
        Ok(Account {
            context: Cell::new(Some(context)),
            provider: Arc::clone(self),
            generation: settings.generation,
        })
    }
}

/// One non-Send/non-Sync account. Every operation runs on its creating thread.
/// Explicit shutdown/service/destroy is required; a nonquiescent drop retains its code.
pub struct Account {
    context: Cell<Option<NonNull<c_void>>>,
    provider: Arc<Provider>,
    generation: u64,
}

fn operation_status(code: i32) -> Result<(), Error> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error::Status(code))
    }
}

fn prepared_owner(
    code: i32,
    context: Option<NonNull<c_void>>,
    retain_provider: impl FnOnce(),
) -> Result<NonNull<c_void>, Error> {
    if let Err(error) = operation_status(code) {
        if context.is_some() {
            retain_provider();
        }
        return Err(error);
    }
    context.ok_or(Error::Contract)
}

fn originated_token(code: i32, token: u64) -> Result<u64, Error> {
    operation_status(code)?;
    if token == 0 {
        return Err(Error::Contract);
    }
    Ok(token)
}

fn retire_context(
    has_context: bool,
    destroy: impl FnOnce() -> Result<(), Error>,
    retain_provider: impl FnOnce(),
) {
    if has_context && destroy().is_err() {
        retain_provider();
    }
}

fn status_snapshot(status: Status, generation: u64) -> Result<Status, Error> {
    if status.struct_size != size_of::<Status>() as u32
        || status.generation != generation
        || status.state > 8
    {
        return Err(Error::Contract);
    }
    Ok(status)
}

fn call_observation(code: i32, call: Call, generation: u64) -> Result<Option<Call>, Error> {
    match code {
        0 => {
            call.validate(generation)?;
            Ok(Some(call))
        }
        1 => Ok(None),
        _ => Err(Error::Status(code)),
    }
}

fn validate_provisional(call: &Call, token: u64) -> Result<(), Error> {
    if call.call != token
        || call.direction != 1
        || call.state != 1
        || !(101..200).contains(&call.sip_status)
        || call.offer_length == 0
    {
        return Err(Error::Contract);
    }
    Ok(())
}

impl Account {
    fn action(&self, action: Action) -> Result<(), Error> {
        let context = self.context.get().ok_or(Error::Contract)?;
        let code = unsafe { action(context.as_ptr(), self.generation) };
        operation_status(code)
    }
    /// Execute a bounded nonblocking native turn.
    pub fn service(&self) -> Result<(), Error> {
        self.action(self.provider.api.service.unwrap())
    }
    /// Send the first REGISTER only after committed product publication.
    pub fn activate(&self) -> Result<(), Error> {
        self.action(self.provider.api.register_account.unwrap())
    }
    /// Request removal of the current registration.
    pub fn unregister(&self) -> Result<(), Error> {
        self.action(self.provider.api.unregister_account.unwrap())
    }
    /// Begin asynchronous shutdown; continue servicing until state 7.
    pub fn shutdown(&self) -> Result<(), Error> {
        self.action(self.provider.api.shutdown.unwrap())
    }
    /// Return a checked, credential-free snapshot.
    pub fn status(&self) -> Result<Status, Error> {
        let mut status = Status::default();
        let context = self.context.get().ok_or(Error::Contract)?;
        let code = unsafe {
            self.provider.api.status.unwrap()(context.as_ptr(), self.generation, &mut status)
        };
        operation_status(code)?;
        status_snapshot(status, self.generation)
    }
    /// Poll one coalesced authoritative call observation. Terminal ownership
    /// persists until release_call even after this observation is consumed.
    pub fn next_call(&self) -> Result<Option<Call>, Error> {
        let context = self.context.get().ok_or(Error::Contract)?;
        let mut call = Call::default();
        let code = unsafe {
            self.provider.api.next_call.unwrap()(context.as_ptr(), self.generation, &mut call)
        };
        call_observation(code, call, self.generation)
    }
    /// First early answer for this exact caller-issued token, including after coalescing.
    pub fn first_provisional(&self, token: u64) -> Result<Option<Call>, Error> {
        let context = self.context.get().ok_or(Error::Contract)?;
        let mut call = Call::default();
        let code = unsafe {
            self.provider.api.first_provisional.unwrap()(
                context.as_ptr(),
                self.generation,
                token,
                &mut call,
            )
        };
        let call = call_observation(code, call, self.generation)?;
        if let Some(call) = &call {
            validate_provisional(call, token)?;
        }
        Ok(call)
    }
    /// Explicitly accept with bounded SDP or reject with 400..699 and empty SDP.
    pub fn respond_call(&self, call: u64, status: u32, answer: &[u8]) -> Result<(), Error> {
        let context = self.context.get().ok_or(Error::Contract)?;
        let code = unsafe {
            self.provider.api.respond_call.unwrap()(
                context.as_ptr(),
                self.generation,
                call,
                status,
                Span {
                    data: answer.as_ptr(),
                    length: answer.len(),
                },
            )
        };
        operation_status(code)
    }
    /// Originate one exact call using the retained local offer.
    pub fn originate_call(&self, destination: &str, offer: &[u8]) -> Result<u64, Error> {
        let action = self.provider.api.originate_call.unwrap();
        let context = self.context.get().ok_or(Error::Contract)?;
        let mut call = 0;
        let code = unsafe {
            action(
                context.as_ptr(),
                self.generation,
                destination.into(),
                Span {
                    data: offer.as_ptr(),
                    length: offer.len(),
                },
                &mut call,
            )
        };
        originated_token(code, call)
    }
    /// ACK a final answer only after the consumer has validated its media contract.
    pub fn acknowledge_call(&self, call: u64) -> Result<(), Error> {
        self.call_action(self.provider.api.acknowledge_call.unwrap(), call)
    }
    fn call_action(&self, action: CallAction, call: u64) -> Result<(), Error> {
        let context = self.context.get().ok_or(Error::Contract)?;
        let code = unsafe { action(context.as_ptr(), self.generation, call) };
        operation_status(code)
    }
    /// End one exact call, without releasing its terminal observation.
    pub fn hangup_call(&self, call: u64) -> Result<(), Error> {
        self.call_action(self.provider.api.hangup_call.unwrap(), call)
    }
    /// Release an exact terminal token; pending or stale tokens remain errors.
    pub fn release_call(&self, call: u64) -> Result<(), Error> {
        self.call_action(self.provider.api.release_call.unwrap(), call)
    }
    /// Destroy only a fully stopped context; pending/failed destruction retains ownership.
    pub fn destroy(&self) -> Result<(), Error> {
        self.action(self.provider.api.destroy.unwrap())?;
        self.context.set(None);
        Ok(())
    }
}
impl Drop for Account {
    fn drop(&mut self) {
        retire_context(
            self.context.get().is_some(),
            || self.destroy(),
            || {
                // Native callbacks and storage must retain the code until quiescence.
                std::mem::forget(Arc::clone(&self.provider));
            },
        );
    }
}

#[cfg(test)]
impl Provider {
    /// Use a signed refusal for activation while the released adapter owns the context.
    pub(crate) fn refuse_registration_for_test(provider: &mut Arc<Self>) {
        unsafe extern "C" fn refuse(_: *mut c_void, _: u64) -> i32 {
            -3
        }

        let owner = Arc::get_mut(provider).expect("fixture owns the loaded provider");
        owner.api.register_account = Some(refuse);
    }

    /// Refuse call collection and destruction once on this fixture's native owner.
    pub(crate) fn refuse_retirement_operations_for_test(provider: &mut Arc<Self>) {
        std::thread_local! {
            static NEXT_CALL: Cell<Option<(CallRead, bool)>> = const { Cell::new(None) };
            static DESTROY: Cell<Option<(Action, bool)>> = const { Cell::new(None) };
        }

        unsafe extern "C" fn next_call(
            context: *mut c_void,
            generation: u64,
            out: *mut Call,
        ) -> i32 {
            let Some((original, refused)) = NEXT_CALL.get() else {
                return -3;
            };
            if !refused {
                NEXT_CALL.set(Some((original, true)));
                return -3;
            }
            // SAFETY: The released callback receives the original owned context and output.
            unsafe { original(context, generation, out) }
        }

        unsafe extern "C" fn destroy(context: *mut c_void, generation: u64) -> i32 {
            let Some((original, refused)) = DESTROY.get() else {
                return -3;
            };
            if !refused {
                DESTROY.set(Some((original, true)));
                return 1;
            }
            // SAFETY: The released callback receives the original owned context and generation.
            unsafe { original(context, generation) }
        }

        let owner = Arc::get_mut(provider).expect("fixture owns the loaded provider");
        NEXT_CALL.set(Some((
            owner.api.next_call.replace(next_call).unwrap(),
            false,
        )));
        DESTROY.set(Some((owner.api.destroy.replace(destroy).unwrap(), false)));
    }

    /// Refuse shutdown and return the original action for cleanup on the same owner.
    pub(crate) fn refuse_shutdown_for_test(
        provider: &mut Arc<Self>,
    ) -> impl FnOnce(&Account) -> Result<usize, Error> + use<> {
        std::thread_local! {
            static ATTEMPTS: Cell<usize> = const { Cell::new(0) };
        }
        unsafe extern "C" fn refuse(_: *mut c_void, _: u64) -> i32 {
            ATTEMPTS.set(ATTEMPTS.get() + 1);
            -3
        }

        ATTEMPTS.set(0);
        let owner = Arc::get_mut(provider).expect("fixture owns the loaded provider");
        let shutdown = owner.api.shutdown.replace(refuse).unwrap();
        move |account| {
            account.action(shutdown)?;
            Ok(ATTEMPTS.get())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    unsafe extern "C" fn create(_: *const Config, _: *mut *mut c_void) -> i32 {
        -1
    }
    unsafe extern "C" fn action(_: *mut c_void, _: u64) -> i32 {
        0
    }
    unsafe extern "C" fn read(_: *mut c_void, _: u64, _: *mut Status) -> i32 {
        0
    }
    unsafe extern "C" fn call_read(_: *mut c_void, _: u64, _: *mut Call) -> i32 {
        1
    }
    unsafe extern "C" fn provisional(_: *mut c_void, _: u64, _: u64, _: *mut Call) -> i32 {
        1
    }
    unsafe extern "C" fn call_response(_: *mut c_void, _: u64, _: u64, _: u32, _: Span) -> i32 {
        0
    }
    unsafe extern "C" fn call_action(_: *mut c_void, _: u64, _: u64) -> i32 {
        0
    }
    unsafe extern "C" fn originate(_: *mut c_void, _: u64, _: Span, _: Span, _: *mut u64) -> i32 {
        0
    }
    fn descriptor() -> Descriptor {
        Descriptor {
            struct_size: size_of::<Descriptor>() as u32,
            abi_version: 2,
            capability: *b"rptadv.sip\0\0\0\0\0\0",
            create: Some(create),
            service: Some(action),
            next_event: Some(read),
            status: Some(read),
            register_account: Some(action),
            unregister_account: Some(action),
            shutdown: Some(action),
            destroy: Some(action),
            next_call: Some(call_read),
            respond_call: Some(call_response),
            hangup_call: Some(call_action),
            release_call: Some(call_action),
            originate_call: Some(originate),
            acknowledge_call: Some(call_action),
            first_provisional: Some(provisional),
        }
    }
    #[test]
    fn a_directory_cannot_supply_the_sip_provider() {
        // SAFETY: The fixture passes an existing directory, which cannot supply native code.
        let result = unsafe { Provider::load(&std::env::temp_dir()) };
        let Err(error) = result else {
            panic!("a directory was opened as the SIP registration provider");
        };
        assert_eq!(error, Error::Load);
        assert_eq!(error.to_string(), "cannot load SIP registration provider");
    }

    #[test]
    fn provider_snapshots_require_the_requested_account_and_call_phase() {
        let snapshot = Status {
            generation: 7,
            state: 2,
            ..Status::default()
        };
        assert_eq!(status_snapshot(snapshot, 7), Ok(snapshot));
        assert_eq!(status_snapshot(snapshot, 6), Err(Error::Contract));
        let short = Status {
            struct_size: snapshot.struct_size - 1,
            ..snapshot
        };
        let unknown = Status {
            state: 9,
            ..snapshot
        };
        for invalid in [short, unknown] {
            assert_eq!(status_snapshot(invalid, 7), Err(Error::Contract));
        }

        let provisional = Call {
            generation: 7,
            call: 3,
            direction: 1,
            state: 1,
            sip_status: 183,
            offer_length: 1,
            source_family: 4,
            source_port: 5060,
            source: [127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            ..Call::default()
        };
        assert!(matches!(
            call_observation(0, provisional.clone(), 7),
            Ok(Some(_))
        ));
        assert!(matches!(call_observation(1, Call::default(), 7), Ok(None)));
        assert!(matches!(
            call_observation(-2, Call::default(), 7),
            Err(Error::Status(-2))
        ));
        assert_eq!(validate_provisional(&provisional, 3), Ok(()));
        assert_eq!(validate_provisional(&provisional, 4), Err(Error::Contract));
        let invalid: [fn(&mut Call); 4] = [
            |value| value.direction = 0,
            |value| value.state = 2,
            |value| value.sip_status = 200,
            |value| value.offer_length = 0,
        ];
        for change in invalid {
            let mut value = provisional.clone();
            change(&mut value);
            assert_eq!(validate_provisional(&value, 3), Err(Error::Contract));
        }
        assert_eq!(operation_status(0), Ok(()));
        assert_eq!(operation_status(-2), Err(Error::Status(-2)));
    }

    #[test]
    fn failed_preparation_retains_provider_code_only_when_an_owner_remains() {
        let mut owner = 0;
        let owner = NonNull::from(&mut owner).cast();
        let retained = Cell::new(0);
        let retain = || retained.set(retained.get() + 1);
        for (code, context, expected) in [
            (0, Some(owner), Ok(owner)),
            (0, None, Err(Error::Contract)),
            (-3, None, Err(Error::Status(-3))),
            (-3, Some(owner), Err(Error::Status(-3))),
        ] {
            assert_eq!(prepared_owner(code, context, retain), expected);
        }
        assert_eq!(retained.get(), 1);
        assert_eq!(originated_token(0, 7), Ok(7));
        assert_eq!(originated_token(0, 0), Err(Error::Contract));
        assert_eq!(originated_token(-3, 7), Err(Error::Status(-3)));
    }

    #[test]
    fn account_retirement_keeps_the_provider_only_if_destruction_fails() {
        let attempted = Cell::new(0);
        let retained = Cell::new(0);
        for (has_context, result) in [
            (false, Err(Error::Contract)),
            (true, Ok(())),
            (true, Err(Error::Status(-3))),
        ] {
            retire_context(
                has_context,
                || {
                    attempted.set(attempted.get() + 1);
                    result
                },
                || retained.set(retained.get() + 1),
            );
        }
        assert_eq!(attempted.get(), 2);
        assert_eq!(retained.get(), 1);
    }

    #[test]
    fn nonquiescent_native_drop_retains_the_provider_code() {
        const CHILD: &str = "RPTADV_PRIVATE_SIP_DROP_CHILD";
        const TEST: &str =
            "sip_provider::tests::nonquiescent_native_drop_retains_the_provider_code";
        if std::env::var(CHILD).as_deref() != Ok(TEST) {
            // An abandoned native context is deliberately retained until this child exits.
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(CHILD, TEST)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed; 0 failed"),
                "native SIP drop child failed: {stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let listener = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let provider_path = std::env::var_os("RPTADV_SIP_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_sip_adapter.so.2".into());
        // SAFETY: The native test environment provides the released SIP adapter.
        let provider = unsafe { Provider::load(Path::new(&provider_path)) }.unwrap();
        let settings = Settings {
            generation: 7,
            expires: 60,
            bind: "127.0.0.1:0",
            next_hop: &endpoint,
            registrar: "sip:registrar.invalid",
            aor: "sip:synthetic@registrar.invalid",
            username: "synthetic",
            password: "test-only",
        };
        let account = provider.prepare(&settings).unwrap();
        assert_eq!(account.status().unwrap().state, 0);
        assert_eq!(account.destroy(), Err(Error::Status(1)));

        let retained_code = Arc::downgrade(&provider);
        assert_eq!(retained_code.strong_count(), 2);
        drop(account);
        drop(provider);
        assert_eq!(retained_code.strong_count(), 1);

        // A provider can report failure after allocating resources. Its live
        // context cannot be handed to the caller or have its code unloaded.
        type Create = unsafe extern "C" fn(*const Config, *mut *mut c_void) -> i32;
        std::thread_local! { static CREATE: Cell<Option<Create>> = const { Cell::new(None) }; }
        unsafe extern "C" fn fail_after_create(
            config: *const Config,
            out: *mut *mut c_void,
        ) -> i32 {
            let status = unsafe { CREATE.get().unwrap()(config, out) };
            if status == 0 { -3 } else { status }
        }
        let mut failing = unsafe { Provider::load(Path::new(&provider_path)) }.unwrap();
        let real_create = Arc::get_mut(&mut failing)
            .unwrap()
            .api
            .create
            .replace(fail_after_create);
        CREATE.set(real_create);
        let retained_code = Arc::downgrade(&failing);
        assert!(matches!(failing.prepare(&settings), Err(Error::Status(-3))));
        drop(failing);
        assert_eq!(retained_code.strong_count(), 1);
    }

    #[test]
    fn call_consumers_reject_registration_only_descriptor() {
        let mut table = descriptor();
        table.struct_size = (24 + size_of::<[usize; 8]>()) as u32;
        assert!(
            unsafe { Descriptor::read(&table) }.is_err(),
            "incoming call consumer requires the complete call tail"
        );
    }
    #[test]
    fn descriptor_requires_complete_identity_and_lifecycle_before_use() {
        let mut table = descriptor();
        assert!(unsafe { Descriptor::read(&table) }.is_ok());
        table.struct_size -= 1;
        assert!(unsafe { Descriptor::read(&table) }.is_err());
        table = descriptor();
        table.abi_version = 1;
        assert!(unsafe { Descriptor::read(&table) }.is_err());
        table = descriptor();
        table.capability[0] = 0;
        assert!(unsafe { Descriptor::read(&table) }.is_err());
        for absent in 0..15 {
            table = descriptor();
            match absent {
                0 => table.create = None,
                1 => table.service = None,
                2 => table.next_event = None,
                3 => table.status = None,
                4 => table.register_account = None,
                5 => table.unregister_account = None,
                6 => table.shutdown = None,
                7 => table.destroy = None,
                8 => table.next_call = None,
                9 => table.respond_call = None,
                10 => table.hangup_call = None,
                11 => table.release_call = None,
                12 => table.originate_call = None,
                13 => table.acknowledge_call = None,
                _ => table.first_provisional = None,
            }
            assert!(unsafe { Descriptor::read(&table) }.is_err());
        }
        assert!(unsafe { Descriptor::read(std::ptr::null()) }.is_err());
        let prefix = 4_u32;
        assert!(unsafe { Descriptor::read(std::ptr::from_ref(&prefix).cast()) }.is_err());
        assert_eq!(size_of::<Status>(), 40);
        assert_eq!(size_of::<Config>(), 16 + 12 * size_of::<usize>());
        assert_eq!(size_of::<Descriptor>(), 24 + size_of::<[usize; 15]>());
    }
    #[test]
    fn outgoing_offer_is_absent_until_a_validated_answer_arrives() {
        let mut call = Call {
            generation: 7,
            call: 1,
            state: 1,
            direction: 1,
            ..Call::default()
        };
        assert!(
            call.validate(7).is_ok(),
            "outgoing setup has no remote SDP yet"
        );
        for state in [4, 5] {
            call.state = state;
            assert!(
                call.validate(7).is_ok(),
                "failed outgoing setup still owns its token"
            );
        }
        for state in [2, 3] {
            call.state = state;
            assert_eq!(call.validate(7), Err(Error::Contract));
        }
        call.offer_length = 1;
        call.source_family = 4;
        call.source_port = 5060;
        assert!(call.validate(7).is_ok());
        call.direction = 2;
        assert_eq!(call.validate(7), Err(Error::Contract));
        call.direction = 0;
        assert!(call.validate(7).is_ok());
        call.offer_length = 0;
        assert_eq!(
            call.validate(7),
            Err(Error::Contract),
            "incoming admission requires an offer"
        );
    }
    #[test]
    fn v2_validates_call_identity_and_exact_transport_source() {
        let mut call = Call {
            generation: 7,
            call: 1,
            state: 1,
            offer_length: 1,
            source_family: 6,
            source_port: 5060,
            source: std::net::Ipv6Addr::LOCALHOST.octets(),
            ..Call::default()
        };
        assert_eq!(call.validate(7), Ok(()));
        assert_eq!(call.source(), Ok("[::1]:5060".parse().unwrap()));
        assert_eq!(call.validate(8), Err(Error::Contract));

        let invalid: [fn(&mut Call); 7] = [
            |record| record.struct_size -= 1,
            |record| record.call = 0,
            |record| record.state = 6,
            |record| record.source_port = 0,
            |record| record.offer_length = record.offer.len() as u32 + 1,
            |record| record.alerting_seen = 1,
            |record| record.invite_failure_status = 486,
        ];
        for change in invalid {
            let mut invalid = call.clone();
            change(&mut invalid);
            assert_eq!(invalid.validate(7), Err(Error::Contract));
        }

        // Only an outgoing call with no answer and an entirely empty source
        // may omit its transport. Partial source records are inconsistent.
        call.direction = 1;
        call.offer_length = 0;
        assert_eq!(call.validate(7), Err(Error::Contract));
        call.source_family = 0;
        assert_eq!(call.validate(7), Err(Error::Contract));
        call.source_port = 0;
        assert_eq!(call.validate(7), Err(Error::Contract));
        call.source = [0; 16];
        assert_eq!(call.validate(7), Ok(()));
    }

    #[test]
    fn v2_rejects_short_tables_and_invalid_progress() {
        assert_eq!(size_of::<Call>(), 4160);
        let mut table = descriptor();
        for size in std::mem::offset_of!(Descriptor, originate_call)..size_of::<Descriptor>() {
            table.struct_size = size as u32;
            assert!(unsafe { Descriptor::read(&table) }.is_err());
        }
        let mut call = Call {
            call: 1,
            generation: 7,
            direction: 1,
            state: 1,
            ..Call::default()
        };
        call.alerting_seen = 2;
        assert_eq!(call.validate(7), Err(Error::Contract));
        call.alerting_seen = 1;
        call.invite_failure_status = 407;
        assert_eq!(call.validate(7), Err(Error::Contract));
        call.state = 5;
        assert!(call.validate(7).is_ok());
        call.invite_failure_status = 200;
        assert_eq!(call.validate(7), Err(Error::Contract));
    }
}
