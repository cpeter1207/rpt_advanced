//! Attribute effective public leaves to the declaration admitted by their profile.
use super::*;
use rpt_advanced_core::config::resources::{
    candidate::ResourceRegistry,
    profiles::radio::{ResolvedRadioProfiles, SignalSource},
};
pub(in crate::management) enum Origin {
    BuiltIn,
    Resource(Binding),
    Derived(Vec<Binding>),
}
impl From<Option<Binding>> for Origin {
    fn from(source: Option<Binding>) -> Self {
        source.map_or(Self::BuiltIn, Self::Resource)
    }
}
pub(super) type Origins = BTreeMap<String, Origin>;

fn visit<'a>(
    value: &'a Value,
    path: &mut Vec<&'a str>,
    visit_leaf: &mut impl FnMut(&[&str], &Value),
) {
    if let Value::Object(map) = value {
        for (key, child) in map {
            path.push(key);
            visit(child, path, visit_leaf);
            path.pop();
        }
    } else {
        visit_leaf(path, value);
    }
}
fn visit_fields(fields: &Fields, mut visit_leaf: impl FnMut(&str, &[&str], &Value)) {
    let mut path = Vec::new();
    for (head, value) in fields {
        path.push(head.as_str());
        visit(value, &mut path, &mut |path, value| {
            visit_leaf(head, path, value)
        });
        path.pop();
    }
}

fn pointer(path: &[&str]) -> String {
    path.iter()
        .map(|s| format!("/{}", s.replace('~', "~0").replace('/', "~1")))
        .collect()
}
pub(super) fn selected(fields: &Fields, source: impl Fn(&[&str]) -> Option<Binding>) -> Origins {
    let mut out = Origins::new();
    visit_fields(fields, |_, path, _| {
        out.insert(pointer(path), source(path).into());
    });
    out
}
fn accepted(authored: &Value, effective: &Value) -> bool {
    match (authored, effective) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| accepted(a, b))
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() || b.is_f64() => {
            a == b
                || (0..=18)
                    .find_map(|places| {
                        let scale = rpt_advanced_core::command_language::scaled;
                        Some(scale(a.as_str(), places)? == scale(b.as_str(), places)?)
                    })
                    .unwrap_or_else(|| a.as_f64().is_some() && a.as_f64() == b.as_f64())
        }
        _ => authored == effective,
    }
}
impl Projections {
    pub(super) fn add_sources(
        &mut self,
        registry: &ResourceRegistry,
        radio: &ResolvedRadioProfiles,
    ) {
        let site = Scope::Site(registry.site_id());
        for ((scope, id), (binding, value)) in &self.effective {
            let key = (*scope, binding.kind, binding.kind.is_named().then_some(*id));
            let sources = self.sources.entry(key).or_default();
            let name = registry
                .members()
                .iter()
                .find_map(|(b, n)| (b.id == *id).then_some(n));
            let layers = [
                Some(*binding),
                (*scope != site && binding.scope != site)
                    .then(|| {
                        if let Some(name) = name {
                            registry.named_binding(site, binding.kind, name)
                        } else {
                            registry.binding(site, binding.kind)
                        }
                    })
                    .flatten(),
            ];
            fallbacks(sources, value, binding.kind, layers, &self.local);
        }
        for (&(scope, kind), value) in &self.fixed_effective {
            let sources = self.sources.entry((scope, kind, None)).or_default();
            let layers = [
                registry.binding(scope, kind),
                (scope != site)
                    .then(|| registry.binding(site, kind))
                    .flatten(),
            ];
            fallbacks(sources, value, kind, layers, &self.local);
        }
        let scopes =
            std::iter::once(site).chain(registry.port_keys().map(|(_, id)| Scope::Port(id)));
        for scope in scopes {
            self.physical_sources(scope, registry, radio);
        }
    }

