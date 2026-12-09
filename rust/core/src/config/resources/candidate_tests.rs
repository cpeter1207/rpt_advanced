//! Candidate assembly and registry behavior from captured documents.

use super::*;
use crate::config::resources::ScopeParent;
use serde_json::json;

const SITE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const FIRST: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const SECOND: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const SECTION: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const OTHER_SECTION: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
const FIRST_KEY: &str = " /../Radio:é #;\t ";
const SECOND_KEY: &str = " /../radio:é #;\t ";

const SITE_JSON: &[u8] = br#"{
    "id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa","kind":"metadata",
    "configuration":{"name":"Station","inherit_from":null,"enabled":false,
                     "callsign":"N0SITE","language":"fr-ca"}
}"#;
const FIRST_JSON: &str = r#"{
    "id":"BBBBBBBB-BBBB-4BBB-8BBB-BBBBBBBBBBBB", "kind":"metadata",
    "key":" /../Radio:é #;\t ",
    "configuration":{"name":"  Main repeater #1 ;  ","inherit_from":"site","callsign":""}
}"#;
const SECOND_JSON: &[u8] = br#"{
    "id":"cccccccc-cccc-4ccc-8ccc-cccccccccccc","kind":"metadata",
    "configuration":{"name":"Backup","inherit_from":"site","enabled":true}
}"#;

fn id(value: &str) -> ResourceId {
    value.parse().unwrap()
}

fn site() -> ResourceScope {
    ResourceScope::Site(id(SITE))
}

fn first() -> ResourceScope {
    ResourceScope::Port(id(FIRST))
}

fn binding(id: &str, scope: ResourceScope, kind: ResourceKind) -> ResourceBinding {
    ResourceBinding {
        id: self::id(id),
        scope,
        kind,
    }
}

fn capture(binding: ResourceBinding, json: &[u8]) -> CapturedResource<'_> {
    CapturedResource { binding, json }
}

fn metadata(site_json: &[u8]) -> [CapturedResource<'_>; 3] {
    [
        capture(binding(SITE, site(), ResourceKind::Metadata), site_json),
        capture(
            binding(FIRST, first(), ResourceKind::Metadata),
            FIRST_JSON.as_bytes(),
        ),
        capture(
            binding(
                SECOND,
                ResourceScope::Port(id(SECOND)),
                ResourceKind::Metadata,
            ),
            SECOND_JSON,
        ),
    ]
}

fn registry(resources: &[ResourceBinding]) -> ResourceRegistry {
    ResourceRegistry::new(
        id(SITE),
        &[
            (id(FIRST), PortKey::new(FIRST_KEY)),
            (id(SECOND), PortKey::new(SECOND_KEY)),
        ],
        resources,
    )
    .unwrap()
}

#[test]
fn multiport_is_site_only_and_missing_mode_preserves_legacy_ports() {
    let empty = ResourceRegistry::new(id(SITE), &[], &[]).unwrap();
    let single =
        ResourceRegistry::new(id(SITE), &[(id(FIRST), PortKey::new(FIRST_KEY))], &[]).unwrap();
    let multiple = registry(&[]);
    let captures = metadata(SITE_JSON);
    let unconfigured = ModularCandidate::assemble(&empty, &captures[..1]).unwrap();
    let one = ModularCandidate::assemble(&single, &captures[..2]).unwrap();
    let legacy = ModularCandidate::assemble(&multiple, &captures).unwrap();
    assert!(!unconfigured.multiport());
    assert!(!one.multiport());
    assert!(legacy.multiport());
    assert!(one.validate_port_transition_from(&unconfigured).is_ok());
    for (error, problem) in [
        (
            legacy.validate_port_transition_from(&one).unwrap_err(),
            CandidateProblem::MultiplePortsDisabled,
        ),
        (
            unconfigured
                .validate_port_transition_from(&one)
                .unwrap_err(),
            CandidateProblem::SinglePortRemoval,
        ),
    ] {
        assert_eq!(error.problem, problem);
        assert!(error.to_string().contains("multiport"));
        assert_redacted(&error);
    }

    let mut renamed: Value = serde_json::from_str(FIRST_JSON).unwrap();
    renamed["configuration"]["name"] = json!("Main repeater");
    let edited_port = serde_json::to_vec(&renamed).unwrap();
    let edited = ModularCandidate::assemble(
        &single,
        &[captures[0], capture(captures[1].binding, &edited_port)],
    )
    .unwrap();
    edited.validate_port_transition_from(&one).unwrap();

    let with_mode = |multiport: Value| {
        let mut doc: Value = serde_json::from_slice(SITE_JSON).unwrap();
        doc["configuration"]["multiport"] = multiport;
        doc.to_string()
    };
    let single_only = with_mode(json!(false));
    assert!(ModularCandidate::assemble(&multiple, &metadata(single_only.as_bytes())).is_err());
    let enabled = with_mode(json!(true));
    let candidate = ModularCandidate::assemble(&multiple, &metadata(enabled.as_bytes())).unwrap();
    assert!(candidate.validate_port_transition_from(&one).is_ok());

    let invalid = with_mode(json!("invalid"));
    let candidate = ModularCandidate::assemble(&multiple, &metadata(invalid.as_bytes())).unwrap();
    assert!(candidate.multiport());
    assert!(
        candidate
            .warnings()
            .iter()
            .any(|warning| { warning.warning == ResourceWarning::InvalidValue("multiport") })
    );
}

