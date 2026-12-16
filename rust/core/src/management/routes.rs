//! Resolve typed public routes against the station's own registered resources.
use crate::config::resources::candidate::{
    ResourceId, ResourceKind as Kind, ResourceRegistry, ResourceScope,
};
pub use rptadv_controller_routes::routes::*;
use std::collections::{BTreeMap, BTreeSet};

/// Check a parsed path against one selected station generation.
pub trait Presence {
    /// Verify the complete owner chain before resolving or exposing state.
    fn present(self, route: &Route, registry: &ResourceRegistry) -> bool;
}

impl Presence for Parameters<'_> {
    /// Verify the complete owner chain before resolving or exposing state.
    fn present(self, route: &Route, registry: &ResourceRegistry) -> bool {
        let scope = match self.port {
            Some(id) => {
                let scope = ResourceScope::Port(id);
                if registry.binding(scope, Kind::Metadata).is_none() {
                    return false;
                }
                scope
            }
            None => ResourceScope::Site(registry.site_id()),
        };
        let Some(member) = self.member else {
            return !matches!(
                route.target,
                Target::Section(Kind::EcholinkProxy) | Target::Credentials(Kind::EcholinkProxy)
            ) || registry.binding(scope, Kind::Echolink).is_some();
        };
        let kind = match route.target {
            Target::Member(kind) => kind,
            Target::Section(Kind::EcholinkProxy) | Target::Credentials(Kind::EcholinkProxy) => {
                Kind::Echolink
            }
            Target::Credentials(kind) => kind,
            _ => return false,
        };
        if inherits_members(route.view, kind) && kind.is_named() {
            members(registry, scope, kind, route.view).contains(&member)
        } else {
            registry
                .by_id(member)
                .is_some_and(|binding| binding.scope == scope && binding.kind == kind)
        }
    }
}

fn inherits_members(view: Option<View>, kind: Kind) -> bool {
    view == Some(View::Effective)
        || (view == Some(View::Status)
            && matches!(
                kind,
                Kind::Event | Kind::Sensor | Kind::Input | Kind::Alarm | Kind::Output | Kind::Fan
            ))
}

