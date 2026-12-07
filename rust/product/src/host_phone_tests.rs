//! Pending phone calls have private control ownership, never a radio-peer slot.
use super::*;
use crate::management::native::AccountCredentials;
use rpt_advanced_core::command::LinkAction;
use rpt_advanced_core::config::resources::{
    candidate::ResourceScope, profiles::credentials::CredentialSlot,
};

fn mailbox_host_with(media: NativeMediaPreparer) -> Host {
    mailbox_host_with_rows(media, &[])
}

fn mailbox_host_with_rows(
    media: NativeMediaPreparer,
    extra: &[(Kind, &str, serde_json::Value)],
) -> Host {
    let mut rows = vec![(
        Kind::Mailbox,
        "100",
        json!({"first_name":"Chris","callsign":"KG0BP"}),
    )];
    rows.extend_from_slice(extra);
    let configuration = configuration("usb", &rows);
    let port = ResourceScope::Port(LOCAL.parse().unwrap());
    let mailbox = configuration.runtime().scopes[&port].mailboxes.effective["100"]
        .binding
        .id;
    let version = "ff000000-0000-4000-8000-000000000001".parse().unwrap();
    let pin = b"$argon2id$v=19$m=19456,t=2,p=1$c2l4dGVlbi1ieXRlLXNhbHQ$JJvcFomwgumB44bmQdOCEbN00saqrIis8c6S0WG6Kzw";
    let credentials = AccountCredentials::fixture(&[(mailbox, CredentialSlot::Pin, version, pin)]);
    Host::fixture_start_with_credentials(
        configuration,
        media,
        services(),
        Instant::now(),
        clock(),
        None,
        credentials,
    )
    .unwrap()
}

fn mailbox_host() -> Host {
    mailbox_host_with(media())
}

// These command-owner tests exercise private mailbox and prompt lifecycle below
// transport admission. Network and account qualification have independent native fixtures.
fn prepared_login(host: &mut Host, phone: PeerIo) -> Result<(), RuntimeError> {
    let source = host
        .phone_calls
        .admit(phone, clock().now_ms)
        .map_err(|_| RuntimeError::Rejected)?;
    let reply = host.phone_reply(&source).ok_or(RuntimeError::Rejected)?;
    if let Err(error) = host.prepare_login_prompt(
        &source,
        &reply,
        rpt_advanced_core::messages::PhoneAuthenticationPrompt::Login,
    ) {
        host.retire_phone(&source);
        return Err(error);
    }
    Ok(())
}

#[test]
fn abandoned_mailbox_updates_keep_affected_admissions_fenced_until_confirmation() {
    use crate::phone::accounts::{MailboxChanges, Participant};
    use std::num::NonZeroU64;

    let prepare = |denied, include_last| {
        let mut resources = vec![
            (
                LOCAL,
                Kind::PhonePatch,
                "",
                json!({"deny_mailboxes":denied}),
            ),
            (
                station::SITE,
                Kind::Mailbox,
                "100",
                json!({"first_name":"One","callsign":"N0ONE"}),
            ),
            (
                station::SITE,
                Kind::Mailbox,
                "200",
                json!({"first_name":"Two","callsign":"N0TWO"}),
            ),
        ];
        if include_last {
            resources.push((
                station::SITE,
                Kind::Mailbox,
                "300",
                json!({"first_name":"Three","callsign":"N0THR"}),
            ));
        }
        stations(
            &[
                (LOCAL, "1000", "usb", json!({})),
                (SECOND_LOCAL, "1001", "usb2", json!({})),
            ],
            &resources,
        )
    };
    let prior = prepare(Vec::<&str>::new(), true);
    let candidate = prepare(vec!["100"], false);
    let first = LOCAL.parse().unwrap();
    let second = SECOND_LOCAL.parse().unwrap();
    let mailbox = |number: &str| {
        prior.runtime().scopes[&ResourceScope::Port(first)]
            .mailboxes
            .effective[number]
            .binding
            .id
    };
    let restricted = mailbox("100");
    let pin_rotated = mailbox("200");
    let removed = mailbox("300");
    let admissions = [
        (first, restricted, false),
        (second, restricted, true),
        (first, pin_rotated, false),
        (second, pin_rotated, false),
        (first, removed, false),
        (second, removed, false),
    ];
    let check_fences = |participant: &Participant| {
        for (port, id, admitted) in admissions {
            assert_eq!(participant.admits_mailbox(port, id), admitted);
        }
    };

    let services = services();
    let mut participant = Participant::default();
    let stage_prior = |participant: &mut Participant, serial| {
        participant.stage(
            serial,
            services,
            &prior.runtime().protocols,
            |_| None,
            |_| true,
            MailboxChanges::default(),
        )
    };
    let unused = NonZeroU64::MIN;
    let attempt = NonZeroU64::new(2).unwrap();
    let next = NonZeroU64::new(3).unwrap();
    stage_prior(&mut participant, unused).unwrap();
    stage_prior(&mut participant, unused).unwrap();
    let changed =
        MailboxChanges::between(prior.runtime(), candidate.runtime(), |id| id != pin_rotated);
    participant
        .stage(
            attempt,
            services,
            &candidate.runtime().protocols,
            |_| None,
            |_| true,
            changed,
        )
        .unwrap();
    assert!(
        admissions
            .iter()
            .all(|&(port, id, _)| participant.admits_mailbox(port, id))
    );
    assert_eq!(participant.finish(unused), Err(crate::Error::Admission));
    assert!(participant.apply(attempt).unwrap());
    assert_eq!(
        stage_prior(&mut participant, next),
        Err(crate::Error::Reservation)
    );
    check_fences(&participant);
    assert!(participant.abandon(attempt).unwrap());
    check_fences(&participant);

    stage_prior(&mut participant, next).unwrap();
    assert!(!participant.admits_mailbox(first, restricted));
    assert!(participant.apply(next).unwrap());
    assert_eq!(
        stage_prior(&mut participant, next),
        Err(crate::Error::Reservation)
    );
    assert!(participant.apply(next).unwrap());
    participant.finish(next).unwrap();
    assert!(
        admissions
            .iter()
            .all(|&(port, id, _)| participant.admits_mailbox(port, id))
    );
    let stopping = NonZeroU64::new(4).unwrap();
    stage_prior(&mut participant, stopping).unwrap();
    assert!(participant.stop(services).unwrap());
    assert!(!participant.admits_mailbox(second, restricted));
    assert_eq!(
        stage_prior(&mut participant, stopping),
        Err(crate::Error::Reservation)
    );
}