#[test]
fn exact_port_identities_survive_changes_to_inherited_metadata() {
    let registry = registry(&[]);
    assert_eq!(registry.port_id(&PortKey::new(FIRST_KEY)), Some(id(FIRST)));
    assert_eq!(
        registry.port_id(&PortKey::new(SECOND_KEY)),
        Some(id(SECOND))
    );
    assert_eq!(registry.port_id(&PortKey::new(FIRST_KEY.trim())), None);
    assert_eq!(
        id(FIRST).to_string(),
        "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
    );
    assert_eq!(
        registry
            .binding(site(), ResourceKind::Metadata)
            .map(|binding| binding.id),
        Some(id(SITE))
    );

    let original = ModularCandidate::assemble(&registry, &metadata(SITE_JSON)).unwrap();
    let first_port = original.port_metadata(id(FIRST)).unwrap();
    let second_port = original.port_metadata(id(SECOND)).unwrap();
    assert_eq!(original.site_metadata().local().name, "Station");
    assert_eq!(first_port.local().name, "  Main repeater #1 ;  ");
    assert_eq!(first_port.local().inherit_from, ScopeParent::Site);
    assert_eq!(first_port.local().enabled, None);
    let effective = first_port.effective(original.site_metadata());
    assert!(!effective.enabled);
    assert_eq!(effective.callsign, "");
    assert_eq!(effective.language, "fr-CA");
    let effective = second_port.effective(original.site_metadata());
    assert_eq!(effective.name, "Backup");
    assert!(effective.enabled);
    assert_eq!(effective.callsign, "N0SITE");

    let updated = ModularCandidate::assemble(
        &registry,
        &metadata(
            br#"{
            "id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa","kind":"metadata",
            "configuration":{"name":"Updated site","inherit_from":null,"callsign":"N1NEW",
                             "language":"en-gb"}
        }"#,
        ),
    )
    .unwrap();
    let effective = updated
        .port_metadata(id(FIRST))
        .unwrap()
        .effective(updated.site_metadata());
    assert_eq!(effective.name, "  Main repeater #1 ;  ");
    assert!(effective.enabled);
    assert_eq!(effective.callsign, "");
    assert_eq!(effective.language, "en-GB");
    assert_eq!(
        updated
            .port_metadata(id(SECOND))
            .unwrap()
            .effective(updated.site_metadata())
            .callsign,
        "N1NEW"
    );
    assert_eq!(registry.port_id(&PortKey::new(FIRST_KEY)), Some(id(FIRST)));
}

