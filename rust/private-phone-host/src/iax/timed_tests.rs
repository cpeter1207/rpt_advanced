//! Read-back records must honor the private adapter's timed polling contract.
use super::*;

#[test]
fn only_a_completed_retirement_can_publish_an_egress_epoch() {
    for (status, epoch, expected) in [
        (0, 9, Ok(9)),
        (0, 0, Err(IaxError::Operation)),
        (1, 9, Err(IaxError::Operation)),
        (-1, 0, Err(IaxError::Operation)),
    ] {
        assert_eq!(completed_egress_epoch(status, epoch), expected);
    }
}

type Record = abi::rptadv_iax2_timed_event_v2;

fn exchange(service: bool, kind: u32, length: usize) -> (Record, Record) {
    let expected = Record {
        prefix: abi::rptadv_iax2_timed_event_v1 {
            struct_size: size_of::<Record>() as u32,
            abi_version: 2,
            host_clock_epoch: 4,
            reference_now_ns: 1_000,
            acknowledged_media_epoch: 11,
            event_kind: 0,
            flags: 0,
            event_length: 0,
            media_epoch: 0,
            source_start: 0,
            born_ns: 0,
        },
        request_flags: if service {
            abi::RPTADV_IAX2_SERVICE_ONLY
        } else {
            0
        },
        reserved: 0,
    };
    let mut response = expected;
    response.prefix.event_kind = kind;
    response.prefix.event_length = length;
    response.prefix.media_epoch = expected.prefix.acknowledged_media_epoch;
    response.prefix.source_start = 960;
    (expected, response)
}

#[test]
fn polls_keep_timed_pcm_and_discontinuities_distinct_from_signaling() {
    let (expected, mut response) = exchange(false, 1, 16);
    response.prefix.flags = 1;
    response.prefix.born_ns = 800;
    let audio = decode_source_record(0, &expected, &response, 16, b"").unwrap();
    assert!(matches!(
        audio.kind,
        Kind::Audio {
            count: 16,
            born_ns: 800
        }
    ));
    assert_eq!((audio.media_epoch, audio.source_start), (11, 960));
    assert!(!audio.discontinuity);

    let (expected, response) = exchange(false, 1, 16);
    let unqualified = decode_source_record(0, &expected, &response, 16, b"").unwrap();
    assert!(matches!(unqualified.kind, Kind::Gap(16)));
    assert_eq!(
        (unqualified.media_epoch, unqualified.source_start),
        (11, 960)
    );
    assert!(!unqualified.discontinuity);

    let (expected, response) = exchange(false, 7, 24);
    let gap = decode_source_record(0, &expected, &response, 16, b"").unwrap();
    assert!(matches!(gap.kind, Kind::Gap(24)));

    let (expected, mut response) = exchange(true, 8, 0);
    response.prefix.flags = 2;
    response.prefix.media_epoch += 1;
    let drained = decode_source_record(0, &expected, &response, 0, b"").unwrap();
    assert!(matches!(drained.kind, Kind::None) && drained.discontinuity);

    let (expected, response) = exchange(false, 4, 1);
    let digit = decode_source_record(0, &expected, &response, 0, b"#").unwrap();
    assert!(matches!(digit.kind, Kind::Digit(b'#')));
    let (expected, response) = exchange(false, 3, 0);
    let hangup = decode_source_record(0, &expected, &response, 0, b"").unwrap();
    assert!(matches!(hangup.kind, Kind::Hangup));

    for (kind, length) in [(2, 2), (5, 0), (6, 0)] {
        let (expected, response) = exchange(false, kind, length);
        let ignored = decode_source_record(0, &expected, &response, 0, b"OK").unwrap();
        assert!(matches!(ignored.kind, Kind::Ignored));
    }
}

#[test]
fn polls_fail_closed_when_the_provider_changes_the_request_or_clock_context() {
    let (expected, response) = exchange(false, 0, 0);
    for status in [1, -1] {
        assert!(matches!(
            decode_source_record(status, &expected, &response, 16, b""),
            Err(IaxError::Operation)
        ));
    }

    let invalid: [fn(&mut Record); 13] = [
        |record| record.request_flags = abi::RPTADV_IAX2_SERVICE_ONLY,
        |record| record.reserved = 1,
        |record| record.prefix.struct_size -= 1,
        |record| record.prefix.abi_version = 1,
        |record| record.prefix.host_clock_epoch += 1,
        |record| record.prefix.reference_now_ns += 1,
        |record| record.prefix.acknowledged_media_epoch -= 1,
        |record| record.prefix.media_epoch = 0,
        |record| record.prefix.flags = 4,
        |record| record.prefix.flags = 1,
        |record| {
            record.prefix.event_kind = 1;
            record.prefix.flags = 1;
            record.prefix.born_ns = 1_001;
        },
        |record| {
            record.prefix.event_kind = 1;
            record.prefix.flags = 2;
        },
        |record| {
            record.prefix.event_kind = 7;
            record.prefix.flags = 2;
        },
    ];
    for mutate in invalid {
        let mut invalid = response;
        mutate(&mut invalid);
        assert!(matches!(
            decode_source_record(0, &expected, &invalid, 16, b""),
            Err(IaxError::Operation)
        ));
    }

    let (expected, response) = exchange(true, 1, 16);
    assert!(matches!(
        decode_source_record(0, &expected, &response, 0, b""),
        Err(IaxError::Operation)
    ));

    for (kind, flags, epoch) in [(8, 2, 11), (0, 0, 12), (0, 0, 10)] {
        let (expected, mut response) = exchange(false, kind, 0);
        response.prefix.flags = flags;
        response.prefix.media_epoch = epoch;
        assert!(matches!(
            decode_source_record(0, &expected, &response, 0, b""),
            Err(IaxError::Operation)
        ));
    }
}

#[test]
fn polls_reject_invalid_lengths_and_source_coordinate_overflow() {
    for (kind, length) in [
        (0, 1),
        (1, 0),
        (1, 17),
        (2, 2),
        (3, 1),
        (4, 0),
        (4, 1),
        (5, 1),
        (6, 1),
        (7, 0),
        (8, 0),
        (8, 1),
    ] {
        let (expected, response) = exchange(false, kind, length);
        assert!(matches!(
            decode_source_record(0, &expected, &response, 16, b"x"),
            Err(IaxError::Operation)
        ));
    }
    if let Some(too_long) = (u32::MAX as usize).checked_add(1) {
        let (expected, response) = exchange(false, 7, too_long);
        assert!(matches!(
            decode_source_record(0, &expected, &response, 16, b""),
            Err(IaxError::Operation)
        ));
    }
    for kind in [1, 7] {
        let (expected, mut response) = exchange(false, kind, 2);
        response.prefix.source_start = u64::MAX;
        assert!(matches!(
            decode_source_record(0, &expected, &response, 16, b""),
            Err(IaxError::Operation)
        ));
    }
}