#[test]
fn abandoned_private_account_candidate_waits_for_native_release() {
    use crate::abi;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static REFUSE_ASL: AtomicBool = AtomicBool::new(false);
    static DEFER_ASL: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn prepare_asl(
        context: *mut c_void,
        basis: u64,
        attempt: u64,
        rows: *const abi::rptadv_asl_account_v2,
        count: usize,
        admission: *const abi::rptadv_asl_admission_v1,
        token: *mut *mut c_void,
    ) -> i32 {
        if REFUSE_ASL.swap(false, Ordering::AcqRel) {
            return -1;
        }
        // SAFETY: forward the original provider arguments during this callback.
        unsafe {
            crate::fixture::asl::PROVIDER.prepare.unwrap()(
                context, basis, attempt, rows, count, admission, token,
            )
        }
    }
    unsafe extern "C" fn step_asl(context: *mut c_void, token: *mut c_void, phase: u32) -> i32 {
        if phase == 4 && DEFER_ASL.swap(false, Ordering::AcqRel) {
            return 1;
        }
        // SAFETY: pending FINISH retained the provider token for this retry.
        unsafe { crate::fixture::asl::PROVIDER.step.unwrap()(context, token, phase) }
    }

    static WAIT_FOR: AtomicU64 = AtomicU64::new(0);
    unsafe extern "C" fn defer_release(
        context: *mut std::ffi::c_void,
        attempt: u64,
        phase: u32,
    ) -> i32 {
        if phase == 4
            && WAIT_FOR
                .compare_exchange(attempt, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            return 1;
        }
        // Preserve the real fixture's provider phase checks for all other calls.
        unsafe { crate::fixture::echo::PROVIDER.step.unwrap()(context, attempt, phase) }
    }

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut provider = crate::fixture::echo::PROVIDER;
    provider.step = Some(defer_release);
    let mut table = crate::link::session::tests::peer_table(true, true, true);
    let mut asl = crate::fixture::asl::PROVIDER;
    asl.prepare = Some(prepare_asl);
    asl.step = Some(step_asl);
    table.asl_provider = Box::leak(Box::new(asl));
    table.context = std::ptr::without_provenance_mut(1);
    table.managed_echo_provider = Box::leak(Box::new(provider));
    // The host retains this descriptor through every native operation.
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();

    let initial = configuration("usb", &[]);
    let mut host =
        Host::fixture_start(initial, media(), services, Instant::now(), clock()).unwrap();
    let changed = configuration(
        "usb",
        &[
            (
                Kind::Allstarlink,
                "",
                json!({"static_nodes":{"2000":{"host":"127.0.0.1","port":4571,"source":"127.0.0.1"}}}),
            ),
            (Kind::Echolink, "", echo_profile()),
        ],
    );
    let port = ResourceScope::Port(LOCAL.parse().unwrap());
    let account = changed
        .runtime()
        .registry
        .binding(port, Kind::Echolink)
        .unwrap()
        .id;
    let version = "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap();
    let revision = host.runtime.revision();
    let active = host.runtime.modular_configuration().unwrap().clone();

    let stage = |host: &mut Host| {
        let ticket = host.stage_radio_plans(changed.runtime()).unwrap();
        host.prepare_core(&ticket, changed.runtime().clone(), clock())
            .unwrap();
        let credentials = AccountCredentials::fixture(&[(
            account,
            CredentialSlot::Directory,
            version,
            b"fixture",
        )]);
        host.bind_core_credentials(&ticket, changed.runtime(), credentials)?;
        Ok::<_, RuntimeError>(ticket)
    };
    // A refused ASL preparation leaves only the earlier phone reservation to release.
    REFUSE_ASL.store(true, Ordering::Release);
    assert!(matches!(stage(&mut host), Err(RuntimeError::Preparation)));
    assert!(!REFUSE_ASL.load(Ordering::Acquire));
    assert_eq!(host.reap_abandoned_accounts(), Ok(true));
    assert!(host.radio_preparation.account_owner.is_none());
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &active
    ));

    let abandoned = stage(&mut host).unwrap();
    let old_attempt = abandoned.attempt();
    assert!(matches!(
        host.stage_radio_plans(changed.runtime()),
        Err(RuntimeError::Busy)
    ));

    WAIT_FOR.store(old_attempt.get(), Ordering::Release);
    drop(abandoned);
    assert_eq!(host.reap_abandoned_accounts(), Ok(false));
    assert_eq!(
        host.radio_preparation
            .account_owner
            .as_ref()
            .unwrap()
            .attempt,
        old_attempt
    );
    assert_eq!(WAIT_FOR.load(Ordering::Acquire), 0);
    DEFER_ASL.store(true, Ordering::Release);
    assert_eq!(host.reap_abandoned_accounts(), Ok(false));
    assert!(!DEFER_ASL.load(Ordering::Acquire));
    assert_eq!(
        host.radio_preparation
            .account_owner
            .as_ref()
            .unwrap()
            .attempt,
        old_attempt
    );
    assert_eq!(
        asl_route(&host, "2000", None).unwrap(),
        "radio@127.0.0.1:4569/2000"
    );
    host.pump(clock()).unwrap();

    assert!(host.radio_preparation.account_owner.is_none());
    assert_eq!(host.runtime.revision(), revision);
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &active
    ));
    assert_eq!(
        host.apply_private_accounts(old_attempt),
        Err(RuntimeError::Rejected)
    );
    let replacement = stage(&mut host).unwrap();
    assert_ne!(replacement.attempt(), old_attempt);
    assert_eq!(
        host.radio_preparation
            .account_owner
            .as_ref()
            .unwrap()
            .attempt,
        replacement.attempt()
    );

    drop(replacement);
    host.pump(clock()).unwrap();
    assert!(host.radio_preparation.account_owner.is_none());
    assert!(host.fixture_stop(20));
}

#[test]
fn account_hangup_retires_the_exact_live_call_on_the_selected_port() {
    use rpt_advanced_core::command_language::PhoneHangupTarget;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = Host::management_only(media(), services(), Instant::now()).unwrap();
    let (phone, _) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    let source = host.phone_calls.admit(phone, clock().now_ms).unwrap();
    let wrong_port = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    assert!(
        host.hangup_selected_phone(wrong_port, PhoneHangupTarget::Call(call))
            .is_err()
    );
    assert!(
        host.hangup_selected_phone(wrong_port, PhoneHangupTarget::All)
            .is_err()
    );
    assert_eq!(host.phone_source(call), Some(&source));
    assert!(
        host.hangup_selected_phone(LOCAL, PhoneHangupTarget::Call(call))
            .is_ok()
    );
    assert!(host.phone_source(call).is_none());
    assert!(
        host.hangup_selected_phone(LOCAL, PhoneHangupTarget::Call(call))
            .is_err()
    );

    let (phone, _) = crate::link::session::tests::phone_peer_on(LOCAL);
    host.phone_calls.admit(phone, clock().now_ms).unwrap();
    assert!(
        host.hangup_selected_phone(LOCAL, PhoneHangupTarget::All)
            .is_ok()
    );
    assert!(host.phone_source(call).is_none());
    assert!(host.fixture_stop(10));
}

#[cfg(target_os = "linux")]
#[test]
fn ambiguous_outgoing_hangup_keeps_each_live_call_until_selection_is_exact() {
    use crate::link::session::tests::private_phone_peer_with_call;
    use rpt_advanced_core::command_language::PhoneHangupTarget;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let now = clock();
    let start = |host: &mut Host, call_id, generation, outgoing| {
        let (io, provider) = private_phone_peer_with_call(LOCAL, call_id, generation);
        provider.lock().unwrap().no_async_thread = true;
        let source = if outgoing {
            host.phone_calls.admit_outgoing(io, now.now_ms, None)
        } else {
            host.phone_calls.admit(io, now.now_ms)
        }
        .unwrap();
        let reply = host.phone_calls.reply(&source).unwrap();
        host.phone_calls
            .start_transport(&source, &reply, &mut host.peer_io)
            .unwrap();
        (source, reply, provider)
    };
    let (first, first_reply, first_provider) =
        start(&mut host, b"00112233445566778899aabbccddeeff", 9, true);
    let (second, second_reply, second_provider) =
        start(&mut host, b"112233445566778899aabbccddeeff00", 10, true);
    let (inbound, inbound_reply, inbound_provider) =
        start(&mut host, b"2233445566778899aabbccddeeff0011", 11, false);
    host.phone_calls.confirm_radio_attachment(&first_reply);

    assert_eq!(
        host.hangup_selected_phone(LOCAL, PhoneHangupTarget::Call(second.call_id())),
        Err(RuntimeError::Rejected),
        "an unconfirmed outgoing call must remain with its publication owner"
    );
    assert_eq!(
        host.hangup_selected_phone(LOCAL, PhoneHangupTarget::UniqueOutgoing),
        Err(RuntimeError::Rejected),
        "automatic selection must not choose between two outgoing legs"
    );
    assert!(!first_reply.ended() && !second_reply.ended() && !inbound_reply.ended());

    host.hangup_selected_phone(LOCAL, PhoneHangupTarget::Call(first.call_id()))
        .unwrap();
    host.peer_io.reap();
    assert!(first_reply.ended());
    assert_eq!(first_provider.lock().unwrap().drops, 1);
    assert_eq!(second_provider.lock().unwrap().drops, 0);
    assert!(host.phone_source(first.call_id()).is_none());
    assert_eq!(host.phone_source(second.call_id()), Some(&second));

    host.phone_calls.confirm_radio_attachment(&second_reply);
    host.hangup_selected_phone(LOCAL, PhoneHangupTarget::UniqueOutgoing)
        .unwrap();
    host.peer_io.reap();
    assert!(second_reply.ended());
    assert_eq!(second_provider.lock().unwrap().drops, 1);
    assert!(!inbound_reply.ended());
    assert_eq!(host.phone_source(inbound.call_id()), Some(&inbound));

    host.hangup_selected_phone(LOCAL, PhoneHangupTarget::All)
        .unwrap();
    host.peer_io.reap();
    assert!(inbound_reply.ended() && host.phone_calls.is_empty());
    assert_eq!(inbound_provider.lock().unwrap().drops, 1);
    assert!(host.fixture_stop(now.now_ms));
}