#[test]
fn missing_ordinary_documents_keep_their_bound_empty_overrides() {
    let rx = binding(SECTION, first(), ResourceKind::RxAudio);
    let site_control = binding(OTHER_SECTION, site(), ResourceKind::Control);
    let registry = registry(&[rx, site_control]);
    let captures = metadata(SITE_JSON);
    let missing = ModularCandidate::assemble(&registry, &captures).unwrap();
    let missing_rx = missing.staged(first(), ResourceKind::RxAudio).unwrap();
    assert_eq!(missing_rx.binding(), rx);
    assert!(missing_rx.is_empty());
    assert!(!missing_rx.was_captured());
    let empty =
        br#"{"id":"dddddddd-dddd-4ddd-8ddd-dddddddddddd","kind":"rx-audio","configuration":{}}"#;
    let mut with_empty = captures.to_vec();
    with_empty.push(capture(rx, empty));
    let candidate = ModularCandidate::assemble(&registry, &with_empty).unwrap();
    let local = candidate.staged(first(), ResourceKind::RxAudio).unwrap();
    assert!(local.is_empty() && local.was_captured());
    let missing_control = missing.staged(site(), ResourceKind::Control).unwrap();
    assert_eq!(missing_control.binding(), site_control);
    assert!(missing_control.is_empty());

    let input = br#"{
        "id":"dddddddd-dddd-4ddd-8ddd-dddddddddddd","kind":"rx-audio",
        "configuration":{"deemphasis":{"enabled":true}}
    }"#
    .to_vec();
    let edited = {
        let mut captures = captures.to_vec();
        captures.push(capture(rx, &input));
        ModularCandidate::assemble(&registry, &captures).unwrap()
    };
    drop(input);
    let staged = edited.staged(first(), ResourceKind::RxAudio).unwrap();
    assert_eq!(staged.binding(), rx);
    assert!(!staged.is_empty());
    assert_eq!(staged.fields["deemphasis"], json!({"enabled": true}));

    let removed = ModularCandidate::assemble(&registry, &captures).unwrap();
    assert_eq!(
        removed
            .staged(first(), ResourceKind::RxAudio)
            .unwrap()
            .binding(),
        rx
    );
    assert!(
        removed
            .staged(first(), ResourceKind::RxAudio)
            .unwrap()
            .is_empty()
    );
    assert!(removed.staged(first(), ResourceKind::TxAudio).is_none());
}