/// Return a complete ordered inventory. A port's effective named collection exposes
/// each inherited declaration until the same local key shadows it.
pub fn members(
    registry: &ResourceRegistry,
    scope: ResourceScope,
    kind: Kind,
    view: Option<View>,
) -> Vec<ResourceId> {
    if kind == Kind::Metadata {
        return registry.port_keys().map(|(_, id)| id).collect();
    }
    if !kind.is_named() {
        return registry
            .binding(scope, kind)
            .map(|b| b.id)
            .into_iter()
            .collect();
    }
    let local = registry
        .members()
        .iter()
        .filter(|(b, _)| b.kind == kind && b.scope == scope);
    if !inherits_members(view, kind) || matches!(scope, ResourceScope::Site(_)) {
        return local.map(|(b, _)| b.id).collect();
    }
    let replacements: BTreeMap<_, _> = local.clone().map(|(b, k)| (k, b.id)).collect();
    let mut inherited = BTreeSet::new();
    let mut ids = Vec::new();
    for (binding, key) in registry
        .members()
        .iter()
        .filter(|(b, _)| b.kind == kind && matches!(b.scope, ResourceScope::Site(_)))
    {
        inherited.insert(key);
        ids.push(replacements.get(key).copied().unwrap_or(binding.id));
    }
    ids.extend(
        local
            .filter(|(_, k)| !inherited.contains(k))
            .map(|(b, _)| b.id),
    );
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::resources::{PortKey, candidate::ResourceBinding};
    fn id(n: u8) -> ResourceId {
        format!("00000000-0000-4000-8000-{n:012x}").parse().unwrap()
    }

    #[test]
    fn scoped_members_keep_inherited_order_and_reject_shadowed_ids() {
        let site = id(1);
        let port = id(2);
        let site_scope = ResourceScope::Site(site);
        let port_scope = ResourceScope::Port(port);
        let kind = Kind::Input;
        let input = |scope, sequence, name| {
            (
                ResourceBinding {
                    id: id(sequence),
                    scope,
                    kind,
                },
                PortKey::new(name),
            )
        };
        let registry = ResourceRegistry::with_members(
            site,
            &[(port, PortKey::new("local"))],
            &[],
            &[
                input(site_scope, 10, "shared"),
                input(site_scope, 11, "site-only"),
                input(port_scope, 12, "shared"),
                input(port_scope, 13, "port-only"),
                (
                    ResourceBinding {
                        id: id(14),
                        scope: site_scope,
                        kind: Kind::Mailbox,
                    },
                    PortKey::new("100"),
                ),
                (
                    ResourceBinding {
                        id: id(15),
                        scope: port_scope,
                        kind: Kind::Mailbox,
                    },
                    PortKey::new("200"),
                ),
            ],
        )
        .unwrap();
        assert_eq!(
            members(&registry, site_scope, kind, Some(View::Effective)),
            [id(10), id(11)]
        );
        assert_eq!(
            members(&registry, port_scope, Kind::Mailbox, Some(View::Status)),
            [id(15)]
        );
        let routes = inventory();
        for (view, segment) in [
            (View::Configuration, "configuration"),
            (View::Effective, "effective"),
            (View::Status, "status"),
        ] {
            let inherited = view != View::Configuration;
            let expected = if inherited {
                vec![id(12), id(11), id(13)]
            } else {
                vec![id(12), id(13)]
            };
            assert_eq!(members(&registry, port_scope, kind, Some(view)), expected);
            let route = &routes[&format!("/{segment}/ports/{{port}}/inputs/{{member}}/")];
            for (sequence, visible) in [(10, false), (11, inherited), (12, true), (13, true)] {
                let params = Parameters {
                    port: Some(port),
                    member: Some(id(sequence)),
                    ..Default::default()
                };
                assert_eq!(params.present(route, &registry), visible);
                let foreign = Parameters {
                    port: Some(id(3)),
                    ..params
                };
                assert!(!foreign.present(route, &registry));
            }
        }
    }

    #[test]
    fn canonical_routes_enforce_the_complete_registered_owner_chain() {
        let site = id(1);
        let port = id(2);
        let other = id(3);
        let echo = id(10);
        let phone = id(11);
        let child = id(12);
        let registry = ResourceRegistry::new(
            site,
            &[
                (port, PortKey::new("../private/owner")),
                (other, PortKey::new("Other")),
            ],
            &[
                ResourceBinding {
                    id: echo,
                    scope: ResourceScope::Port(port),
                    kind: Kind::Echolink,
                },
                ResourceBinding {
                    id: phone,
                    scope: ResourceScope::Port(port),
                    kind: Kind::PhonePatch,
                },
                ResourceBinding {
                    id: child,
                    scope: ResourceScope::Port(port),
                    kind: Kind::EcholinkProxy,
                },
            ],
        )
        .unwrap();
        let routes = inventory();
        let config = "/configuration/ports/{port}/";
        let default_proxy = &routes["/configuration/site/protocol-defaults/echolink/proxy/"];
        let site_registry = ResourceRegistry::new(
            site,
            &[],
            &[ResourceBinding {
                id: id(17),
                scope: ResourceScope::Site(site),
                kind: Kind::Echolink,
            }],
        )
        .unwrap();
        assert!(!Parameters::default().present(default_proxy, &registry));
        assert!(Parameters::default().present(default_proxy, &site_registry));
        assert_eq!(
            members(
                &registry,
                ResourceScope::Site(site),
                Kind::Metadata,
                Some(View::Status)
            ),
            [port, other]
        );
        assert_eq!(
            members(
                &registry,
                ResourceScope::Port(port),
                Kind::Echolink,
                Some(View::Effective)
            ),
            [echo]
        );
        let account = Parameters {
            port: Some(port),
            member: Some(phone),
            ..Default::default()
        };
        assert!(account.present(
            &routes[&format!("{config}protocols/phone-patch/{{member}}/credentials/")],
            &registry
        ));
        assert!(account.present(
            &routes["/effective/ports/{port}/protocols/phone-patch/{member}/"],
            &registry
        ));
        assert!(!account.present(&routes[config], &registry));
        let route = &routes["/configuration/ports/{port}/protocols/echolink/{member}/proxy/"];
        assert_eq!(route.methods, &["GET", "PUT", "PATCH"]);
        for (owner, member, exists) in [
            (port, echo, true),
            (port, phone, false),
            (other, echo, false),
            (port, child, false),
        ] {
            let path = format!("/configuration/ports/{owner}/protocols/echolink/{member}/proxy/");
            assert_eq!(
                route.match_path(&path).unwrap().present(route, &registry),
                exists
            );
        }
        let noncanonical = format!(
            "/configuration/ports/{port}/protocols/echolink/{}/proxy/",
            echo.to_string().to_uppercase()
        );
        assert!(route.match_path(&noncanonical).is_none());
        assert!(route.match_path(&route.path).is_none());
        for k in ["allstarlink", "echolink", "phone-patch"] {
            let path = format!("/configuration/ports/{{port}}/protocols/{k}/");
            assert!(routes[&path].methods.contains(&"POST"));
            let p = Parameters {
                port: Some(other),
                ..Default::default()
            };
            assert!(p.present(&routes[&path], &registry));
        }
        assert!(
            !routes
                .keys()
                .any(|k| k.contains("protocols/echolink-proxy"))
        );
    }
}