#[test]
fn accountless_phone_metadata_cannot_allocate_a_call_or_login_prompt() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = mailbox_host();
    let (phone, state) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    assert!(matches!(
        host.incoming_peer(phone, "203.0.113.9", clock()),
        Err(RuntimeError::Rejected)
    ));
    assert!(host.phone_source(call).is_none());
    assert!(host.peers.is_empty());
    assert_eq!(state.lock().unwrap().drops, 1);
    assert!(host.fixture_stop(10));
}

#[test]
fn a_real_mailbox_and_pin_cannot_grant_an_unregistered_phone_authority() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (phone, state) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    let source = host.phone_source(call).unwrap().clone();
    let reply = host.phone_reply(&source).unwrap();
    for pin in ["9999", "1234"] {
        assert_eq!(
            host.authenticate_phone(&source, &reply, "100", pin, clock()),
            Err(RuntimeError::Rejected)
        );
    }
    assert!(!reply.phone_authenticated());
    assert!(host.phone_mailbox(&source, &reply).is_none());
    let prompt = host.take_phone_reply(&source, &reply).unwrap().unwrap();
    assert_eq!(prompt.source(), &source);
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());
    assert!(host.peers.is_empty());
    assert!(state.lock().unwrap().texts.is_empty());
    assert!(state.lock().unwrap().audio.is_empty());
    host.fixture_reload(configuration("usb", &[]), clock())
        .unwrap();
    pump_until(&mut host, |host| host.phone_source(call).is_none());
    assert!(reply.ended());
    assert!(
        host.authenticate_phone(&source, &reply, "100", "1234", clock())
            .is_err()
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn an_abandoned_login_retires_its_transport_and_reuse_gets_a_new_ingress() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (phone, state) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    let source = host.phone_source(call).unwrap().clone();
    let reply = host.phone_reply(&source).unwrap();
    assert!(host.retire_phone(&source));
    assert!(reply.ended() && host.phone_source(call).is_none());
    assert_eq!(state.lock().unwrap().drops, 1);
    let (phone, fresh_state) = crate::link::session::tests::phone_peer_on(LOCAL);
    prepared_login(&mut host, phone).unwrap();
    let fresh = host.phone_source(call).unwrap().clone();
    assert_ne!(source.ingress(), fresh.ingress());
    let new_reply = host.phone_reply(&fresh).unwrap();
    let mut expired = clock();
    expired.now_ms = 60_010;
    let retired = host.phone_calls.expire_authentication(expired.now_ms);
    assert_eq!(retired, [new_reply.clone()]);
    assert!(new_reply.ended() && host.phone_source(call).is_none());
    assert_eq!(fresh_state.lock().unwrap().drops, 1);
    assert!(host.fixture_stop(60_020));
}

#[test]
fn private_login_preparation_rejects_node_and_retired_tokens_without_rf_fallback() {
    use rpt_advanced_core::{link::PeerSignals, messages::PhoneAuthenticationPrompt as Prompt};
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let regular = PeerSignals::default().reply_target();
    assert!(
        host.runtime
            .prepare_private_phone_prompt(LOCAL, Prompt::Login, &regular)
            .is_err()
    );
    assert!(
        host.runtime
            .prepare_phone_status(LOCAL, LinkAction::Status, None, clock(), &regular)
            .is_err()
    );
    let (phone, _) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    let source = host.phone_source(call).unwrap().clone();
    let reply = host.phone_reply(&source).unwrap();
    assert!(matches!(
        host.runtime
            .prepare_private_phone_prompt("missing", Prompt::Login, &reply),
        Err(RuntimeError::MissingNode)
    ));
    assert!(host.retire_phone(&source));
    assert!(
        host.runtime
            .prepare_private_phone_prompt(LOCAL, Prompt::Login, &reply)
            .is_err()
    );
    assert!(
        host.prepare_login_prompt(&source, &reply, Prompt::Login)
            .is_err()
    );
    assert!(
        host.immediate(
            LOCAL,
            LinkEffect::Telemetry(LinkAction::Status, Some(reply)),
            clock()
        )
        .is_err()
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn a_full_private_outbox_rejects_an_additional_prompt_and_retires_with_its_owner() {
    use rpt_advanced_core::audio::{PcmRead, PcmStreamReader};
    struct Empty;
    impl PcmStreamReader for Empty {
        fn render(&mut self, _: &mut [f32]) -> PcmRead {
            PcmRead::Finished
        }
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (phone, state) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    let source = host.phone_source(call).unwrap().clone();
    let reply = host.phone_reply(&source).unwrap();
    for _ in 1..16 {
        host.queue_phone_reply(&source, &reply, Box::new(Empty))
            .unwrap();
    }
    assert!(
        host.prepare_login_prompt(
            &source,
            &reply,
            rpt_advanced_core::messages::PhoneAuthenticationPrompt::Authenticated
        )
        .is_err()
    );
    assert!(!reply.phone_authenticated());
    assert!(host.retire_phone(&source));
    assert!(reply.ended() && host.phone_source(call).is_none());
    assert!(host.phone_mailbox(&source, &reply).is_none());
    assert_eq!(state.lock().unwrap().drops, 1);
    assert!(host.fixture_stop(20));
}

#[test]
fn pending_station_prompts_allow_an_independent_login_without_radio_attachment() {
    use crate::media::SpeechDescriptor;
    use rpt_advanced_core::messages::PhoneAuthenticationPrompt as Prompt;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    struct Gate {
        entered: mpsc::SyncSender<()>,
        resume: Mutex<mpsc::Receiver<()>>,
        once: AtomicBool,
    }
    static GATE: Mutex<Option<Arc<Gate>>> = Mutex::new(None);
    struct Resume(Option<mpsc::SyncSender<()>>);
    impl Drop for Resume {
        fn drop(&mut self) {
            if let Some(resume) = self.0.take() {
                let _ = resume.try_send(());
            }
        }
    }
    unsafe extern "C" fn open(
        _: *const c_void,
        _: *const abi::rptadv_media_speech_request,
        _: *const abi::rptadv_media_cancellation,
        output: *mut *mut c_void,
    ) -> i32 {
        // SAFETY: the media owner lends its initialized writable stream record.
        unsafe { *output = ptr::null_mut() };
        let gate = GATE.lock().unwrap().as_ref().unwrap().clone();
        if !gate.once.swap(true, Ordering::AcqRel) {
            let _ = gate.entered.try_send(());
            let _ = gate
                .resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
        }
        -6
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (entered_tx, entered) = mpsc::sync_channel(1);
    let (resume_tx, resume) = mpsc::sync_channel(1);
    *GATE.lock().unwrap() = Some(Arc::new(Gate {
        entered: entered_tx,
        resume: Mutex::new(resume),
        once: AtomicBool::new(false),
    }));
    // SAFETY: the real complete speech table is copied; only its replaceable
    // open boundary is controlled, with context destruction still delegated.
    let mut speech = unsafe {
        rptadv_speech_adapter::rptadv_speech_adapter_descriptor()
            .cast::<SpeechDescriptor>()
            .read()
    };
    speech.open_speech = Some(open);
    // SAFETY: both process-lifetime descriptor tables and reaper callbacks outlive Host.
    let media = unsafe {
        NativeMediaPreparer::from_descriptors(
            rptadv_file_adapter::rptadv_file_adapter_descriptor().cast(),
            Box::leak(Box::new(speech)),
            Path::new("/usr/bin/ffmpeg"),
            Path::new("/usr/bin/piper"),
            1000,
            (reaper, reaper),
        )
    }
    .unwrap();
    let mut host = mailbox_host_with(media);
    // Declared after Host: unwind releases the provider before Host joins it.
    let resume = Resume(Some(resume_tx));
    let (phone, _) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    let source = host.phone_source(call).unwrap().clone();
    let reply = host.phone_reply(&source).unwrap();
    let mut initial = host.take_phone_reply(&source, &reply).unwrap().unwrap();
    initial.render(false, &mut [0.0; 64]);
    entered
        .recv_timeout(Duration::from_secs(2))
        .expect("actual speech provider entered");
    let mut pending = Vec::new();
    for _ in 0..4 {
        pending.push(
            host.runtime
                .prepare_private_phone_prompt(LOCAL, Prompt::Login, &reply)
                .unwrap(),
        );
    }
    assert!(host.retire_phone(&source));
    let (phone, replacement_state) = crate::link::session::tests::phone_peer_on(LOCAL);
    prepared_login(&mut host, phone).unwrap();
    let replacement = host.phone_source(call).unwrap().clone();
    assert_ne!(source.ingress(), replacement.ingress());
    assert!(host.phone_reply(&source).is_none());
    let replacement_reply = host.phone_reply(&replacement).unwrap();
    assert!(
        host.take_phone_reply(&replacement, &replacement_reply)
            .unwrap()
            .is_some()
    );
    assert!(host.retire_phone(&replacement));
    assert!(host.phone_source(call).is_none());
    assert_eq!(replacement_state.lock().unwrap().drops, 1);
    assert!(host.peers.is_empty());
    drop(pending);
    drop(initial);
    drop(resume);
    assert!(host.fixture_stop(20));
    drop(host);
    *GATE.lock().unwrap() = None;
}

#[test]
fn pending_phone_has_no_handshake_topology_or_radio_attachment_and_keeps_the_prompt_private() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (phone, state) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    assert!(host.peers.is_empty());
    assert!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .links()
            .manager()
            .snapshot()
            .is_empty()
    );
    let source = host.phone_source(call).unwrap().clone();
    assert_eq!(source.account_generation(), 1);
    assert_eq!(source.call_generation(), 2);
    assert_ne!(source.ingress(), 0);
    let reply = host.phone_reply(&source).unwrap();
    assert!(
        host.immediate(
            LOCAL,
            LinkEffect::Telemetry(LinkAction::Status, Some(reply.clone())),
            clock()
        )
        .is_err()
    );
    let prepared = host.take_phone_reply(&source, &reply).unwrap().unwrap();
    assert_eq!(prepared.source(), &source);
    assert!(prepared.current());
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());
    assert!(
        host.status_text(LOCAL)
            .unwrap()
            .contains("radio.rx.muted=false active=false")
    );

    assert!(
        host.immediate(
            LOCAL,
            LinkEffect::Message {
                selector: "1".into(),
                reply: Some(reply.clone())
            },
            clock()
        )
        .is_err(),
        "unimplemented private message preparation must fail explicitly"
    );
    let (other, rejected) = crate::link::session::tests::phone_peer_on(LOCAL);
    assert!(
        host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, other, clock())
            .is_err()
    );
    assert!(rejected.lock().unwrap().bound_radio.is_none());
    assert!(host.retire_phone(&source));
    assert!(reply.ended());
    assert!(!prepared.current());
    assert!(host.phone_source(call).is_none());
    assert!(!host.retire_phone(&source));
    let state = state.lock().unwrap();
    assert!(
        state.texts.is_empty(),
        "no ASL protocol text may reach a phone"
    );
    assert!(state.audio.is_empty());
    assert!(state.bound_radio.is_none());
    assert_eq!(state.drops, 1);
    drop(state);
    assert!(host.fixture_stop(20));
}