#[test]
fn protocol_presence_requires_an_explicit_capture_for_that_port_and_kind() {
    let definitions = [
        (
            "11111111-1111-4111-8111-111111111111",
            site(),
            ResourceKind::Allstarlink,
            "allstarlink",
        ),
        (
            "22222222-2222-4222-8222-222222222222",
            site(),
            ResourceKind::Echolink,
            "echolink",
        ),
        (
            "33333333-3333-4333-8333-333333333333",
            site(),
            ResourceKind::PhonePatch,
            "phone-patch",
        ),
        (
            "44444444-4444-4444-8444-444444444444",
            first(),
            ResourceKind::Echolink,
            "echolink",
        ),
        (
            "55555555-5555-4555-8555-555555555555",
            first(),
            ResourceKind::Allstarlink,
            "allstarlink",
        ),
        (
            "66666666-6666-4666-8666-666666666666",
            first(),
            ResourceKind::PhonePatch,
            "phone-patch",
        ),
        (
            "77777777-7777-4777-8777-777777777777",
            first(),
            ResourceKind::PeerAudio,
            "peer-audio",
        ),
    ];
    let bindings = definitions.map(|(id, scope, kind, _)| binding(id, scope, kind));
    let records = definitions
        .map(|(id, _, _, kind)| format!(r#"{{"id":"{id}","kind":"{kind}","configuration":{{}}}}"#));
    let registry = registry(&bindings);
    let mut captures = metadata(SITE_JSON).to_vec();
    captures.extend(
        bindings
            .into_iter()
            .zip(&records)
            .take(3)
            .map(|(binding, record)| capture(binding, record.as_bytes())),
    );
    let absent = ModularCandidate::assemble(&registry, &captures).unwrap();
    assert!(absent.staged(site(), ResourceKind::Echolink).is_some());
    assert_eq!(absent.port_protocols(id(FIRST)).count(), 0);
    assert_eq!(absent.port_protocols(id(SECOND)).count(), 0);
    assert!(absent.staged(first(), ResourceKind::Echolink).is_none());
    assert!(
        absent
            .staged(first(), ResourceKind::PeerAudio)
            .unwrap()
            .is_empty()
    );

    captures.push(capture(bindings[3], records[3].as_bytes()));
    let echo_only = ModularCandidate::assemble(&registry, &captures).unwrap();
    assert!(
        !echo_only
            .port_metadata(id(FIRST))
            .unwrap()
            .effective(echo_only.site_metadata())
            .enabled
    );
    assert_eq!(
        echo_only.port_protocols(id(FIRST)).collect::<Vec<_>>(),
        [bindings[3]]
    );
    assert_eq!(echo_only.port_protocols(id(SECOND)).count(), 0);

    for index in 4..bindings.len() {
        captures.push(capture(bindings[index], records[index].as_bytes()));
    }
    let all = ModularCandidate::assemble(&registry, &captures).unwrap();
    let mut instance_ids: Vec<_> = all
        .port_protocols(id(FIRST))
        .map(|binding| binding.id)
        .collect();
    instance_ids.sort_unstable();
    assert_eq!(
        instance_ids,
        [
            id("44444444-4444-4444-8444-444444444444"),
            id("55555555-5555-4555-8555-555555555555"),
            id("66666666-6666-4666-8666-666666666666"),
        ]
    );
}

#[test]
fn registry_rejects_conflicting_identity_slots_and_owner_roles() {
    let radio = binding(SECTION, first(), ResourceKind::Radio);
    let cases = [
        (
            vec![(id(SITE), PortKey::new(FIRST_KEY))],
            vec![],
            CandidateProblem::DuplicateId,
        ),
        (
            vec![
                (id(FIRST), PortKey::new(FIRST_KEY)),
                (id(SECOND), PortKey::new(FIRST_KEY)),
            ],
            vec![],
            CandidateProblem::DuplicatePortKey,
        ),
        (
            vec![
                (id(FIRST), PortKey::new(FIRST_KEY)),
                (id(FIRST), PortKey::new(SECOND_KEY)),
            ],
            vec![],
            CandidateProblem::DuplicateId,
        ),
        (
            vec![(id(FIRST), PortKey::new(FIRST_KEY))],
            vec![radio, binding(SECTION, site(), ResourceKind::Radio)],
            CandidateProblem::DuplicateId,
        ),
        (
            vec![(id(FIRST), PortKey::new(FIRST_KEY))],
            vec![radio, binding(OTHER_SECTION, first(), ResourceKind::Radio)],
            CandidateProblem::DuplicateSlot,
        ),
        (vec![], vec![radio], CandidateProblem::InvalidOwner),
        (
            vec![],
            vec![binding(
                SECTION,
                ResourceScope::Port(id(SITE)),
                ResourceKind::Radio,
            )],
            CandidateProblem::InvalidOwner,
        ),
        (
            vec![(id(FIRST), PortKey::new(FIRST_KEY))],
            vec![binding(
                SECTION,
                ResourceScope::Site(id(FIRST)),
                ResourceKind::Radio,
            )],
            CandidateProblem::InvalidOwner,
        ),
        (
            vec![],
            vec![binding(SECTION, site(), ResourceKind::Metadata)],
            CandidateProblem::DuplicateSlot,
        ),
    ];
    for (ports, resources, expected) in cases {
        let error = ResourceRegistry::new(id(SITE), &ports, &resources).unwrap_err();
        assert_eq!(error.problem, expected);
        assert_redacted(&error);
    }
}

#[test]
fn named_registry_entries_require_their_declared_slot_kind_owner_and_unique_identity() {
    use CandidateProblem::{DuplicateId, InvalidOwner, UnexpectedBinding};
    use ResourceKind::{Device, Macro, Radio};

    let ports = [(id(FIRST), PortKey::new(FIRST_KEY))];
    let site_device = binding(SECTION, site(), Device);
    let key = PortKey::new("interface");
    let registry =
        ResourceRegistry::with_members(id(SITE), &ports, &[], &[(site_device, key.clone())])
            .unwrap();
    assert_eq!(
        registry.named_binding(site(), Device, &key),
        Some(site_device)
    );
    assert_eq!(
        ResourceRegistry::new(id(SITE), &ports, &[site_device]).unwrap_err(),
        CandidateError {
            resource: site_device,
            problem: UnexpectedBinding
        }
    );

    for (row, problem) in [
        (binding(OTHER_SECTION, site(), Radio), InvalidOwner),
        (binding(OTHER_SECTION, first(), Device), InvalidOwner),
        (
            binding(OTHER_SECTION, ResourceScope::Port(id(SECOND)), Macro),
            InvalidOwner,
        ),
        (binding(SECTION, first(), Macro), DuplicateId),
    ] {
        let members = [(site_device, key.clone()), (row, PortKey::new("Net"))];
        assert_eq!(
            ResourceRegistry::with_members(id(SITE), &ports, &[], &members).unwrap_err(),
            CandidateError {
                resource: row,
                problem
            }
        );
    }
}

#[test]
fn event_profiles_require_the_command_scope_to_belong_to_the_current_candidate() {
    use crate::config::resources::events::EventError;

    let registered = registry(&[]);
    let captures = metadata(SITE_JSON);
    let previous = ModularCandidate::assemble(&registered, &captures).unwrap();

    let new_site = ResourceScope::Site(id(SECTION));
    let empty = ResourceRegistry::new(new_site.id(), &[], &[]).unwrap();
    let mut document: Value = serde_json::from_slice(SITE_JSON).unwrap();
    document["id"] = json!(SECTION);
    let bytes = serde_json::to_vec(&document).unwrap();
    let current =
        ModularCandidate::assemble(&empty, &[capture(new_site.metadata_binding(), &bytes)])
            .unwrap();

    for (scope, expected_key) in [
        (site(), None),
        (first(), Some(FIRST_KEY)),
        (ResourceScope::Port(id(SECOND)), Some(SECOND_KEY)),
    ] {
        assert!(matches!(
            current.command_language(scope),
            Err(crate::command_language::LanguageError::MissingResource)
        ));
        let commands = previous.command_language(scope).unwrap();
        let events = previous.event_profiles(&commands, None).unwrap();
        assert_eq!(events.port_key.as_ref().map(PortKey::as_str), expected_key);
        assert!(matches!(
            current.event_profiles(&commands, None),
            Err(EventError::Relationship)
        ));
    }
    let commands = current.command_language(new_site).unwrap();
    assert!(
        current
            .event_profiles(&commands, None)
            .unwrap()
            .port_key
            .is_none()
    );
}

#[test]
fn command_projection_warns_on_a_contact_selector_with_a_leading_zero() {
    use crate::command_language::LanguageWarning;

    let input = binding(SECTION, first(), ResourceKind::Input);
    let registry = ResourceRegistry::with_members(
        id(SITE),
        &[(id(FIRST), PortKey::new(FIRST_KEY))],
        &[],
        &[(input, PortKey::new("contact"))],
    )
    .unwrap();
    for (selector, warns) in [("21", false), ("021", true)] {
        let body = serde_json::to_vec(&json!({"id":SECTION,"kind":input.kind.as_str(),
            "key":"contact","configuration":{"enabled":true,"dtmf_id":selector,
            "source":{"type":"gpiod","device":"gpiochip0","line":"1"}}}))
        .unwrap();
        let mut captures = metadata(SITE_JSON)[..2].to_vec();
        captures.push(capture(input, &body));
        let candidate = ModularCandidate::assemble(&registry, &captures).unwrap();
        let commands = candidate.command_language(first()).unwrap();
        assert_eq!(
            commands
                .language
                .warnings
                .contains(&LanguageWarning::Invalid("dtmf_id")),
            warns
        );
    }
}

#[test]
fn inherited_startup_event_uses_the_published_port_macro_owner() {
    use crate::config::resources::events::EventError;

    let site_macro = binding(SECTION, site(), ResourceKind::Macro);
    let port_macro = binding(OTHER_SECTION, first(), ResourceKind::Macro);
    let event = binding(
        "12345678-1111-4222-8333-444444444444",
        site(),
        ResourceKind::Event,
    );
    let ports = [
        (id(FIRST), PortKey::new(FIRST_KEY)),
        (id(SECOND), PortKey::new(SECOND_KEY)),
    ];
    let members = [
        (site_macro, PortKey::new("notice")),
        (port_macro, PortKey::new("notice")),
        (event, PortKey::new("startup")),
    ];
    let registry = ResourceRegistry::with_members(id(SITE), &ports, &[], &members).unwrap();
    let macro_bytes = |binding: ResourceBinding| {
        serde_json::to_vec(
            &json!({"id":binding.id.to_string(),"kind":"macro","key":"notice",
            "configuration":{"actions":[{"action":"announce_time"}]}}),
        )
        .unwrap()
    };
    let site_body = macro_bytes(site_macro);
    let port_body = macro_bytes(port_macro);
    let start = serde_json::to_vec(
        &json!({"id":event.id.to_string(),"kind":"event","key":"startup",
        "start":{"at":"controller_start","macro":"notice"}}),
    )
    .unwrap();
    let mut captures = metadata(SITE_JSON).to_vec();
    captures.extend([capture(site_macro, &site_body), capture(event, &start)]);
    let before = ModularCandidate::assemble(&registry, &captures).unwrap();
    let inherited = before.command_language(first()).unwrap();
    let scheduled = before.event_profiles(&inherited, None).unwrap();
    let [initial] = scheduled.events.as_slice() else {
        panic!("expected one startup event");
    };
    assert_eq!(initial.start.command.binding, site_macro);

    captures.push(capture(port_macro, &port_body));
    let after = ModularCandidate::assemble(&registry, &captures).unwrap();
    assert!(matches!(
        after.event_profiles(&inherited, None),
        Err(EventError::Relationship)
    ));
    for (scope, expected_macro) in [
        (first(), port_macro),
        (ResourceScope::Port(id(SECOND)), site_macro),
    ] {
        let commands = after.command_language(scope).unwrap();
        let scheduled = after.event_profiles(&commands, None).unwrap();
        let [startup] = scheduled.events.as_slice() else {
            panic!("expected one startup event");
        };
        assert_eq!((startup.owner, startup.binding), (scope, event));
        assert_eq!(startup.start.command.binding, expected_macro);
        assert_eq!(startup.start.command.key, "notice");
    }
}

#[test]
fn mailbox_inheritance_requires_the_current_registered_scope() {
    let site_mailbox = binding(SECTION, site(), ResourceKind::Mailbox);
    let port_mailbox = binding(OTHER_SECTION, first(), ResourceKind::Mailbox);
    let number = PortKey::new("100");
    let registry = ResourceRegistry::with_members(
        id(SITE),
        &[
            (id(FIRST), PortKey::new(FIRST_KEY)),
            (id(SECOND), PortKey::new(SECOND_KEY)),
        ],
        &[],
        &[
            (site_mailbox, number.clone()),
            (port_mailbox, number.clone()),
        ],
    )
    .unwrap();
    assert_debug_redacted(format!("{registry:?}"));
    assert_eq!(
        registry.effective_mailbox(first(), &number),
        Some(port_mailbox)
    );
    assert_eq!(
        registry.effective_mailbox(ResourceScope::Port(id(SECOND)), &number),
        Some(site_mailbox)
    );
    for wrong_scope in [
        ResourceScope::Site(id(FIRST)),
        ResourceScope::Port(id(SECTION)),
    ] {
        assert_eq!(registry.effective_mailbox(wrong_scope, &number), None);
    }
}

#[test]
fn capturing_named_siblings_preserves_the_registered_key_and_uuid_pair() {
    let first = binding(SECTION, site(), ResourceKind::Message);
    let second = binding(OTHER_SECTION, site(), ResourceKind::Message);
    let registry = ResourceRegistry::with_members(
        id(SITE),
        &[],
        &[],
        &[(first, PortKey::new("Net")), (second, PortKey::new("net"))],
    )
    .unwrap();
    let document = |binding: ResourceBinding, key: &str, text: &str| {
        serde_json::to_vec(
            &json!({"id":binding.id.to_string(),"kind":"message","key":key,
            "configuration":{"content":text}}),
        )
        .unwrap()
    };
    let first_json = document(first, "Net", "Net opening");
    let second_json = document(second, "net", "Net closing");
    let site_metadata = capture(site().metadata_binding(), SITE_JSON);
    let candidate = ModularCandidate::assemble(
        &registry,
        &[
            site_metadata,
            capture(second, &second_json),
            capture(first, &first_json),
        ],
    )
    .unwrap();
    assert_eq!(
        candidate.staged_member(first).unwrap().fields()["content"],
        "Net opening"
    );
    assert_eq!(
        candidate.staged_member(second).unwrap().fields()["content"],
        "Net closing"
    );

    let renamed = document(first, "net", "Net opening");
    let error = ModularCandidate::assemble(&registry, &[site_metadata, capture(first, &renamed)])
        .unwrap_err();
    assert_eq!(
        error,
        CandidateError {
            resource: first,
            problem: CandidateProblem::InvalidEnvelope("key")
        }
    );
}

#[test]
fn capture_errors_are_structural_atomic_and_value_free() {
    use CandidateProblem::{Decode, InvalidEnvelope};
    use ResourceKind::{Echolink, Metadata, Radio};

    let radio = binding(SECTION, first(), Radio);
    let registry = registry(&[radio]);
    let valid = metadata(SITE_JSON);
    let valid_radio = br#"{"id":"dddddddd-dddd-4ddd-8ddd-dddddddddddd",
                          "kind":"radio","configuration":{}}"#;
    let invalid = [
        (
            radio,
            r#"{"id":"secret-value-marker","kind":"radio","configuration":{}}"#,
            InvalidEnvelope("id"),
        ),
        (
            radio,
            r#"{"id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa","kind":"radio","configuration":{}}"#,
            InvalidEnvelope("id"),
        ),
        (
            radio,
            r#"{"id":"dddddddd-dddd-4ddd-8ddd-dddddddddddd","kind":"secret-value-marker","configuration":{}}"#,
            InvalidEnvelope("kind"),
        ),
        (
            radio,
            r#"{"id":"dddddddd-dddd-4ddd-8ddd-dddddddddddd","kind":"radio","configuration":"secret-value-marker"}"#,
            InvalidEnvelope("configuration"),
        ),
        (
            radio,
            r#"{"id":"dddddddd-dddd-4ddd-8ddd-dddddddddddd","kind":"radio","configuration":{},"key":"secret-value-marker"}"#,
            InvalidEnvelope("key"),
        ),
        (
            radio,
            r#"{"secret-key-marker":"secret-value-marker","#,
            Decode(JsonResourceError::InvalidJson {
                line: 1,
                column: 45,
            }),
        ),
        (
            radio,
            r#"{"configuration":{"secret-key-marker":1,"secret-key-mark\u0065r":2}}"#,
            Decode(JsonResourceError::InvalidJson {
                line: 1,
                column: 65,
            }),
        ),
        (radio, "[]", Decode(JsonResourceError::ExpectedObject)),
        (
            binding(SECTION, site(), Radio),
            std::str::from_utf8(valid_radio).unwrap(),
            CandidateProblem::UnexpectedBinding,
        ),
        (
            binding(SECTION, first(), Echolink),
            std::str::from_utf8(valid_radio).unwrap(),
            CandidateProblem::UnexpectedBinding,
        ),
        (
            binding(OTHER_SECTION, first(), Radio),
            std::str::from_utf8(valid_radio).unwrap(),
            CandidateProblem::UnexpectedBinding,
        ),
    ];
    for (binding, json, expected) in invalid {
        let mut input = valid.to_vec();
        input.push(capture(binding, json.as_bytes()));
        let error = ModularCandidate::assemble(&registry, &input).unwrap_err();
        // Decoder line and column are deliberately not a contractual spelling.
        if matches!(expected, Decode(JsonResourceError::InvalidJson { .. })) {
            assert!(matches!(
                error.problem,
                Decode(JsonResourceError::InvalidJson { .. })
            ));
        } else {
            assert_eq!(error.problem, expected);
        }
        assert_redacted(&error);
    }
    for (document, problem) in [
        (
            br#"{"id":"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb","kind":"metadata",
                  "key":"secret-value-marker","configuration":{"name":"Port","inherit_from":"site"}}"#.as_slice(),
            InvalidEnvelope("key"),
        ),
        (
            br#"{"id":"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb","kind":"metadata",
                  "configuration":{"name":"","inherit_from":"site"}}"#.as_slice(),
            Decode(JsonResourceError::InvalidName),
        ),
        (
            br#"{"id":"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb","kind":"metadata",
                  "configuration":{"name":"Port","inherit_from":"secret-value-marker"}}"#.as_slice(),
            Decode(JsonResourceError::InvalidParent(ScopeParent::Site)),
        ),
    ] {
        let input = [
            valid[0],
            capture(binding(FIRST, first(), Metadata), document),
            valid[2],
        ];
        let error = ModularCandidate::assemble(&registry, &input).unwrap_err();
        assert_eq!(error.problem, problem);
        assert_redacted(&error);
    }
    for remaining in [&valid[..2], &valid[1..]] {
        let error = ModularCandidate::assemble(&registry, remaining).unwrap_err();
        assert_eq!(error.problem, CandidateProblem::MissingMetadata);
        assert!(error.to_string().contains("required metadata is missing"));
        assert_redacted(&error);
    }
    let mut input = valid.to_vec();
    input.extend([capture(radio, valid_radio), capture(radio, valid_radio)]);
    let error = ModularCandidate::assemble(&registry, &input).unwrap_err();
    assert_eq!(error.problem, CandidateProblem::DuplicateCapture);
    assert!(error.to_string().contains("duplicate capture"));
    assert_redacted(&error);

    input.pop();
    assert!(ModularCandidate::assemble(&registry, &input).is_ok());
    let error = "secret-value-marker".parse::<ResourceId>().unwrap_err();
    assert_redacted(&error);
}

