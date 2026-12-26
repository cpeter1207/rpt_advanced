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
                json!({
                    "deny_mailboxes":denied,
                    "provider":{"protocol":"sip","server":"127.0.0.1","port":5060,"username":"desk"}
                }),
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
            (
                station::SITE,
                Kind::Mailbox,
                "400",
                json!({"first_name":"Site","callsign":"N0FOUR"}),
            ),
        ];
        if include_last {
            resources.push((
                station::SITE,
                Kind::Mailbox,
                "300",
                json!({"first_name":"Three","callsign":"N0THR"}),
            ));
            resources.push((
                LOCAL,
                Kind::Mailbox,
                "400",
                json!({"first_name":"Local","callsign":"N0FOUR"}),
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
    let shadow = mailbox("400");
    let site_mailbox = prior.runtime().scopes[&ResourceScope::Port(second)]
        .mailboxes
        .effective["400"]
        .binding
        .id;
    assert_ne!(site_mailbox, shadow);
    assert_eq!(
        candidate.runtime().scopes[&ResourceScope::Port(first)]
            .mailboxes
            .effective["400"]
            .binding
            .id,
        site_mailbox
    );
    let admissions = [
        (first, restricted, false),
        (second, restricted, true),
        (first, pin_rotated, false),
        (second, pin_rotated, false),
        (first, removed, false),
        (second, removed, false),
        (first, shadow, false),
        (first, site_mailbox, true),
        (second, site_mailbox, true),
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
    let mut requested = Vec::new();
    participant
        .stage(
            attempt,
            services,
            &candidate.runtime().protocols,
            |id| {
                requested.push(id);
                None
            },
            |_| true,
            changed,
        )
        .unwrap();
    assert!(
        admissions
            .iter()
            .all(|&(port, id, _)| participant.admits_mailbox(port, id))
    );
    let phone = candidate
        .runtime()
        .protocols
        .port(first)
        .unwrap()
        .phone_patch
        .as_ref()
        .unwrap();
    assert_eq!(requested, [phone.binding.id]);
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
    assert_eq!(participant.observations().count(), 0);
    assert!(participant.dial_selection(services, LOCAL).is_none());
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

    #[cfg(target_os = "linux")]
    static REFUSE_PHONE: AtomicBool = AtomicBool::new(false);
    #[cfg(target_os = "linux")]
    static PHONE_PREPARES: AtomicU64 = AtomicU64::new(0);
    #[cfg(target_os = "linux")]
    static PHONE_RESTORE_DEFERRALS: AtomicU64 = AtomicU64::new(0);
    #[cfg(target_os = "linux")]
    static PHONE_RELEASES: AtomicU64 = AtomicU64::new(0);
    #[cfg(target_os = "linux")]
    unsafe extern "C" fn prepare_phone(
        _: *mut c_void,
        _: *const rptadv_private_phone_host::abi::rptadv_phone_account_v1,
        count: usize,
        token: *mut *mut c_void,
    ) -> i32 {
        PHONE_PREPARES.fetch_add(count as u64, Ordering::AcqRel);
        let selected = if REFUSE_PHONE.swap(false, Ordering::AcqRel) || count != 1 {
            std::ptr::null_mut()
        } else {
            Box::into_raw(Box::new(0_u8)).cast()
        };
        // SAFETY: the fixture is called with the provider's live reservation output slot.
        unsafe { token.write(selected) };
        if selected.is_null() { -1 } else { 0 }
    }
    #[cfg(target_os = "linux")]
    unsafe extern "C" fn restore_phone(_: *mut c_void, _: *mut c_void) -> i32 {
        i32::from(
            PHONE_RESTORE_DEFERRALS
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                    left.checked_sub(1)
                })
                .is_ok(),
        )
    }
    #[cfg(target_os = "linux")]
    unsafe extern "C" fn release_phone(_: *mut c_void, token: *mut c_void) -> i32 {
        // SAFETY: this successful acknowledgment consumes the original preparation token.
        drop(unsafe { Box::from_raw(token.cast::<u8>()) });
        PHONE_RELEASES.fetch_add(1, Ordering::AcqRel);
        0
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
    #[cfg(target_os = "linux")]
    {
        let mut phone = *crate::link::session::tests::fixture_phone_provider();
        phone.prepare = Some(prepare_phone);
        phone.restore = Some(restore_phone);
        phone.release = Some(release_phone);
        table.phone_provider = std::ptr::from_mut(Box::leak(Box::new(phone))).cast();
    }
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

    let stage_with = |host: &mut Host, candidate: &PreparedConfiguration, credentials| {
        let ticket = host.stage_radio_plans(candidate.runtime()).unwrap();
        host.prepare_core(&ticket, candidate.runtime().clone(), clock())
            .unwrap();
        host.bind_core_credentials(&ticket, candidate.runtime(), credentials)?;
        Ok::<_, RuntimeError>(ticket)
    };
    let stage = |host: &mut Host| {
        stage_with(
            host,
            &changed,
            AccountCredentials::fixture(&[(
                account,
                CredentialSlot::Directory,
                version,
                b"fixture",
            )]),
        )
    };
    #[cfg(target_os = "linux")]
    {
        let requested = configuration(
            "usb",
            &[(
                Kind::PhonePatch,
                "",
                json!({"provider":{"protocol":"sip","server":"127.0.0.1","port":5060,"username":"desk"}}),
            )],
        );
        let phone = requested
            .runtime()
            .registry
            .binding(port, Kind::PhonePatch)
            .unwrap()
            .id;
        let prepares = PHONE_PREPARES.load(Ordering::Acquire);
        let credentials =
            || AccountCredentials::fixture(&[(phone, CredentialSlot::Phone, version, b"fixture")]);
        REFUSE_PHONE.store(true, Ordering::Release);
        assert!(matches!(
            stage_with(&mut host, &requested, credentials()),
            Err(RuntimeError::Preparation)
        ));
        assert_eq!(PHONE_PREPARES.load(Ordering::Acquire), prepares + 1);
        let reservation = host.radio_preparation.account_owner.as_ref().unwrap();
        assert!(!host.phone_accounts.has_pending(reservation.attempt));
        assert!(!host.asl.has_staged(reservation.attempt));
        assert_eq!(host.reap_abandoned_accounts(), Ok(true));
        assert!(host.radio_preparation.account_owner.is_none());
        assert_eq!(host.runtime.revision(), revision);
        assert_eq!(
            asl_route(&host, "2000", None).unwrap(),
            "radio@127.0.0.1:4569/2000"
        );

        // Rollback may start after the control executor refused to run Apply.
        // Drop the ticket while Restore is pending, as when its next task is refused.
        let abandoned = stage_with(&mut host, &requested, credentials()).unwrap();
        let attempt = abandoned.attempt();
        let releases = PHONE_RELEASES.load(Ordering::Acquire);
        assert_eq!(host.step_network_accounts(attempt, 3), Ok(true));
        PHONE_RESTORE_DEFERRALS.store(2, Ordering::Release);
        assert_eq!(host.restore_private_accounts(attempt), Ok(false));
        assert_eq!(PHONE_RESTORE_DEFERRALS.load(Ordering::Acquire), 1);
        drop(abandoned);

        assert_eq!(host.reap_abandoned_accounts(), Ok(false));
        assert_eq!(PHONE_RESTORE_DEFERRALS.load(Ordering::Acquire), 0);
        assert_eq!(PHONE_RELEASES.load(Ordering::Acquire), releases);
        assert!(host.phone_accounts.has_pending(attempt));
        assert_eq!(
            host.radio_preparation
                .account_owner
                .as_ref()
                .unwrap()
                .attempt,
            attempt
        );
        assert_eq!(host.reap_abandoned_accounts(), Ok(true));
        assert_eq!(PHONE_RELEASES.load(Ordering::Acquire), releases + 1);
        assert!(!host.phone_accounts.has_pending(attempt));
        assert!(host.radio_preparation.account_owner.is_none());
        assert!(Arc::ptr_eq(
            host.runtime.modular_configuration().unwrap(),
            &active
        ));
    }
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
    assert!(host.phone_accounts.has_pending(old_attempt));
    assert!(host.asl.has_staged(old_attempt));
    assert!(matches!(
        host.stage_radio_plans(changed.runtime()),
        Err(RuntimeError::Busy)
    ));

    WAIT_FOR.store(old_attempt.get(), Ordering::Release);
    drop(abandoned);
    assert!(matches!(
        host.stage_radio_plans(changed.runtime()),
        Err(RuntimeError::Busy)
    ));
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
    assert!(!host.phone_accounts.has_pending(old_attempt));
    assert!(!host.asl.has_staged(old_attempt));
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

    let attempt = replacement.attempt();
    // An ASL participant that crossed Apply needs an explicit reversal. Losing
    // its aggregate ticket cannot turn it back into an unused reservation.
    assert_eq!(
        host.asl.step(host.services, attempt, asl::Phase::Apply),
        Ok(true)
    );
    assert!(!host.asl.dormant(attempt));
    drop(replacement);
    assert_eq!(host.reap_abandoned_accounts(), Ok(false));
    assert!(host.asl.has_staged(attempt));
    assert_eq!(host.runtime.revision(), revision);
    assert_eq!(
        host.asl.step(host.services, attempt, asl::Phase::Reverse),
        Ok(true)
    );
    assert_eq!(
        host.asl.step(host.services, attempt, asl::Phase::Finish),
        Ok(true)
    );
    host.asl.release(attempt).unwrap();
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
    let mut host = Host::management_only(
        media(),
        services(),
        Instant::now(),
        rpt_advanced_core::runtime::Runtime::idle(),
    )
    .unwrap();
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
fn remote_phone_departure_is_visible_before_the_host_reaps_its_call() {
    use crate::link::session::tests::private_phone_peer_on;
    use rpt_advanced_core::command_language::PhoneHangupTarget;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let now = clock();
    let port = LOCAL.parse().unwrap();
    let owners = std::collections::BTreeMap::from([(port, host.handoff_owner(LOCAL).unwrap())]);
    let (io, provider) = private_phone_peer_on(LOCAL);
    provider.lock().unwrap().continuous_async = true;
    let source = host.phone_calls.admit(io, now.now_ms).unwrap();
    let reply = host.phone_reply(&source).unwrap();
    host.phone_calls
        .start_transport(&source, &reply, &mut host.peer_io)
        .unwrap();

    let active = host.live_domain(&owners, now).unwrap();
    let [call] = active.ports[&port].calls.as_slice() else {
        panic!("expected the private inbound call");
    };
    assert_eq!(call.call_id, source.call_id().to_string());
    assert_eq!(call.phase, "private");

    provider.lock().unwrap().source_closed = true;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !reply.ended() {
        assert!(
            Instant::now() < deadline,
            "provider close did not retire the call"
        );
        std::thread::yield_now();
    }

    let departed = host.live_domain(&owners, now).unwrap();
    assert!(departed.ports[&port].calls.is_empty());
    assert!(departed.ports[&port].call_meters.is_empty());
    assert_eq!(host.phone_source(source.call_id()), Some(&source));
    assert_eq!(
        host.hangup_selected_phone(LOCAL, PhoneHangupTarget::Call(source.call_id())),
        Err(RuntimeError::Rejected)
    );
    host.pump(now).unwrap();
    assert!(host.phone_source(source.call_id()).is_none());
    assert!(host.fixture_stop(now.now_ms + 1));
    assert_eq!(provider.lock().unwrap().drops, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn ambiguous_outgoing_hangup_keeps_each_live_call_until_selection_is_exact() {
    use crate::link::session::tests::private_phone_peer_with_call;
    use rpt_advanced_core::command_language::PhoneHangupTarget;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let now = clock();
    let config = stations(
        &[
            (LOCAL, "1000", "usb", json!({})),
            (SECOND_LOCAL, "1001", "usb2", json!({})),
        ],
        &[],
    );
    let mut host = Host::fixture_start(config, media(), services(), Instant::now(), now).unwrap();
    let start = |host: &mut Host, call_id, generation, outgoing| {
        let (io, provider) = private_phone_peer_with_call(LOCAL, call_id, generation);
        provider.lock().unwrap().no_async_thread = true;
        let source = if outgoing {
            host.phone_calls.admit_outgoing(io, now.now_ms, None, None)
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
        host.phone_calls
            .audio_routes(LOCAL)
            .map(|(source, _, _)| source)
            .collect::<Vec<_>>(),
        [&first, &second]
    );
    assert!(host.phone_calls.audio_routes(SECOND_LOCAL).next().is_none());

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
    assert_eq!(
        host.hangup_selected_phone(SECOND_LOCAL, PhoneHangupTarget::UniqueOutgoing),
        Err(RuntimeError::Rejected),
        "a unique call on another active station is not the selected station's call"
    );
    let local = LOCAL.parse().unwrap();
    let other = SECOND_LOCAL.parse().unwrap();
    let owners = std::collections::BTreeMap::from([
        (local, host.handoff_owner(LOCAL).unwrap()),
        (other, host.handoff_owner(SECOND_LOCAL).unwrap()),
    ]);
    let domain = host.live_domain(&owners, now).unwrap();
    let call_id = second.call_id().to_string();
    assert!(
        domain.ports[&local]
            .calls
            .iter()
            .any(|call| call.call_id == call_id
                && call.phase == "attached"
                && call.direction == "outgoing")
    );
    assert!(domain.ports[&other].calls.is_empty());
    assert!(!second_reply.ended());
    assert_eq!(second_provider.lock().unwrap().drops, 0);

    host.hangup_selected_phone(LOCAL, PhoneHangupTarget::UniqueOutgoing)
        .unwrap();
    host.peer_io.reap();
    assert!(second_reply.ended());
    assert_eq!(second_provider.lock().unwrap().drops, 1);
    assert!(!inbound_reply.ended());
    assert!(host.phone_calls.audio_routes(LOCAL).next().is_none());
    assert_eq!(host.phone_source(inbound.call_id()), Some(&inbound));

    host.hangup_selected_phone(LOCAL, PhoneHangupTarget::All)
        .unwrap();
    host.peer_io.reap();
    assert!(inbound_reply.ended() && host.phone_calls.is_empty());
    assert_eq!(inbound_provider.lock().unwrap().drops, 1);
    assert!(host.fixture_stop(now.now_ms));
}

#[test]
fn phone_from_an_unregistered_provider_cannot_allocate_a_call_or_login_prompt() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = mailbox_host();
    let (phone, state) = crate::link::session::tests::private_phone_peer_on(LOCAL);
    assert!(phone.source_media());
    assert!(phone.phone_account().is_some());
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
    assert_eq!(retired, [(fresh.clone(), new_reply.clone())]);
    assert!(new_reply.ended() && host.phone_source(call).is_none());
    assert_eq!(fresh_state.lock().unwrap().drops, 1);
    assert!(host.fixture_stop(60_020));
}

#[test]
fn incoming_phone_requires_a_private_media_owner_before_admission() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host();
    let (phone, provider) = crate::link::session::tests::phone_peer_on(LOCAL);
    let call = phone.identity().call_id().unwrap();
    assert!(!phone.source_media());

    assert!(matches!(
        host.incoming_peer(phone, "127.0.0.1", clock()),
        Err(RuntimeError::Rejected)
    ));

    assert!(host.phone_source(call).is_none());
    assert!(host.peers.is_empty());
    let state = provider.lock().unwrap();
    assert_eq!(state.drops, 1);
    assert!(state.bound_radio.is_none());
    drop(state);
    assert!(host.fixture_stop(20));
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
    let mut host = mailbox_host_with(media.with_prompt_fixture());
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

impl Host {
    pub(crate) fn fixture_check_legacy_phone_controls(&mut self, local: &str, call: PhoneCallId) {
        use crate::host::phone_auth::validate_phone_grammar_profile;
        use rpt_advanced_core::{command_language::HostAction, phone_dtmf::PhoneDtmfAction};

        let source = self.phone_source(call).unwrap().clone();
        let reply = self.phone_reply(&source).unwrap();
        assert_eq!(self.current_phone_reply(local, &reply).unwrap(), &source);
        self.authorize_phone_owner(local, source.account(), source.account_generation())
            .unwrap();
        let profile = self
            .runtime
            .modular_configuration()
            .unwrap()
            .protocols
            .port(local.parse().unwrap())
            .unwrap()
            .phone_patch
            .as_ref()
            .unwrap();
        let mailbox = self.phone_calls.mailbox(&source, &reply).unwrap();
        validate_phone_grammar_profile(profile, source.account(), &mailbox.id).unwrap();
        let mut changed = profile.clone();
        changed.binding.id = rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .into();
        assert!(matches!(
            validate_phone_grammar_profile(&changed, source.account(), &mailbox.id),
            Err(RuntimeError::Rejected)
        ));
        changed.binding.id = profile.binding.id;
        changed.settings.deny_mailboxes.push(mailbox.id.clone());
        assert!(matches!(
            validate_phone_grammar_profile(&changed, source.account(), &mailbox.id),
            Err(RuntimeError::Rejected)
        ));
        let grammar = HostAction::PhoneGrammar(Arc::new(PhoneDtmfAction::ExitCommandMode));
        assert!(matches!(
            self.private_action(local, reply.clone(), grammar),
            Err(RuntimeError::Unavailable)
        ));
        assert!(matches!(
            self.private_action(local, reply.clone(), HostAction::PhoneRetire),
            Err(RuntimeError::Rejected)
        ));
        assert_eq!(self.phone_source(call), Some(&source));
        assert!(reply.phone_authenticated() && !reply.ended() && !reply.phone_media_allowed());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn failed_radio_attachment_keeps_the_call_and_returns_a_private_prompt() {
    use crate::media::text::tests::{SpeechFixture, prompt_preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let speech = Arc::<SpeechFixture>::default();
    let mut host = mailbox_host_with_rows(
        prompt_preparer(Arc::clone(&speech)),
        &[(
            Kind::TelemetrySettings,
            "",
            json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
        )],
    );
    let now = clock();
    // Keep an actual retired audio generation alive through the attachment turn.
    assert!(host.leases[0].1.lock().unwrap().quiesce());
    let prior = host.runtime.node(LOCAL).unwrap().work().unwrap();
    assert!(host.try_refresh(LOCAL, now).unwrap());
    assert_eq!(
        host.runtime.status(now.now_ms)[0].1.retiring,
        Some(prior.id())
    );

    let (source, reply) = admit_command_phone(&mut host, now.now_ms);
    let mut replies = host
        .phone_calls
        .fixture_reply_queue(&source, &reply)
        .unwrap();
    authenticate_command_phone(&mut host, &source, &reply, now.now_ms);
    host.phone_calls.attach_radio(&source, &reply).unwrap();
    let pending = host.phone_calls.pending_radio_attachments();
    assert!(pending[LOCAL].contains(&reply.identity()));

    host.poll_phone_attachments(now);
    assert_eq!(host.phone_calls.pending_radio_attachments(), pending);
    assert!(reply.phone_authenticated() && !reply.ended());
    assert!(replies.pop().is_none());
    assert_eq!(
        host.runtime.status(now.now_ms)[0].1.retiring,
        Some(prior.id())
    );
    drop(prior);

    // A second authenticated caller on this port has a full private playback queue.
    let (second, _) = crate::link::session::tests::private_phone_peer_with_call(
        LOCAL,
        b"112233445566778899aabbccddeeff00",
        10,
    );
    let second = host.phone_calls.admit(second, now.now_ms).unwrap();
    let blocked = host.phone_reply(&second).unwrap();
    let mut blocked_replies = host
        .phone_calls
        .fixture_reply_queue(&second, &blocked)
        .unwrap();
    authenticate_command_phone(&mut host, &second, &blocked, now.now_ms);
    host.phone_calls.attach_radio(&second, &blocked).unwrap();
    let queue_audio = |host: &mut Host| {
        host.queue_phone_reply(
            &second,
            &blocked,
            Box::new(crate::host::voice_menu::Clip(vec![0.25; 8].into_iter())),
        )
        .unwrap();
    };
    queue_audio(&mut host);
    let mut in_flight = blocked_replies.pop().unwrap();
    assert!(in_flight.current());
    for _ in 0..16 {
        queue_audio(&mut host);
    }
    assert_eq!(host.phone_calls.pending_radio_attachments()[LOCAL].len(), 2);

    // Outgoing calls on this station belong to their own publication owners.
    let mut outgoing = |id, generation| {
        let (io, provider) =
            crate::link::session::tests::private_phone_peer_with_call(LOCAL, id, generation);
        provider.lock().unwrap().no_async_thread = true;
        let source = host
            .phone_calls
            .admit_outgoing(io, now.now_ms, None, None)
            .unwrap();
        let reply = host.phone_calls.reply(&source).unwrap();
        host.phone_calls
            .start_transport(&source, &reply, &mut host.peer_io)
            .unwrap();
        (source, reply)
    };
    let (attached, attached_reply) = outgoing(b"2233445566778899aabbccddeeff0011", 11);
    let (publishing, publishing_reply) = outgoing(b"33445566778899aabbccddeeff001122", 12);
    host.phone_calls.confirm_radio_attachment(&attached_reply);
    assert!(
        host.phone_calls
            .radio_attachment_confirmed(&attached, &attached_reply)
    );
    assert!(
        !host
            .phone_calls
            .radio_attachment_confirmed(&publishing, &publishing_reply)
    );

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
    assert!(blocked.ended() && !blocked.phone_media_allowed());
    assert!(host.phone_source(second.call_id()).is_none());
    assert!(!in_flight.current());
    let mut samples = [0.0; 8];
    assert_eq!(in_flight.render(false, &mut samples), 0);
    assert_eq!(samples, [0.0; 8]);

    assert!(
        host.phone_calls
            .radio_attachment_confirmed(&attached, &attached_reply)
    );
    assert!(attached_reply.phone_media_allowed());
    assert!(
        !host
            .phone_calls
            .radio_attachment_confirmed(&publishing, &publishing_reply)
    );
    assert!(publishing_reply.phone_media_allowed());
    host.phone_calls.confirm_radio_attachment(&publishing_reply);
    assert!(
        host.phone_calls
            .radio_attachment_confirmed(&publishing, &publishing_reply)
    );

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
    host.phone_calls.detach_radio(&source, &reply).unwrap();
    assert!(reply.phone_authenticated());
    assert!(!reply.phone_media_allowed());
    let mut detached = None;
    for digit in "*99#".chars() {
        now.now_ms += 1;
        if let Some(outcome) = host.runtime.node(LOCAL).unwrap().links().phone_digit(
            &source,
            digit,
            now.now_ms,
            reply.clone(),
        ) {
            detached = Some(outcome);
        }
    }
    let Some(DigitOutcome::Mapped(detached)) = detached else {
        panic!("the detached authenticated call must collect the mute command");
    };
    assert!(!detached.private_phone_control());
    host.immediate(
        LOCAL,
        LinkEffect::Digit(DigitOutcome::Mapped(detached)),
        now,
    )
    .unwrap();
    assert!(reply.rx_muted());
    assert!(replies.pop().is_none());

    host.phone_calls.attach_radio(&source, &reply).unwrap();
    host.phone_calls.confirm_radio_attachment(&reply);
    assert!(reply.phone_media_allowed());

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
    let (retired_source, retired_reply) = host.phone_calls.retire(&old).unwrap();
    assert_eq!(retired_source, old);
    assert!(retired_reply.ended());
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

#[cfg(target_os = "linux")]
#[test]
fn an_earlier_webrtc_session_with_the_same_generation_preserves_public_link_diagnostics() {
    use crate::{host::webrtc::PortAdmission, management::live::WebRtcObservation};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    let port = LOCAL.parse().unwrap();
    let binding = "10000000-0000-4000-8000-000000000001".parse().unwrap();
    let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
    let owners = [(port, owner.id())].into();
    let observation = Arc::new(Mutex::new(WebRtcObservation {
        binding,
        connection_generation: 1,
        transceive: false,
        graph_generation: 0,
        anchor: None,
        codec_input: None,
        decoded: None,
        ingress: None,
        sender_rate: None,
        receiver_quality: Vec::new(),
    }));
    let mut routes = host
        .attach_webrtc(
            PortAdmission {
                port,
                session: "10000000-0000-4000-8000-000000000002".parse().unwrap(),
                transceive: false,
                keys: None,
                closed: Arc::default(),
                observation: Arc::clone(&observation),
            },
            owner,
            clock(),
        )
        .unwrap();
    let mut endpoint = None;
    pump_until(&mut host, |_| {
        if endpoint.is_none() {
            endpoint = routes.take();
        }
        endpoint.as_ref().is_some_and(|e| e.admitted())
    });

    let remote = "2000";
    host.runtime.incoming(LOCAL, remote, true).unwrap();
    let (connection, session) = stage_link_peer(&mut host, remote, peer(8000).0);
    let reply = host.peers.last().unwrap().control.reply_target();
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .attach_ingress(PeerIdentity::from_operator(remote).unwrap(), reply)
        .unwrap();
    // ICE generations and numeric link connection generations are independent namespaces.
    observation.lock().unwrap().connection_generation = connection;
    let cut = host.live_domain(&owners, clock()).unwrap();
    let status = &cut.ports[&port];
    assert_eq!(status.webrtc[&binding].connection_generation, connection);
    assert_eq!(
        status
            .peers
            .iter()
            .filter(|p| p.connection == Some(connection))
            .count(),
        2
    );
    assert_eq!(
        status.link_meters.keys().collect::<Vec<_>>(),
        [&("allstarlink:2000".to_owned(), connection)]
    );

    drop(endpoint);
    drop(routes);
    session.stop();
    assert!(host.fixture_stop(20));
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
    host.announce_peer_attachment(LOCAL, "3000", other);
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());
    host.announce_peer_attachment(LOCAL, "2000", connection);
    let result = host.take_phone_reply(&source, &reply).unwrap().unwrap();
    assert_eq!(result.source(), &source);
    host.announce_peer_attachment(LOCAL, "2000", connection);
    assert!(host.take_phone_reply(&source, &reply).unwrap().is_none());

    host.pending_link_dials.insert(other, receipt());
    assert!(host.retire_phone(&source));
    let (replacement, replacement_reply) = authenticated_command_phone(&mut host);
    assert_eq!(replacement.call_id(), source.call_id());
    assert_ne!(replacement.ingress(), source.ingress());
    host.announce_peer_attachment(LOCAL, "3000", other);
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
    // A dial can settle before the replaced audio generation has detached.
    pump_until(&mut host, |host| {
        host.runtime
            .status(clock().now_ms)
            .iter()
            .any(|(node, status)| {
                node == LOCAL && status.active.is_some() && status.retiring.is_none()
            })
    });
    assert!(generation.is_current());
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
    let LinkEffect::PrivatePhoneControl(recipient, action, permit) = &attach else {
        panic!("expected the private reverse-patch attach");
    };
    assert!(matches!(exit, LinkEffect::VoiceMenu(true, _)));
    assert_eq!(recipient, &reply);
    assert!(permit.current(Some(now.now_ms)));

    // Even a still-live accepted command belongs to its exact originating port.
    assert!(matches!(
        host.immediate(
            SECOND_LOCAL,
            LinkEffect::PrivatePhoneControl(recipient.clone(), action.clone(), permit.clone()),
            now,
        ),
        Err(RuntimeError::Rejected)
    ));
    assert_eq!(host.phone_source(old.call_id()), Some(&old));
    assert!(reply.phone_authenticated() && !reply.phone_media_allowed());
    assert!(host.phone_calls.pending_radio_attachments().is_empty());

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
fn authenticated_phone_hears_link_status_on_its_private_reply_queue() {
    use crate::media::text::tests::{SpeechFixture, prompt_preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let speech = Arc::<SpeechFixture>::default();
    let mut host = mailbox_host_with_rows(
        prompt_preparer(Arc::clone(&speech)),
        &[(
            Kind::TelemetrySettings,
            "",
            json!({"speech":{"voice":"voice.onnx","level_db":0}}),
        )],
    );
    let (source, reply, mut replies) = attached_command_phone(&mut host);
    let mut now = clock();
    let status = admitted_caller_effect(&mut host, &source, &reply, "*70#", &mut now);
    host.immediate(LOCAL, status, now).unwrap();

    let mut rendered = Vec::new();
    collect_marked_link_audio(&mut replies, &source, &mut rendered);
    assert_eq!(rendered.len(), 1);
    assert!(!rendered[0].is_empty());
    assert!(
        speech
            .opened
            .lock()
            .unwrap()
            .iter()
            .any(|message| message.eq_ignore_ascii_case("No links"))
    );
    assert!(host.fixture_stop(now.now_ms + 1));
}

#[test]
fn phone_link_commands_speak_the_existing_rf_connection_and_rejection_messages() {
    use crate::media::text::tests::{SpeechFixture, prompt_preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mailbox_host_with_rows(
        prompt_preparer(Arc::new(SpeechFixture::with_fragment_samples(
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
            host.announce_peer_attachment(LOCAL, remote, connection);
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
    use crate::media::text::tests::{SpeechFixture, prompt_preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (setting, expected) in [
        ("callsign", Some("W,1,X,Y,Z,-,R connected")),
        ("off", Some("Command completed")),
    ] {
        let speech = Arc::<SpeechFixture>::default();
        let mut host = mailbox_host_with_rows(
            prompt_preparer(Arc::clone(&speech)),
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
        host.announce_peer_attachment(LOCAL, remote, connection);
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
    use crate::media::text::tests::{SpeechFixture, prompt_preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let speech = Arc::<SpeechFixture>::default();
    let mut host = mailbox_host_with_rows(
        prompt_preparer(Arc::clone(&speech)),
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