#[test]
fn phone_reload_and_unload_retire_the_actual_call_generation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let (phone, _) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    let source = host.phone_source(call).unwrap().clone();
    let reply = host.phone_reply(&source).unwrap();
    host.fixture_reload(
        configuration(
            "usb",
            &[(Kind::TxSignaling, "", json!({"ctcss":{"enabled":false}}))],
        ),
        clock(),
    )
    .unwrap();
    pump_until(&mut host, |host| host.phone_source(call).is_none());
    assert!(reply.ended());
    let (phone, _) = crate::link::session::tests::phone_peer_on(LOCAL);
    prepared_login(&mut host, phone).unwrap();
    let fresh = host.phone_source(call).unwrap().clone();
    assert_ne!(fresh.ingress(), source.ingress());
    let reply = host.phone_reply(&fresh).unwrap();
    assert!(host.fixture_stop(20));
    assert!(reply.ended());
}

#[test]
fn private_prompt_queue_requires_the_exact_live_token_and_never_uses_radio_media() {
    struct Prompt;
    impl rpt_advanced_core::audio::PcmStreamReader for Prompt {
        fn render(&mut self, output: &mut [f32]) -> rpt_advanced_core::audio::PcmRead {
            let count = output.len().min(8);
            output[..count].fill(0.25);
            rpt_advanced_core::audio::PcmRead::FinalSamples(count)
        }
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let (phone, state) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    let source = host.phone_source(call).unwrap().clone();
    let reply = host.phone_reply(&source).unwrap();
    let foreign = rpt_advanced_core::link::PeerSignals::for_phone(source.clone()).reply_target();
    assert!(matches!(
        host.immediate(
            LOCAL,
            LinkEffect::Telemetry(LinkAction::Status, Some(foreign.clone())),
            clock()
        ),
        Err(RuntimeError::Rejected)
    ));
    assert!(
        host.queue_phone_reply(&source, &foreign, Box::new(Prompt))
            .is_err()
    );
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_some());
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());
    for _ in 0..16 {
        host.queue_phone_reply(&source, &reply, Box::new(Prompt))
            .unwrap();
    }
    assert!(
        host.queue_phone_reply(&source, &reply, Box::new(Prompt))
            .is_err()
    );
    let mut prepared = host.take_phone_reply(&source, &reply).unwrap().unwrap();
    let mut output = [0.0; 16];
    assert_eq!(prepared.render(false, &mut output), 8);
    assert_eq!(&output[..8], &[0.25; 8]);
    assert_eq!(&output[8..], &[0.0; 8]);
    assert!(host.peers.is_empty());
    assert!(state.lock().unwrap().audio.is_empty());
    assert!(state.lock().unwrap().bound_radio.is_none());
    assert!(host.retire_phone(&source));
    assert!(!prepared.current());
    assert!(host.take_phone_reply(&source, &reply).is_err());
    assert!(
        host.queue_phone_reply(&source, &reply, Box::new(Prompt))
            .is_err()
    );
    assert!(host.fixture_stop(20));
}

fn admit_command_phone(host: &mut Host, now_ms: u64) -> (PhoneSource, PeerReply) {
    let (phone, state) = crate::link::session::tests::private_phone_peer_on(LOCAL);
    state.lock().unwrap().no_async_thread = true;
    let source = host.phone_calls.admit(phone, now_ms).unwrap();
    let reply = host.phone_reply(&source).unwrap();
    (source, reply)
}

fn authenticate_command_phone(
    host: &mut Host,
    source: &PhoneSource,
    reply: &PeerReply,
    now_ms: u64,
) {
    use crate::phone::PhoneLogin;

    let port = ResourceScope::Port(LOCAL.parse().unwrap());
    let mailboxes = &host.runtime.modular_configuration().unwrap().scopes[&port].mailboxes;
    let credentials = host.radio_preparation.credentials.as_ref().unwrap();
    assert_eq!(
        host.phone_calls
            .authenticate_scoped(
                source,
                reply,
                mailboxes,
                |mailbox| credentials.get(mailbox.binding.id, CredentialSlot::Pin),
                ("100", "1234"),
                now_ms,
            )
            .unwrap(),
        PhoneLogin::Authenticated
    );
    assert!(!reply.phone_media_allowed());
}