    fn physical_sources(
        &mut self,
        scope: Scope,
        registry: &ResourceRegistry,
        radio: &ResolvedRadioProfiles,
    ) {
        // A pin array can be selected explicitly or derived from the connector role map.
        for (kind, prefix, direction, role) in [
            (Kind::RxSignaling, "/squelch", "inputs", "cor"),
            (Kind::RxSignaling, "/ctcss", "inputs", "ctcss"),
            (Kind::TxSignaling, "/ptt", "outputs", "ptt"),
        ] {
            let fields = &self.fixed_effective[&(scope, kind)];
            if fields
                .pointer(&format!("{prefix}/source"))
                .and_then(Value::as_str)
                != Some("parallel")
            {
                continue;
            }
            let path = format!("{prefix}/pin");
            let Some(pins) = fields.pointer(&path).and_then(Value::as_array) else {
                continue;
            };
            let pin_origin = self.sources[&(scope, kind, None)].get(&path);
            let explicit = match pin_origin {
                Some(Origin::Resource(b)) => Some(*b),
                _ => None,
            };
            let interface = (scope, Kind::Interface, None);
            let mut derived = Vec::new();
            for pin in pins.iter().filter_map(Value::as_u64) {
                let connector = format!("/parallel/{direction}/{pin}");
                if self.fixed_effective[&(scope, Kind::Interface)]
                    .pointer(&connector)
                    .and_then(Value::as_str)
                    != Some(role)
                {
                    continue;
                }
                if let Some(Origin::Resource(b)) = self.sources[&interface].get(&connector) {
                    if !derived.contains(b) {
                        derived.push(*b);
                    }
                } else if let Some(binding) = explicit {
                    self.sources
                        .get_mut(&interface)
                        .expect("interface sources")
                        .insert(connector, Origin::Derived(vec![binding]));
                }
            }
            if let (Scope::Port(_), Some(pin_owner)) = (scope, explicit) {
                let iface = &self.fixed_effective[&(scope, Kind::Interface)];
                let roles = iface["parallel"][direction]
                    .as_object()
                    .into_iter()
                    .flatten();
                for (pin, current) in roles {
                    if current != "" {
                        continue;
                    }
                    let candidates = [
                        registry.binding(scope, Kind::Interface),
                        registry.binding(Scope::Site(registry.site_id()), Kind::Interface),
                    ];
                    let authored = candidates.into_iter().flatten().find_map(|b| {
                        let v = self
                            .local
                            .get(&b.id)?
                            .get("parallel")?
                            .get(direction)?
                            .get(pin)?
                            .as_str()?;
                        Some((b, v))
                    });
                    if let Some((declaration, prior)) = authored
                        && prior == role
                    {
                        self.sources
                            .get_mut(&interface)
                            .expect("interface sources")
                            .insert(
                                format!("/parallel/{direction}/{pin}"),
                                Origin::Derived(vec![declaration, pin_owner]),
                            );
                    }
                }
            }
            if explicit.is_none() && !derived.is_empty() {
                self.sources
                    .get_mut(&(scope, kind, None))
                    .expect("signal sources")
                    .insert(path, Origin::Derived(derived));
            }
        }
        if let Scope::Port(port) = scope {
            let tx = (scope, Kind::TxSignaling, None);
            let iface = (scope, Kind::Interface, None);
            let signals = &radio.port(port).expect("resolved port").signals.tx;
            let (ctcss, dcs) = (&signals.ctcss, &signals.dcs);
            for (encoder, enabled, source, output) in [
                ("ctcss", ctcss.enabled, ctcss.source, &ctcss.output),
                ("dcs", dcs.enabled, dcs.source, &dcs.output),
            ] {
                let (true, SignalSource::External, Some(output)) = (enabled, source, output) else {
                    continue;
                };
                let base = match output.source {
                    SignalSource::Parallel => "/parallel/outputs",
                    SignalSource::SoundChipGpio => "/gpio/pins",
                    _ => continue,
                };
                let mut authors = Vec::new();
                for field in [
                    "enabled",
                    "source",
                    "output/source",
                    "output/pin",
                    "output/inverted",
                ] {
                    if let Some(Origin::Resource(b)) =
                        self.sources[&tx].get(&format!("/{encoder}/{field}"))
                        && !authors.contains(b)
                    {
                        authors.push(*b);
                    }
                }
                // The external source itself is authored; it cannot be a built-in default.
                self.sources
                    .get_mut(&iface)
                    .expect("interface sources")
                    .extend(
                        output
                            .pins
                            .first()
                            .map(|pin| (format!("{base}/{pin}"), Origin::Derived(authors))),
                    );
            }
        }
        let key = (scope, Kind::RxSignaling, None);
        let ctcss = &self.fixed_effective[&(scope, Kind::RxSignaling)]["ctcss"];
        // An enabled DSP decoder uses its operating frequency when no tone list was selected.
        if ctcss["enabled"] == true
            && ctcss["source"] == "dsp"
            && let Some(Origin::Resource(b)) = self.sources[&key].get("/ctcss/frequency_hz")
            && matches!(
                self.sources[&key].get("/ctcss/tones_hz"),
                Some(Origin::BuiltIn)
            )
        {
            let binding = *b;
            self.sources
                .get_mut(&key)
                .expect("RX sources")
                .insert("/ctcss/tones_hz".into(), Origin::Derived(vec![binding]));
        }
    }
}
fn fallbacks(
    sources: &mut Origins,
    effective: &Value,
    kind: Kind,
    layers: [Option<Binding>; 2],
    locals: &BTreeMap<Id, Fields>,
) {
    let fields = effective
        .as_object()
        .expect("effective configuration fields");
    visit_fields(fields, |head, path, v| {
        let entry = sources.entry(pointer(path));
        entry.or_insert_with(|| {
            layers
                .iter()
                .flatten()
                .find(|binding| {
                    let from = locals
                        .get(&binding.id)
                        .and_then(|m| m.get(head))
                        .and_then(|val| path[1..].iter().try_fold(val, |cur, part| cur.get(*part)));
                    // Memories selects the whole authored list before rendering its rows.
                    from.is_some_and(|a| kind == Kind::Memories || accepted(a, v))
                })
                .copied()
                .into()
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::station::{LOCAL, SITE, prepare};

    #[test]
    fn escaped_scan_names_keep_whole_array_and_nearest_scalar_origins() {
        let id = |number: u8| {
            format!("00000000-0000-4000-8000-{number:012}")
                .parse::<Id>()
                .unwrap()
        };
        let binding = |id, scope| Binding {
            id,
            scope,
            kind: Kind::ScanLists,
        };
        let site = binding(id(1), Scope::Site(id(2)));
        let port = binding(id(3), Scope::Port(id(4)));
        let name = "scan~name/one";
        let effective = json!({(name):{"selector":7,"members":[1,2],"timing":{"dwell_ms":100}}});
        let members = "/scan~0name~1one/members";
        let dwell = "/scan~0name~1one/timing/dwell_ms";
        let authored_by = |origins: &Origins, path: &str, binding| matches!(origins.get(path), Some(Origin::Resource(owner)) if *owner == binding);
        let chosen = selected(effective.as_object().unwrap(), |path| {
            (path == [name, "members"]).then_some(site)
        });
        assert!(authored_by(&chosen, members, site));
        assert!(!chosen.contains_key("/scan~0name~1one/members/0"));
        assert!(matches!(chosen.get(dwell), Some(Origin::BuiltIn)));

        let local = |members| {
            json!({(name):{"selector":7,"members":members}})
                .as_object()
                .unwrap()
                .clone()
        };
        let locals = BTreeMap::from([(site.id, local([1, 2])), (port.id, local([2, 1]))]);
        let mut inherited = Origins::new();
        fallbacks(
            &mut inherited,
            &effective,
            port.kind,
            [Some(port), Some(site)],
            &locals,
        );
        assert!(authored_by(&inherited, "/scan~0name~1one/selector", port));
        assert!(authored_by(&inherited, members, site));
        assert!(matches!(inherited.get(dwell), Some(Origin::BuiltIn)));
    }

    #[test]
    fn numeric_sources_match_equivalent_json_without_reordering_array_values() {
        for (authored, effective, matches) in [
            ("[0.00000000000000000001,145.0]", "[1e-20,145]", true),
            ("[1e-20,145]", "[2e-20,145]", false),
            ("[1e-20,145]", "[145,1e-20]", false),
            ("[1e-20]", "[1e-20,145]", false),
            ("1e400", "1.5", false),
            ("1e-400", "0.0", true),
            ("0.0", "1e-400", true),
        ] {
            let local = serde_json::from_str(authored).unwrap();
            let resolved = serde_json::from_str(effective).unwrap();
            assert_eq!(
                accepted(&local, &resolved),
                matches,
                "{authored} vs {effective}"
            );
        }
    }

    #[test]
    fn radio_sources_explain_wiring_and_implicit_decoder_tones() {
        let station = &[(LOCAL, "1000", json!({}))];
        let prepared = prepare(
            station,
            &[
                (
                    SITE,
                    Kind::Interface,
                    "",
                    json!({
                        "parallel":{"device":"/dev/parport0","inputs":{"10":"cor"}}
                    }),
                ),
                (
                    LOCAL,
                    Kind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (
                    LOCAL,
                    Kind::RxSignaling,
                    "",
                    json!({
                        "squelch":{"enabled":true,"source":"parallel","pin":[12]},
                        "ctcss":{"enabled":true,"source":"dsp","frequency_hz":123.0}
                    }),
                ),
                (
                    LOCAL,
                    Kind::TxSignaling,
                    "",
                    json!({
                        "ctcss":{"enabled":true,"source":"external","output":{"source":"parallel","pin":[3]}}
                    }),
                ),
            ],
        );
        let site = Scope::Site(SITE.parse().unwrap());
        let port = Scope::Port(LOCAL.parse().unwrap());
        let registry = &prepared.runtime().registry;
        let site_interface = registry.binding(site, Kind::Interface).unwrap();
        let receiver = registry.binding(port, Kind::RxSignaling).unwrap();
        let transmitter = registry.binding(port, Kind::TxSignaling).unwrap();
        let interface = &prepared.public.sources[&(port, Kind::Interface, None)];
        for (field, expected) in [
            ("/parallel/inputs/10", &[site_interface, receiver][..]),
            ("/parallel/inputs/12", &[receiver][..]),
            ("/parallel/outputs/3", &[transmitter][..]),
        ] {
            assert!(
                matches!(interface.get(field), Some(Origin::Derived(owners)) if owners == expected),
                "{field}"
            );
        }
        let rx = &prepared.public.sources[&(port, Kind::RxSignaling, None)];
        assert!(
            matches!(rx.get("/ctcss/tones_hz"), Some(Origin::Derived(owners)) if owners == &[receiver])
        );
        let signaling = &prepared.public.fixed_effective[&(port, Kind::RxSignaling)];
        assert_eq!(signaling["ctcss"]["tones_hz"], json!([123]));
    }

    #[test]
    fn default_dsp_decoder_frequency_does_not_claim_a_tone_list_author() {
        let port = Scope::Port(LOCAL.parse().unwrap());
        let prepared = prepare(
            &[(LOCAL, "1000", json!({}))],
            &[(
                LOCAL,
                Kind::RxSignaling,
                "",
                json!({"ctcss":{"enabled":true,"source":"dsp"}}),
            )],
        );
        let origins = &prepared.public.sources[&(port, Kind::RxSignaling, None)];
        assert!(matches!(
            origins.get("/ctcss/frequency_hz"),
            Some(Origin::BuiltIn)
        ));
        assert!(matches!(
            origins.get("/ctcss/tones_hz"),
            Some(Origin::BuiltIn)
        ));
    }

    #[test]
    fn parallel_ptt_credits_inherited_wiring_and_a_port_override() {
        let station = &[(LOCAL, "1000", json!({}))];
        let site = Scope::Site(SITE.parse().unwrap());
        let port = Scope::Port(LOCAL.parse().unwrap());
        for override_pin in [false, true] {
            let mut resources = vec![
                (
                    SITE,
                    Kind::Interface,
                    "",
                    json!({"parallel":{"device":"/dev/parport0","outputs":{"2":"ptt"}}}),
                ),
                (
                    LOCAL,
                    Kind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (
                    SITE,
                    Kind::TxSignaling,
                    "",
                    json!({"ptt":{"source":"parallel"}}),
                ),
            ];
            if override_pin {
                resources.push((LOCAL, Kind::TxSignaling, "", json!({"ptt":{"pin":[4]}})));
            }
            let prepared = prepare(station, &resources);
            let registry = &prepared.runtime().registry;
            let site_interface = registry.binding(site, Kind::Interface).unwrap();
            let tx_pin = if override_pin { 4 } else { 2 };
            let wiring = &prepared.public.fixed_effective[&(port, Kind::Interface)];
            let ptt = &prepared.public.fixed_effective[&(port, Kind::TxSignaling)]["ptt"];
            let interface_sources = &prepared.public.sources[&(port, Kind::Interface, None)];
            let tx_sources = &prepared.public.sources[&(port, Kind::TxSignaling, None)];

            assert_eq!(ptt["source"], "parallel");
            assert_eq!(ptt["pin"], json!([tx_pin]));
            if override_pin {
                let port_tx = registry.binding(port, Kind::TxSignaling).unwrap();
                assert_eq!(wiring["parallel"]["outputs"]["2"], "");
                assert_eq!(wiring["parallel"]["outputs"]["4"], "ptt");
                assert!(matches!(
                    interface_sources.get("/parallel/outputs/2"),
                    Some(Origin::Derived(owners)) if owners == &[site_interface, port_tx]
                ));
                assert!(matches!(
                    interface_sources.get("/parallel/outputs/4"),
                    Some(Origin::Derived(owners)) if owners == &[port_tx]
                ));
                assert!(matches!(
                    tx_sources.get("/ptt/pin"),
                    Some(Origin::Resource(owner)) if *owner == port_tx
                ));
            } else {
                assert_eq!(wiring["parallel"]["outputs"]["2"], "ptt");
                assert!(matches!(
                    tx_sources.get("/ptt/pin"),
                    Some(Origin::Derived(owners)) if owners == &[site_interface]
                ));
            }
        }
    }

    #[test]
    fn inherited_encoder_pins_credit_both_declarations_once() {
        let station = &[(LOCAL, "1000", json!({}))];
        let site = Scope::Site(SITE.parse().unwrap());
        let port = Scope::Port(LOCAL.parse().unwrap());
        for (encoder, source, pin, connector) in [
            ("ctcss", "parallel", 3, "/parallel/outputs/3"),
            ("dcs", "radio_interface_gpio", 8, "/gpio/pins/8"),
        ] {
            let prepared = prepare(
                station,
                &[
                    (
                        LOCAL,
                        Kind::Interface,
                        "",
                        json!({
                            "audio":{"device_identifier":"usb"},
                            "gpio":{"wiring_profile":"dudeusb"}
                        }),
                    ),
                    (
                        SITE,
                        Kind::TxSignaling,
                        "",
                        json!({
                            (encoder):{
                                "enabled":true,
                                "source":"external",
                                "output":{"source":source,"pin":[pin]}
                            }
                        }),
                    ),
                    (
                        LOCAL,
                        Kind::TxSignaling,
                        "",
                        json!({(encoder):{"output":{"inverted":true}}}),
                    ),
                ],
            );
            let registry = &prepared.runtime().registry;
            let inherited = registry.binding(site, Kind::TxSignaling).unwrap();
            let local = registry.binding(port, Kind::TxSignaling).unwrap();
            let tx = &prepared.public.fixed_effective[&(port, Kind::TxSignaling)][encoder];
            assert_eq!(tx["enabled"], true);
            assert_eq!(tx["source"], "external");
            assert_eq!(tx["output"]["pin"], json!([pin]));
            assert_eq!(tx["output"]["inverted"], true);
            let interface = &prepared.public.fixed_effective[&(port, Kind::Interface)];
            assert_eq!(interface.pointer(connector), Some(&json!("out1")));
            let sources = &prepared.public.sources[&(port, Kind::Interface, None)];
            assert!(
                matches!(sources.get(connector), Some(Origin::Derived(owners)) if owners == &[inherited, local]),
                "{encoder} at {connector}"
            );
        }
    }
}
