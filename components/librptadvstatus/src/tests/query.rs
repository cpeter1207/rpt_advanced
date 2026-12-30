use super::*;
const PORT: &str = "361c602c-7664-4600-990d-6bd6cae4b32c";

#[test]
fn status_selection_is_shared_and_canonical() {
    let defaults = Query::parse(None, false).unwrap();
    assert!(defaults.selection.site);
    assert!(!defaults.selection.topics.contains(&Topic::Meters));
    let query = format!("port={PORT}&port={PORT}&topics=meters,radio");
    let rest = Query::parse(Some(&query), false).unwrap();
    let stream = Query::parse(Some(&format!("{query}&meter_hz=5")), true).unwrap();
    assert_eq!(rest.selection, stream.selection);
    assert_eq!(stream.meter_hz, Some(5));
    assert!(!rest.selection.site);
    assert_eq!(rest.selection.ports.len(), 1);
    assert_eq!(
        Query::parse(Some(&rest.selection.query()), false)
            .unwrap()
            .selection,
        rest.selection
    );
    assert_eq!(
        Query::parse(Some("topics=meters"), true).unwrap().meter_hz,
        Some(15)
    );
}

#[test]
fn status_queries_enforce_canonical_paging_and_meter_selection() {
    assert!(matches!(
        Query::parse(Some("topics=meters&meter_hz=05"), true),
        Err(Fault::Malformed)
    ));

    let cursor = format!("cursor={PORT}");
    assert!(matches!(
        Query::parse(Some(&cursor), false),
        Err(Fault::Malformed)
    ));
    for query in [
        format!("{cursor}&page=0"),
        format!("{cursor}&page=01"),
        format!("{cursor}&page=1&page=2"),
        format!("{cursor}&{cursor}&page=1"),
    ] {
        assert!(matches!(
            Query::parse(Some(&query), false),
            Err(Fault::Malformed)
        ));
    }
    let page = format!("{cursor}&page=1");
    assert_eq!(
        Query::parse(Some(&page), false).unwrap().page,
        Some((PORT.parse().unwrap(), 1))
    );
    // A stream starts from its own cut. A REST continuation cannot seed it.
    for query in [
        "page=1",
        page.as_str(),
        "topics=meters&meter_hz=5&meter_hz=10",
    ] {
        assert!(
            matches!(Query::parse(Some(query), true), Err(Fault::Malformed)),
            "{query}"
        );
    }

    let mut ports = (1..=128)
        .map(|index| format!("port=361c602c-7664-4600-990d-{index:012}"))
        .collect::<Vec<_>>();
    assert_eq!(
        Query::parse(Some(&ports.join("&")), true)
            .unwrap()
            .selection
            .ports
            .len(),
        128
    );
    ports.push(format!("port={PORT}"));
    assert!(matches!(
        Query::parse(Some(&ports.join("&")), true),
        Err(Fault::Malformed)
    ));
}

#[test]
fn unsupported_or_ambiguous_status_queries_are_rejected() {
    for query in [
        "site=false",
        "all_ports=false",
        "all_ports=true&all_ports=true",
        "site=true&site=true",
        "port=x",
        "topics=",
        "topics=cpu",
        "topics=meters&meter_hz=3",
        "unknown=true",
        "page=1",
        "cursor=x",
        "topics=radio&topics=meters",
    ] {
        assert!(Query::parse(Some(query), false).is_err(), "{query}");
    }
    assert!(Query::parse(Some(&format!("port={PORT}&all_ports=true")), false).is_err());
    assert!(Query::parse(Some("topics=meters&meter_hz=03"), true).is_err());
    assert_eq!(
        Query::parse(Some("meter_hz=10"), true).unwrap().meter_hz,
        None
    );
}