fn attached_command_phone(
    host: &mut Host,
) -> (
    PhoneSource,
    PeerReply,
    crate::link::private_phone::FixtureReplies,
) {
    let now_ms = clock().now_ms;
    let (source, reply) = admit_command_phone(host, now_ms);
    let replies = host
        .phone_calls
        .fixture_reply_queue(&source, &reply)
        .unwrap();
    authenticate_command_phone(host, &source, &reply, now_ms);
    host.phone_calls.attach_radio(&source, &reply).unwrap();
    host.phone_calls.confirm_radio_attachment(&reply);
    assert!(reply.phone_media_allowed());
    (source, reply, replies)
}

fn authenticated_command_phone(host: &mut Host) -> (PhoneSource, PeerReply) {
    let now_ms = clock().now_ms;
    let (phone, _) = crate::link::session::tests::phone_peer_on(LOCAL);
    let source = host.phone_calls.admit(phone, now_ms).unwrap();
    let reply = host.phone_reply(&source).unwrap();
    authenticate_command_phone(host, &source, &reply, now_ms);
    (source, reply)
}

#[cfg(target_os = "linux")]
#[test]
fn failed_radio_attachment_keeps_the_call_and_returns_a_private_prompt() {
    use crate::media::text::tests::{SpeechFixture, preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let speech = Arc::<SpeechFixture>::default();
    let mut host = mailbox_host_with_rows(
        preparer(Arc::clone(&speech)),
        &[(
            Kind::TelemetrySettings,
            "",
            json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
        )],
    );
    let now = clock();
    let (source, reply) = admit_command_phone(&mut host, now.now_ms);
    let mut replies = host
        .phone_calls
        .fixture_reply_queue(&source, &reply)
        .unwrap();
    authenticate_command_phone(&mut host, &source, &reply, now.now_ms);
    host.phone_calls.attach_radio(&source, &reply).unwrap();
    let pending = host.phone_calls.pending_radio_attachments();
    assert!(pending[LOCAL].contains(&reply.identity()));

    // Model a route preparation failure while the existing call and station remain live.
    let port = LOCAL.parse().unwrap();
    let plan = host.radio_preparation.active.0.remove(&port).unwrap();
    host.poll_phone_attachments(now);
    assert!(host.radio_preparation.active.0.insert(port, plan).is_none());

    assert!(host.phone_calls.pending_radio_attachments().is_empty());
    assert!(!reply.phone_media_allowed());
    assert!(reply.phone_authenticated() && !reply.ended());
    assert_eq!(host.phone_source(source.call_id()), Some(&source));
    let prompt = replies.pop().expect("private attachment failure prompt");
    assert_eq!(prompt.source(), &source);
    assert!(prompt.current());
    let mut prompt = Some(prompt);
    let mut spoken = Vec::new();
    collect_private_link_speech(|| prompt.take(), &speech, &mut spoken);
    assert_eq!(spoken, ["Command failed"]);

    host.poll_phone_attachments(now);
    assert!(replies.pop().is_none());
    assert!(host.fixture_stop(20));
}

#[test]
fn phone_commands_confirm_mute_and_report_failures_privately() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (source, reply, mut replies) = attached_command_phone(&mut host);
    assert!(reply.rx_muted());

    let mut now = clock();
    // Time is a valid command, but cannot complete without a civil-time sample.
    now.civil = None;
    let mut missing = Vec::new();
    for (command, muted, expected_reply) in [
        ("*99#", false, true),
        ("*99#", true, true),
        ("*806#", true, true),
        ("*816#", true, true),
        ("*722#", true, true),
        ("*0000000#", true, false),
    ] {
        for digit in command.chars() {
            now.now_ms += 1;
            let outcome = host.runtime.node(LOCAL).unwrap().links().phone_digit(
                &source,
                digit,
                now.now_ms,
                reply.clone(),
            );
            if let Some(outcome) = outcome {
                host.immediate(LOCAL, LinkEffect::Digit(outcome), now)
                    .unwrap();
            }
        }
        assert_eq!(reply.rx_muted(), muted, "{command}");
        let prepared = replies.pop();
        if expected_reply && prepared.is_none() {
            missing.push(command);
        } else if let Some(prepared) = prepared {
            assert!(expected_reply, "unexpected reply to {command}");
            assert_eq!(prepared.source(), &source);
            assert!(replies.pop().is_none());
        }
    }
    assert!(host.fixture_stop(40));
    assert!(
        missing.is_empty(),
        "missing private replies for {missing:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn reverse_patch_zero_detaches_before_returning_a_private_authenticated_menu() {
    use crate::{phone::PhoneLogin, voice_storage::VoiceStore};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let directory = std::env::temp_dir().join(format!(
        "rpt-phone-menu-{}",
        rptadv_peer_support::working_files::transaction::new_identity().unwrap()
    ));
    let store = VoiceStore::open(directory.clone(), Default::default()).unwrap();
    host.install_voice_services(Arc::new(store), None);

    let (phone, state) = crate::link::session::tests::private_phone_peer_on(LOCAL);
    state.lock().unwrap().no_async_thread = true;
    let mut now = clock();
    let source = host.phone_calls.admit(phone, now.now_ms).unwrap();
    let reply = host.phone_reply(&source).unwrap();
    host.phone_calls
        .start_transport(&source, &reply, &mut host.peer_io)
        .unwrap();
    let port = ResourceScope::Port(LOCAL.parse().unwrap());
    let mailboxes = &host.runtime.modular_configuration().unwrap().scopes[&port].mailboxes;
    let credentials = host.radio_preparation.credentials.as_ref().unwrap();
    assert_eq!(
        host.phone_calls
            .authenticate_scoped(
                &source,
                &reply,
                mailboxes,
                |mailbox| credentials.get(mailbox.binding.id, CredentialSlot::Pin),
                ("100", "1234"),
                now.now_ms,
            )
            .unwrap(),
        PhoneLogin::Authenticated
    );
    host.phone_calls.attach_radio(&source, &reply).unwrap();
    assert!(reply.phone_media_allowed());
    for digit in "*0#".chars() {
        now.now_ms += 1;
        if let Some(outcome) = host.runtime.node(LOCAL).unwrap().links().phone_digit(
            &source,
            digit,
            now.now_ms,
            reply.clone(),
        ) {
            host.immediate(LOCAL, LinkEffect::Digit(outcome), now)
                .unwrap();
        }
        assert_eq!(reply.phone_media_allowed(), digit != '#');
    }

    assert!(reply.phone_authenticated());
    assert_eq!(host.phone_source(source.call_id()), Some(&source));
    // Voice mode keeps the private input session only after queueing its caller prompt.
    assert!(host.private_voice_phone_digit(&source, '#', now.now_ms, now));
    assert!(host.fixture_stop(now.now_ms));
    drop(host);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn phone_status_resynchronizes_after_receive_overflow_and_ignores_a_key_before_mute() {
    use crate::management::status::edges::Payload;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let mut now = clock();
    let (source, reply) = admit_command_phone(&mut host, now.now_ms);
    host.phone_calls
        .start_transport(&source, &reply, &mut host.peer_io)
        .unwrap();
    authenticate_command_phone(&mut host, &source, &reply, now.now_ms);
    host.phone_calls.attach_radio(&source, &reply).unwrap();
    host.phone_calls.confirm_radio_attachment(&reply);
    let toggle = |host: &mut Host, now: &mut RuntimeClock| {
        let effect = admitted_caller_effect(host, &source, &reply, "*99#", now);
        host.immediate(LOCAL, effect, *now).unwrap();
    };
    toggle(&mut host, &mut now);
    assert!(!reply.rx_muted());
    let (activity, keys) = {
        let (owner, activity, control) = host.phone_calls.audio_routes(LOCAL).next().unwrap();
        assert_eq!(owner, &source);
        (
            Arc::clone(activity),
            crate::link::session::tests::phone_receive_status(control),
        )
    };
    // The radio owner publishes both the latest activity and its timestamped edge.
    let publish = |at, active| {
        activity.set_active(active);
        keys.observe(at, active && !reply.rx_muted());
    };
    publish(now.now_ms, false);
    host.collect_phone_status_edges(now.now_ms);
    assert!(!host.status_edges.drain().0);

    for index in 0..65 {
        now.now_ms += 1;
        publish(now.now_ms, index % 2 == 0);
    }
    host.collect_phone_status_edges(now.now_ms);
    let (lost, edges) = host.status_edges.drain();
    assert!(lost && edges.is_empty());

    now.now_ms += 1;
    let unkeyed_at = now.now_ms;
    publish(unkeyed_at, false);
    host.collect_phone_status_edges(unkeyed_at);
    now.now_ms += 1;
    publish(now.now_ms, true);
    toggle(&mut host, &mut now);
    assert!(reply.rx_muted());
    host.collect_phone_status_edges(now.now_ms);

    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    assert_eq!(edges.len(), 2);
    let port = LOCAL.parse().unwrap();
    let generation = host
        .runtime
        .node(LOCAL)
        .unwrap()
        .command_work()
        .unwrap()
        .id();
    for (edge, (at, kind, muted)) in edges.into_iter().zip([
        (unkeyed_at, "phone_patch.call_unkeyed", false),
        (now.now_ms, "phone_patch.call_muted", true),
    ]) {
        assert_eq!(
            (edge.port, edge.generation, edge.at_ms),
            (port, generation, at)
        );
        let Payload::Phone {
            id,
            call_generation,
            kind: actual,
            value: Some(call),
        } = edge.payload
        else {
            panic!("expected an attached phone event");
        };
        assert_eq!(id, source.call_id().to_string());
        assert_eq!((call_generation, actual), (source.call_generation(), kind));
        assert_eq!(call["active"], false);
        assert_eq!(call["muted"], muted);
    }
    assert!(host.retire_phone(&source));
    assert!(host.fixture_stop(now.now_ms));
}

#[test]
fn phone_status_keeps_private_authentication_and_both_mute_edges() {
    use crate::management::status::edges::Payload;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let mut now = clock();
    let (source, reply) = admit_command_phone(&mut host, now.now_ms);
    host.phone_calls
        .start_transport(&source, &reply, &mut host.peer_io)
        .unwrap();
    let id = source.call_id().to_string();
    let port = LOCAL.parse().unwrap();
    let owners = [(port, host.handoff_owner(LOCAL).unwrap())].into();
    let meter_key = (id.clone(), source.call_generation());
    let private = host.live_domain(&owners, now).unwrap();
    assert_eq!(private.ports[&port].calls[0].phase, "private");
    assert!(private.ports[&port].call_meters.is_empty());
    host.collect_phone_status_edges(now.now_ms);
    authenticate_command_phone(&mut host, &source, &reply, now.now_ms);
    host.collect_phone_status_edges(now.now_ms);
    host.phone_calls.attach_radio(&source, &reply).unwrap();
    host.phone_calls.confirm_radio_attachment(&reply);
    assert!(reply.phone_media_allowed());
    let connected = host.live_domain(&owners, now).unwrap();
    let row = &connected.ports[&port].calls[0];
    assert_eq!(
        (&row.call_id, row.generation, row.attached),
        (&id, meter_key.1, true)
    );
    assert_eq!(connected.ports[&port].call_meters.len(), 1);
    assert!(connected.ports[&port].call_meters.contains_key(&meter_key));
    host.collect_phone_status_edges(now.now_ms);
    for digit in "*99#*99#".chars() {
        now.now_ms += 1;
        let outcome = host.runtime.node(LOCAL).unwrap().links().phone_digit(
            &source,
            digit,
            now.now_ms,
            reply.clone(),
        );
        if let Some(outcome) = outcome {
            host.immediate(LOCAL, LinkEffect::Digit(outcome), now)
                .unwrap();
        }
    }
    assert!(host.retire_phone(&source));
    let retired = host.live_domain(&owners, now).unwrap();
    assert!(retired.ports[&port].calls.is_empty());
    assert!(retired.ports[&port].call_meters.is_empty());
    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    let observed: Vec<_> = edges
        .into_iter()
        .filter_map(|edge| match edge.payload {
            Payload::Phone {
                id: actual,
                call_generation,
                kind,
                value,
            } => {
                assert_eq!(actual, id);
                assert_eq!(call_generation, source.call_generation());
                if let Some(value) = &value {
                    assert!(value.get("pin").is_none());
                    assert!(value.get("mailbox").is_none());
                    assert!(value.get("number").is_none());
                    assert_eq!(
                        value["attached"],
                        matches!(
                            kind,
                            "phone_patch.call_attached"
                                | "phone_patch.call_unmuted"
                                | "phone_patch.call_muted"
                        )
                    );
                }
                Some((kind, value.and_then(|state| state["muted"].as_bool())))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        observed,
        [
            ("phone_patch.call_private", None),
            ("phone_patch.call_authenticated", Some(true)),
            ("phone_patch.call_attached", Some(true)),
            ("phone_patch.call_unmuted", Some(false)),
            ("phone_patch.call_muted", Some(true)),
            ("phone_patch.call_disconnected", None),
        ]
    );
    assert!(host.fixture_stop(now.now_ms));
}

#[test]
fn phone_status_disconnects_the_old_generation_before_reporting_a_reused_call_id() {
    use crate::{
        link::session::tests::private_phone_peer_with_call, management::status::edges::Payload,
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let now = clock().now_ms;
    let reused_id = b"00112233445566778899aabbccddeeff";
    let (old, _) = private_phone_peer_with_call(LOCAL, reused_id, 9);
    let (other, _) = private_phone_peer_with_call(LOCAL, b"112233445566778899aabbccddeeff00", 10);
    let old = host.phone_calls.admit(old, now).unwrap();
    let other = host.phone_calls.admit(other, now).unwrap();
    host.collect_phone_status_edges(now);
    assert_eq!(host.status_edges.drain().1.len(), 2);

    // The provider can retire and reuse an ID before the status owner samples again.
    assert!(host.phone_calls.retire(&old).unwrap().ended());
    let (replacement, _) = private_phone_peer_with_call(LOCAL, reused_id, 11);
    let replacement = host.phone_calls.admit(replacement, now + 1).unwrap();
    host.collect_phone_status_edges(now + 1);
    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    let [removed, added] = edges.as_slice() else {
        panic!("expected retirement followed by admission for the reused call ID");
    };
    let id = old.call_id().to_string();
    assert!(matches!(
        &removed.payload,
        Payload::Phone {
            id: actual,
            call_generation: 9,
            kind: "phone_patch.call_disconnected",
            value: None,
        } if actual == &id
    ));
    assert!(matches!(
        &added.payload,
        Payload::Phone {
            id: actual,
            call_generation: 11,
            kind: "phone_patch.call_private",
            value: Some(status),
        } if actual == &id && status["attached"].as_bool() == Some(false)
    ));
    assert_eq!(host.phone_source(old.call_id()), Some(&replacement));
    assert_eq!(host.phone_source(other.call_id()), Some(&other));
    assert!(host.fixture_stop(now + 2));
}

fn stage_link_peer(host: &mut Host, remote: &str, io: PeerIo) -> (u64, PeerSession) {
    let (_, outgoing) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
    let (session, control) = PeerSession::prepare(io, outgoing, "1000", remote, true).unwrap();
    let connection = control.connection_generation();
    host.peers.push(PeerOwner {
        superseded: false,
        local: LOCAL.into(),
        remote: remote.into(),
        mode: Mode::TRANSCEIVE,
        group: None,
        announced: true,
        control,
    });
    (connection, session)
}

#[test]
fn phone_link_feedback_waits_for_matching_ack_and_fences_reused_calls() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (source, reply) = authenticated_command_phone(&mut host);
    let generation = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
    let receipt = || PendingLinkDial {
        phone: Some(PhoneLinkReply {
            reply: reply.clone(),
            generation: Arc::clone(&generation),
            report_failure: true,
        }),
        ..PendingLinkDial::default()
    };

    let (connection, session) = stage_link_peer(&mut host, "2000", peer(8000).0);
    let (other, other_session) = stage_link_peer(&mut host, "3000", peer(8000).0);
    host.pending_link_dials.insert(connection, receipt());
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());
    host.finish_link_dial(other, LOCAL, "3000", true);
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());
    host.finish_link_dial(connection, LOCAL, "2000", true);
    let result = host.take_phone_reply(&source, &reply).unwrap().unwrap();
    assert_eq!(result.source(), &source);
    host.finish_link_dial(connection, LOCAL, "2000", true);
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());

    host.pending_link_dials.insert(other, receipt());
    assert!(host.retire_phone(&source));
    let (replacement, replacement_reply) = authenticated_command_phone(&mut host);
    assert_eq!(replacement.call_id(), source.call_id());
    assert_ne!(replacement.ingress(), source.ingress());
    host.finish_link_dial(other, LOCAL, "3000", true);
    assert!(!result.current());
    assert!(
        host.take_phone_reply(&replacement, &replacement_reply)
            .unwrap()
            .is_none()
    );
    session.stop();
    other_session.stop();
    assert!(host.fixture_stop(40));
}

#[test]
fn phone_dial_reports_operator_failure_and_retires_the_unregistered_caller_before_ack() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (source, reply) = authenticated_command_phone(&mut host);
    let generation = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
    let receipt = |report_failure| PendingLinkDial {
        outgoing: true,
        phone: Some(PhoneLinkReply {
            reply: reply.clone(),
            generation: Arc::clone(&generation),
            report_failure,
        }),
        ..Default::default()
    };

    // A background retry is silent. A failed operator dial gets a private response.
    let unanswered = "3000";
    host.settle_link_dial(receipt(false), LOCAL, unanswered, false);
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());
    host.settle_link_dial(receipt(true), LOCAL, unanswered, false);
    let failed = host.take_phone_reply(&source, &reply).unwrap().unwrap();
    assert_eq!(failed.source(), &source);

    assert!(failed.current());

    let remote = "2000";
    let LinkEffect::Connect(attempt) = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::Transceive, remote),
            clock(),
            false,
        )
        .unwrap()
    else {
        panic!("expected a new dial");
    };
    assert_eq!(
        host.runtime.finish_connect(LOCAL, attempt, true, clock()),
        Ok(true)
    );
    let mut dial = receipt(true);
    host.attach_peer_observed(
        LOCAL,
        remote,
        Mode::TRANSCEIVE,
        peer(48000).0,
        clock(),
        &mut dial,
    )
    .unwrap();
    assert!(dial.phone.is_none());
    pump_until(&mut host, |host| {
        host.peers
            .iter()
            .any(|peer| peer.remote == remote && peer.announced)
            && host.pending_link_dials.is_empty()
    });
    // This command-layer fixture has no registered transport account. The normal
    // pump withdraws its private return path before it settles the link ACK.
    assert!(host.phone_source(source.call_id()).is_none());
    assert!(reply.ended());
    assert!(matches!(
        host.take_phone_reply(&source, &reply),
        Err(RuntimeError::Rejected)
    ));
    assert!(!failed.current());

    let pending = receipt(true);
    host.detach(LOCAL, remote, clock().now_ms);
    host.fixture_reload(stations(&[], &[]), clock()).unwrap();
    assert!(!generation.is_current());
    host.settle_link_dial(pending, LOCAL, unanswered, false);
    assert!(host.phone_source(source.call_id()).is_none());
    assert!(host.fixture_stop(40));
}