#[test]
fn warnings_keep_valid_metadata_and_payloads_stay_opaque_staging_data() {
    let echo = binding(SECTION, first(), ResourceKind::Echolink);
    let registry = registry(&[echo]);
    let [site, _, other] = metadata(SITE_JSON);
    let captures = [
        site,
        capture(
            binding(FIRST, first(), ResourceKind::Metadata),
            br#"{
                "id":"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb","kind":"metadata",
                "owner":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa","scope":"site",
                "secret-key-marker":"secret-value-marker",
                "configuration":{"name":"Port","inherit_from":"site","enabled":"secret-value-marker",
                                 "language":["secret-value-marker"],"callsign":"N1PORT",
                                 "another-secret-key-marker":"secret-value-marker"}
            }"#,
        ),
        other,
        capture(
            echo,
            br#"{
                "id":"dddddddd-dddd-4ddd-8ddd-dddddddddddd","kind":"echolink",
                "configuration":{"proxy":{"password":"secret-value-marker"},
                                 "still-opaque":{"enabled":1e400}}
            }"#,
        ),
    ];
    let candidate = ModularCandidate::assemble(&registry, &captures).unwrap();
    let warnings = candidate.warnings();
    assert_eq!(warnings.len(), 6);
    for (warning, count) in [
        (ResourceWarning::UnknownField, 4),
        (ResourceWarning::InvalidValue("enabled"), 1),
        (ResourceWarning::InvalidValue("language"), 1),
    ] {
        assert_eq!(
            warnings
                .iter()
                .filter(|item| item.warning == warning)
                .count(),
            count
        );
    }
    for warning in warnings {
        assert_eq!(warning.resource.id, id(FIRST));
        assert_redacted(warning);
    }
    let effective = candidate
        .port_metadata(id(FIRST))
        .unwrap()
        .effective(candidate.site_metadata());
    assert_eq!(effective.callsign, "N1PORT");
    assert_eq!(effective.language, "fr-CA");
    assert!(!effective.enabled);
    let staged = candidate.staged(first(), ResourceKind::Echolink).unwrap();
    assert_eq!(staged.fields["proxy"]["password"], "secret-value-marker");
    assert!(staged.fields["still-opaque"]["enabled"].is_number());
    assert_debug_redacted(format!("{staged:?}"));
    assert_debug_redacted(format!("{candidate:?}"));
}

fn assert_redacted(diagnostic: &(impl fmt::Debug + fmt::Display)) {
    assert_debug_redacted(format!("{diagnostic:?}"));
    assert_debug_redacted(diagnostic.to_string());
}

fn assert_debug_redacted(diagnostic: String) {
    for supplied in [
        "secret-value-marker",
        "secret-key-marker",
        FIRST_KEY,
        SITE,
        FIRST,
    ] {
        assert!(!diagnostic.contains(supplied), "{diagnostic}");
    }
}