fn admitted_caller_effect(
    host: &mut Host,
    source: &PhoneSource,
    reply: &PeerReply,
    command: &str,
    now: &mut RuntimeClock,
) -> LinkEffect {
    let links = host.runtime.node(LOCAL).unwrap().links();
    let mut completed = None;
    for digit in command.chars() {
        now.now_ms += 1;
        if let Some(outcome) = links.phone_digit(source, digit, now.now_ms, reply.clone()) {
            assert!(completed.replace(outcome).is_none());
        }
    }
    let Some(DigitOutcome::Mapped(input)) = completed else {
        panic!("expected caller mapping {command}");
    };
    host.runtime.dispatch_mapping(LOCAL, input, *now).unwrap()
}

#[test]
fn retired_caller_cannot_execute_admitted_patch_or_voice_controls_on_a_reused_call_id() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (old, reply) = authenticated_command_phone(&mut host);
    let mut now = clock();
    let attach = admitted_caller_effect(&mut host, &old, &reply, "*3#", &mut now);
    let exit = admitted_caller_effect(&mut host, &old, &reply, "*88#", &mut now);
    assert!(matches!(attach, LinkEffect::PrivatePhoneControl(..)));
    assert!(matches!(exit, LinkEffect::VoiceMenu(true, _)));

    assert!(host.retire_phone(&old));
    let (current, current_reply) = authenticated_command_phone(&mut host);
    assert_eq!(old.call_id(), current.call_id());
    assert_ne!(old.ingress(), current.ingress());
    for effect in [attach, exit] {
        assert!(matches!(
            host.immediate(LOCAL, effect, now),
            Err(RuntimeError::Rejected)
        ));
    }
    assert_eq!(host.phone_source(old.call_id()), Some(&current));
    assert!(current_reply.phone_authenticated());
    assert!(!current_reply.phone_media_allowed());
    assert!(
        host.take_phone_reply(&current, &current_reply)
            .unwrap()
            .is_none()
    );
    assert!(host.fixture_stop(now.now_ms + 1));
}

#[test]
fn committed_private_disconnect_retires_only_the_selected_link_after_caller_replacement() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    attach(
        &mut host,
        "2000",
        LinkAction::PermanentTransceive,
        Mode::TRANSCEIVE,
    );
    attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let (old, reply, _old_replies) = attached_command_phone(&mut host);
    let mut now = clock();
    let disconnect = admitted_caller_effect(&mut host, &old, &reply, "*806#", &mut now);
    assert!(matches!(
        &disconnect,
        LinkEffect::PrivateDetach { remotes, reply: recipient }
            if remotes.as_slice() == ["2000"] && recipient == &reply
    ));
    assert!(host.retire_phone(&old));
    let (current, current_reply, mut replies) = attached_command_phone(&mut host);
    assert_eq!(old.call_id(), current.call_id());
    assert_ne!(old.ingress(), current.ingress());

    host.immediate(LOCAL, disconnect, now).unwrap();
    assert_eq!(
        host.peers
            .iter()
            .map(|peer| peer.remote.as_str())
            .collect::<Vec<_>>(),
        ["3000"]
    );
    assert_eq!(host.phone_source(current.call_id()), Some(&current));
    assert!(current_reply.phone_media_allowed());
    assert!(replies.pop().is_none());
    assert!(host.fixture_stop(now.now_ms + 1));
}

fn collect_private_link_speech(
    mut next: impl FnMut() -> Option<crate::phone::PrivatePhoneReply>,
    speech: &crate::media::text::tests::SpeechFixture,
    actual: &mut Vec<String>,
) {
    while let Some(mut result) = next() {
        let start = Instant::now();
        loop {
            let _ = result.render(false, &mut [0.0; 960]);
            let opened = speech.opened.lock().unwrap();
            if let Some(text) = opened.get(actual.len()) {
                actual.push(text.clone());
                break;
            }
            drop(opened);
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "private reply never reached the speech provider"
            );
            std::thread::yield_now();
        }
    }
}

fn link_fragment_sample(text: &str) -> f32 {
    [
        "node",
        "0",
        "1",
        "2",
        "3",
        "connected",
        "disconnected",
        "Connection to",
        "rejected because it would create a link loop",
    ]
    .iter()
    .position(|fragment| *fragment == text)
    .map_or(0.75, |index| (index + 1) as f32 / 16.0)
}

fn collect_marked_link_audio(
    replies: &mut crate::link::private_phone::FixtureReplies,
    source: &PhoneSource,
    actual: &mut Vec<Vec<f32>>,
) {
    use rpt_advanced_core::audio::PlaybackOutcome;

    while let Some(mut reply) = replies.pop() {
        assert_eq!(reply.source(), source);
        let started = Instant::now();
        let mut samples = Vec::new();
        let mut buffer = [0.0; 960];
        while reply.outcome() == PlaybackOutcome::Active {
            let count = reply.render(false, &mut buffer);
            samples.extend(
                buffer[..count]
                    .iter()
                    .copied()
                    .filter(|sample| *sample != 0.0),
            );
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "private link reply did not finish"
            );
            if count == 0 {
                std::thread::yield_now();
            }
        }
        assert_eq!(reply.outcome(), PlaybackOutcome::Succeeded);
        actual.push(samples);
    }
}

#[test]
fn phone_link_commands_speak_the_existing_rf_connection_and_rejection_messages() {
    use crate::media::text::tests::{SpeechFixture, preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host_with_rows(
        preparer(Arc::new(SpeechFixture::with_fragment_samples(
            link_fragment_sample,
        ))),
        &[(
            Kind::TelemetrySettings,
            "",
            json!({"speech":{"voice":"voice.onnx","level_db":0}}),
        )],
    );
    let (source, reply, mut replies) = attached_command_phone(&mut host);
    let generation = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
    let mut sessions = Vec::new();
    for remote in ["2000", "3000"] {
        let LinkEffect::Connect(attempt) = host
            .runtime
            .command(
                LOCAL,
                operation(LinkAction::PermanentTransceive, remote),
                clock(),
                false,
            )
            .unwrap()
        else {
            panic!("test must publish a permanent peer");
        };
        assert_eq!(
            host.runtime.finish_connect(LOCAL, attempt, true, clock()),
            Ok(true)
        );
        let (connection, session) = stage_link_peer(&mut host, remote, peer(8000).0);
        sessions.push(session);
        if remote == "2000" {
            host.pending_link_dials.insert(
                connection,
                PendingLinkDial {
                    phone: Some(PhoneLinkReply {
                        reply: reply.clone(),
                        generation: Arc::clone(&generation),
                        report_failure: true,
                    }),
                    ..PendingLinkDial::default()
                },
            );
            host.finish_link_dial(connection, LOCAL, remote, true);
        }
    }
    let mut actual = Vec::new();
    collect_marked_link_audio(&mut replies, &source, &mut actual);

    let mut now = clock();
    for command in ["*806#", "*31000#"] {
        for digit in command.chars() {
            now.now_ms += 1;
            let outcome = host.runtime.node(LOCAL).unwrap().links().phone_digit(
                &source,
                digit,
                now.now_ms,
                reply.clone(),
            );
            if let Some(outcome) = outcome {
                host.immediate(LOCAL, LinkEffect::Digit(outcome), now)
                    .unwrap();
            }
        }
        collect_marked_link_audio(&mut replies, &source, &mut actual);
    }
    assert!(host.peers.is_empty());
    for session in sessions {
        session.stop();
    }
    assert!(host.fixture_stop(40));
    let expected = [
        &["node", "2", "0", "0", "0", "connected"][..],
        &["node", "2", "0", "0", "0", "disconnected"],
        &["node", "3", "0", "0", "0", "disconnected"],
        &[
            "Connection to",
            "node",
            "1",
            "0",
            "0",
            "0",
            "rejected because it would create a link loop",
        ],
    ]
    .map(|parts| {
        parts
            .iter()
            .map(|text| link_fragment_sample(text))
            .collect::<Vec<_>>()
    });
    assert_eq!(actual, expected);
}

#[test]
fn phone_echolink_confirmation_obeys_the_originating_ports_announcement_setting() {
    use crate::media::text::tests::{SpeechFixture, preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (setting, expected) in [
        ("callsign", Some("W,1,X,Y,Z,-,R connected")),
        ("off", Some("Command completed")),
    ] {
        let speech = Arc::<SpeechFixture>::default();
        let mut host = mailbox_host_with_rows(
            preparer(Arc::clone(&speech)),
            &[
                (
                    Kind::TelemetrySettings,
                    "",
                    json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
                ),
                (Kind::Echolink, "", json!({"announcement":setting})),
            ],
        );
        let (source, reply) = authenticated_command_phone(&mut host);
        let generation = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
        let (io, _) = crate::link::session::tests::source_peer_on(LOCAL);
        let remote = "3002000";
        let (connection, session) = stage_link_peer(&mut host, remote, io);
        host.pending_link_dials.insert(
            connection,
            PendingLinkDial {
                phone: Some(PhoneLinkReply {
                    reply: reply.clone(),
                    generation,
                    report_failure: true,
                }),
                ..PendingLinkDial::default()
            },
        );
        host.finish_link_dial(connection, LOCAL, remote, true);
        let mut actual = Vec::new();
        collect_private_link_speech(
            || host.take_phone_reply(&source, &reply).unwrap(),
            &speech,
            &mut actual,
        );
        session.stop();
        assert!(host.fixture_stop(40));
        assert_eq!(
            actual,
            expected.into_iter().collect::<Vec<_>>(),
            "{setting}"
        );
    }
}

#[test]
fn local_rf_uses_the_same_generic_results_as_the_phone_for_silent_commands() {
    use crate::media::text::tests::{SpeechFixture, preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let speech = Arc::<SpeechFixture>::default();
    let mut host = mailbox_host_with_rows(
        preparer(Arc::clone(&speech)),
        &[(
            Kind::TelemetrySettings,
            "",
            json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
        )],
    );
    let (source, reply, mut responses) = attached_command_phone(&mut host);
    let mut now = RuntimeClock {
        civil: None,
        ..clock()
    };
    let commands = ["*0000000#", "*816#", "*801#", "*722#"];
    for command in commands {
        for digit in command.chars() {
            now.now_ms += 1;
            let outcome = host.runtime.node(LOCAL).unwrap().links().phone_digit(
                &source,
                digit,
                now.now_ms,
                reply.clone(),
            );
            if let Some(outcome) = outcome {
                host.immediate(LOCAL, LinkEffect::Digit(outcome), now)
                    .unwrap();
            }
        }
    }
    let mut replies = 0;
    while let Some(mut media) = responses.pop() {
        let start = Instant::now();
        let mut audio = [0.0; 960];
        loop {
            let count = media.render(false, &mut audio);
            if audio[..count].iter().any(|sample| *sample != 0.0) {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "silent private response"
            );
            std::thread::yield_now();
        }
        replies += 1;
    }
    assert_eq!(replies, 3);
    assert_eq!(
        *speech.opened.lock().unwrap(),
        ["Command completed", "Command failed"],
        "the duplicate result reuses the first synthesized response"
    );
    assert!(host.retire_phone(&source));
    speech.opened.lock().unwrap().clear();

    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    for command in commands {
        for digit in command.chars() {
            now.now_ms += 1;
            if let Some(outcome) = host.runtime.digit(
                LOCAL,
                DigitEvent::Digit {
                    digit,
                    now_ms: now.now_ms,
                },
            ) {
                host.immediate(LOCAL, LinkEffect::Digit(outcome), now)
                    .unwrap();
            }
        }
        if command != "*0000000#" {
            assert!(
                render_queued_telemetry(&mut host, &mut owners),
                "no RF reply to {command}"
            );
        }
    }
    assert!(
        speech.opened.lock().unwrap().is_empty(),
        "the RF replies should reuse the same prepared speech"
    );
    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(40));
}

#[test]
fn removed_node_reload_retires_its_pending_private_call_before_reclaiming_the_node() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let (phone, state) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    prepared_login(&mut host, phone).unwrap();
    let source = host.phone_source(call).unwrap().clone();
    let reply = host.phone_reply(&source).unwrap();
    host.fixture_reload(stations(&[], &[]), clock()).unwrap();
    assert!(host.runtime.node(LOCAL).is_none());
    assert!(reply.ended());
    assert!(host.phone_source(call).is_none());
    assert_eq!(state.lock().unwrap().drops, 1);
    assert!(state.lock().unwrap().bound_radio.is_none());
    pump_until(&mut host, |host| host.runtime.status(20).is_empty());
    assert!(host.fixture_stop(20));
}
