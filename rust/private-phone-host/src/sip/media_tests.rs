//! Exercise the wire descriptions accepted before a private SIP media socket opens.
use super::*;

#[test]
fn decoded_rtp_header_and_padding_preserve_the_selected_audio_payload() {
    let mut header = rtp::header::Header {
        version: 2,
        ssrc: 41,
        ..Default::default()
    };
    let audio = [0x80; 160];
    assert_eq!(rtp_payload(&header, Some(41), &audio), Ok(audio.as_slice()));
    assert_eq!(
        rtp_payload(&header, Some(42), &audio),
        Err(MediaError::InvalidPacket)
    );
    header.version = 1;
    assert_eq!(
        rtp_payload(&header, None, &audio),
        Err(MediaError::InvalidPacket)
    );
    header.version = 2;
    header.padding = true;
    let mut padded = [0x80; 164];
    padded[160..].copy_from_slice(&[0, 0, 0, 4]);
    assert_eq!(
        rtp_payload(&header, Some(41), &padded),
        Ok(audio.as_slice())
    );
    for length_field in [&[][..], &[0], &[2]] {
        assert_eq!(
            rtp_payload(&header, Some(41), length_field),
            Err(MediaError::InvalidPacket)
        );
    }
}

fn sdp(media: &str, attributes: &str) -> Vec<u8> {
    format!(
        "v=0\r\no=peer 1 1 IN IP4 127.0.0.1\r\ns=loopback\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\n{media}\r\n{attributes}"
    )
    .into_bytes()
}

#[test]
fn a_mixed_answer_preserves_directional_payloads_and_receive_only_native_digits() {
    let description = sdp(
        "m=audio 9000 RTP/AVP 110 118",
        "a=rtpmap:110 pCmU/8000\r\na=rtpmap:118 telephone-event/16000/1\r\na=fmtp:118 0,1-7,8-15\r\n",
    );
    let answer = MediaDescription::parse_answer(&description).unwrap();
    assert_eq!(answer.remote, "127.0.0.1:9000".parse().unwrap());
    assert_eq!(answer.codec, AudioProfile::Mulaw);
    assert_eq!((answer.receive_payload, answer.send_payload), (0, 110));
    assert_eq!(
        answer.telephone_events,
        [
            None,
            Some(TelephoneEvent {
                receive_payload: 102,
                send_payload: 118,
                clock_rate_hz: 16000,
            })
        ]
    );
    assert_eq!(answer.transmit_event(), None);
    assert_eq!(answer.digit_capabilities(), 512);

    let offer = MediaDescription::parse(&description).unwrap();
    assert_eq!((offer.receive_payload, offer.send_payload), (110, 110));
    assert_eq!(offer.telephone_events, [None, None]);
    assert_eq!(offer.digit_capabilities(), 64);
}

#[test]
fn an_incoming_packet_time_ceiling_selects_a_compatible_codec() {
    for (limit, codec, payload, packet_time) in [
        ("20.5", AudioProfile::Mulaw, 0, 20),
        ("30.0", AudioProfile::Ilbc30, 107, 30),
    ] {
        let offer = sdp(
            "m=audio 9000 RTP/AVP 130 126 107 0 115",
            &format!(
                "a=rtpmap:126 unknown/8000\r\na=rtpmap:107 iLBC/8000/1\r\na=fmtp:107 mode=20; extension=1\r\na=rtpmap:115 telephone-event/8000/1\r\na=fmtp:115 0-15\r\na=ptime:10.00\r\na=maxptime:{limit}\r\n",
            ),
        );
        let accepted = MediaDescription::parse(&offer).unwrap();
        assert_eq!(accepted.codec, codec);
        assert_eq!(accepted.receive_payload, payload);
        assert_eq!(
            accepted.transmit_event(),
            Some(TelephoneEvent::symmetric(115, 8000))
        );
        let reply = accepted.answer("[::1]:9010".parse().unwrap(), 7).unwrap();
        let reply = std::str::from_utf8(&reply).unwrap();
        assert!(reply.contains("c=IN IP6 ::1\r\n"));
        assert!(reply.contains(&format!("m=audio 9010 RTP/AVP {payload} 115\r\n")));
        assert!(reply.contains(&format!("a=ptime:{packet_time}\r\n")));
        assert_eq!(reply.contains("a=fmtp:107 mode=30\r\n"), packet_time == 30);
    }
}

#[test]
fn a_peer_cannot_redefine_an_offered_audio_or_event_payload() {
    for (formats, attributes) in [
        ("0", "a=rtpmap:0 PCMA/8000\r\n"),
        ("0 130", ""),
        ("96 0", "a=rtpmap:96 PCMU/8000\r\n"),
        ("101 0", "a=rtpmap:101 telephone-event/16000\r\n"),
        (
            "110 111 0",
            "a=rtpmap:110 telephone-event/8000\r\na=rtpmap:111 telephone-event/8000\r\n",
        ),
        (
            "0 110",
            "a=rtpmap:110 telephone-event/8000\r\na=fmtp:110 0-14\r\n",
        ),
    ] {
        let description = sdp(&format!("m=audio 9000 RTP/AVP {formats}"), attributes);
        assert_eq!(
            MediaDescription::parse_answer(&description),
            Err(MediaError::UnsupportedDescription),
            "{formats} {attributes}"
        );
    }
}

#[test]
fn an_incoming_partial_keypad_falls_back_to_audio_digits() {
    for range in ["0-14", "15-0", "0-9,A-D"] {
        let description = sdp(
            "m=audio 9000 RTP/AVP 0 110",
            &format!("a=rtpmap:110 telephone-event/8000\r\na=fmtp:110 {range}\r\n"),
        );
        let accepted = MediaDescription::parse(&description).unwrap();
        assert_eq!(accepted.telephone_events, [None, None], "{range}");
        assert_eq!(accepted.digit_capabilities(), 64);
    }
}

#[test]
fn a_private_dialog_refuses_unsupported_media_and_invalid_packet_time() {
    for (media, attributes) in [
        ("m=audio 9000 RTP/SAVP 0", ""),
        ("m=audio 9000/2 RTP/AVP 0", ""),
        ("m=audio 9000 RTP/AVP 0", "k=prompt\r\n"),
        ("m=audio 9000 RTP/AVP 0", "a=ice-ufrag:synthetic\r\n"),
        ("m=audio 9000 RTP/AVP 0", "a=sendonly\r\n"),
        ("m=audio 9000 RTP/AVP 0", "a=maxptime:19.999\r\n"),
        ("m=audio 9000 RTP/AVP 0", "a=maxptime:30.bad\r\n"),
        ("m=audio 9000 RTP/AVP 0", "a=ptime:0.0\r\n"),
    ] {
        assert_eq!(
            MediaDescription::parse(&sdp(media, attributes)),
            Err(MediaError::UnsupportedDescription),
            "{media} {attributes}"
        );
    }
    let description = String::from_utf8(sdp("m=audio 9000 RTP/AVP 0", "")).unwrap();
    let session_key = description.replacen("t=0 0\r\n", "t=0 0\r\nk=prompt\r\n", 1);
    assert_eq!(
        MediaDescription::parse(session_key.as_bytes()),
        Err(MediaError::UnsupportedDescription)
    );
}

#[test]
fn private_sip_requires_one_audio_stream_with_a_unicast_media_address() {
    let media = "m=audio 9000 RTP/AVP 0";
    let session = |connection: &str, streams: &str| {
        format!(
            "v=0\r\no=peer 1 1 IN IP4 127.0.0.1\r\ns=loopback\r\n{connection}t=0 0\r\n{streams}"
        )
    };
    let local = "c=IN IP4 127.0.0.1\r\n";
    let stream = format!("{media}\r\n");
    let valid = session(local, &stream);
    assert_eq!(
        MediaDescription::parse(valid.as_bytes()).unwrap().remote,
        "127.0.0.1:9000".parse().unwrap()
    );

    for (connection, streams) in [
        (local, String::new()),
        (local, format!("{stream}m=audio 9010 RTP/AVP 0\r\n")),
        (local, "m=video 9000 RTP/AVP 96\r\n".to_owned()),
        ("", stream.clone()),
        ("c=LOCAL IP4 127.0.0.1\r\n", stream.clone()),
        ("c=IN IP4 0.0.0.0\r\n", stream.clone()),
        ("c=IN IP4 127.0.0.1/12\r\n", stream.clone()),
        ("c=IN IP4 239.255.0.1/12\r\n", stream.clone()),
        ("c=IN IP6 ff02::1\r\n", stream.clone()),
        ("c=IN IP6 127.0.0.1\r\n", stream),
    ] {
        let description = session(connection, &streams);
        assert_eq!(
            MediaDescription::parse(description.as_bytes()),
            Err(MediaError::UnsupportedDescription),
            "{connection:?} {streams:?}"
        );
    }
}

#[test]
fn sip_description_size_limit_counts_the_complete_session() {
    let media = "m=audio 9000 RTP/AVP 0";
    let envelope = sdp(media, "a=x-note:\r\n").len();
    for bytes in [16_383, 16_384, 16_385] {
        let note = "x".repeat(bytes - envelope);
        let description = sdp(media, &format!("a=x-note:{note}\r\n"));
        assert_eq!(description.len(), bytes);
        assert_eq!(
            MediaDescription::parse(&description).map(|media| media.codec),
            if bytes <= 16_384 {
                Ok(AudioProfile::Mulaw)
            } else {
                Err(MediaError::UnsupportedDescription)
            }
        );
    }
}

#[test]
fn repeated_sip_payload_definitions_do_not_select_an_audio_format() {
    let media = "m=audio 9000 RTP/AVP 0 101 102";
    let maps = "a=rtpmap:101 telephone-event/8000\r\na=rtpmap:102 telephone-event/16000\r\n";
    let answer = sdp(media, maps);
    let accepted = MediaDescription::parse_answer(&answer).unwrap();
    assert_eq!(
        accepted.telephone_events,
        [
            Some(TelephoneEvent::symmetric(101, 8000)),
            Some(TelephoneEvent::symmetric(102, 16000)),
        ]
    );

    for extra in [
        "a=rtpmap:101 telephone-event/8000\r\n",
        "a=rtpmap:102 telephone-event/8000\r\n",
        "a=rtpmap:0 PCMU/8000\r\na=rtpmap:0 PCMA/8000\r\n",
    ] {
        let duplicated = sdp(media, &format!("{maps}{extra}"));
        assert_eq!(
            MediaDescription::parse_answer(&duplicated),
            Err(MediaError::UnsupportedDescription),
            "{extra}"
        );
    }
}

#[test]
fn media_direction_and_address_override_the_session_defaults() {
    let description = sdp(
        "a=sendonly\r\nm=audio 9000 RTP/AVP 0",
        "c=IN IP6 ::1\r\na=sendrecv\r\na=rtpmap:0 PCMU/8000\r\n",
    );

    let selected = MediaDescription::parse(&description).unwrap();
    assert_eq!(selected.remote, "[::1]:9000".parse().unwrap());
    assert_eq!(selected.codec, AudioProfile::Mulaw);
    assert_eq!((selected.receive_payload, selected.send_payload), (0, 0));
    assert_eq!(
        MediaDescription::offer("0.0.0.0:9000".parse().unwrap(), 7),
        Err(MediaError::UnsupportedDescription)
    );
}

#[test]
fn offers_ignore_unknown_formats_and_keep_the_first_keypad_map_per_clock() {
    let offered = sdp(
        "m=audio 9000 RTP/AVP 0 18 130 110 111",
        "a=rtpmap:110 telephone-event/8000\r\na=rtpmap:111 telephone-event/8000\r\n",
    );
    let selected = MediaDescription::parse(&offered).unwrap();
    assert_eq!(selected.codec, AudioProfile::Mulaw);
    assert_eq!(
        selected.transmit_event(),
        Some(TelephoneEvent::symmetric(110, 8000))
    );
    assert_eq!(
        MediaDescription::parse_answer(&offered),
        Err(MediaError::UnsupportedDescription)
    );
}

#[test]
fn packet_time_and_ilbc_parameters_are_checked_before_admission() {
    for attributes in [
        "a=ptime:.5\r\n",
        "a=ptime:20.\r\n",
        "a=maxptime:9x\r\n",
        "a=fmtp:107 mode=40\r\n",
        "a=fmtp:107 mode=20;mode=30\r\n",
    ] {
        let description = sdp(
            "m=audio 9000 RTP/AVP 107",
            &format!("a=rtpmap:107 iLBC/8000\r\n{attributes}"),
        );
        assert_eq!(
            MediaDescription::parse(&description),
            Err(MediaError::UnsupportedDescription),
            "{attributes}"
        );
    }
    let description = sdp(
        "m=audio 9000 RTP/AVP 107",
        "a=rtpmap:107 iLBC/8000\r\na=maxptime:99999999999999999999999.25\r\n",
    );
    assert_eq!(
        MediaDescription::parse(&description).unwrap().codec,
        AudioProfile::Ilbc30
    );
}

#[test]
fn audio_retry_is_identical_and_source_retirement_keeps_admitted_digits() {
    use std::io::ErrorKind;
    use webrtc_util::marshal::Unmarshal;

    let mut egress = RtpEgress {
        header: rtp::header::Header {
            version: 2,
            sequence_number: u16::MAX,
            ssrc: 77,
            ..Default::default()
        },
        wire: vec![0; 172].into_boxed_slice(),
        pending: None,
        epoch: 1,
        digit: None,
    };
    let audio = TimedAudio {
        payload: &[0xff; 160],
        marker: true,
        timestamp: 1000,
        deadline_ms: 180,
        epoch: 1,
    };
    let mut first_wire = Vec::new();
    assert_eq!(
        egress.send(audio, 100, |wire| {
            first_wire.extend_from_slice(wire);
            Err(ErrorKind::WouldBlock.into())
        }),
        Ok(SendStatus::WouldBlock)
    );
    for changed in [
        TimedAudio {
            payload: &[0x88; 160],
            ..audio
        },
        TimedAudio {
            timestamp: audio.timestamp + 160,
            ..audio
        },
        TimedAudio {
            marker: false,
            ..audio
        },
        TimedAudio {
            deadline_ms: audio.deadline_ms + 1,
            ..audio
        },
    ] {
        assert_eq!(
            egress.send(changed, 101, |_| panic!("changed retry reached socket")),
            Err(MediaError::InvalidPacket)
        );
    }
    let other_payload_type = Packet {
        payload: audio.payload,
        payload_type: 8,
        timestamp: audio.timestamp,
        marker: audio.marker,
        deadline_ms: audio.deadline_ms,
        audio: true,
    };
    assert_eq!(
        egress.packet(other_payload_type, 101, |_| panic!(
            "a different payload format reached the socket"
        )),
        Err(MediaError::InvalidPacket)
    );
    assert_eq!(
        egress.send(audio, 101, |wire| {
            assert_eq!(wire, first_wire.as_slice());
            Ok(wire.len())
        }),
        Ok(SendStatus::Sent)
    );
    let next = TimedAudio {
        timestamp: 1160,
        ..audio
    };
    assert_eq!(
        egress.send(next, 102, |_| Err(ErrorKind::WouldBlock.into())),
        Ok(SendStatus::WouldBlock)
    );
    assert_eq!(egress.begin_digit(b'#', 115, 8000, 103), 0);
    assert_eq!(egress.begin_digit(b'1', 115, 8000, 104), 1);
    egress
        .poll_digit(104, |_| panic!("digit overtook retained audio"))
        .unwrap();
    assert_eq!(egress.retire(), Ok(2));
    assert_eq!(
        egress.send(next, 105, |_| panic!("retired source reached socket")),
        Ok(SendStatus::Expired)
    );
    let mut digit_wire = Vec::new();
    egress
        .poll_digit(105, |wire| {
            digit_wire.extend_from_slice(wire);
            Ok(wire.len())
        })
        .unwrap();
    let mut body = digit_wire.as_slice();
    let header = rtp::header::Header::unmarshal(&mut body).unwrap();
    assert_eq!(header.sequence_number, 0);
    assert_eq!(header.ssrc, 77);
    assert_eq!(header.payload_type, 115);
    assert_eq!(header.timestamp, 824);
    assert!(header.marker);
    assert_eq!(body, &[11, 12, 0, 160]);
}

#[test]
fn completed_keypad_reports_and_expired_audio_release_rtp_egress() {
    use std::io::ErrorKind;
    use webrtc_util::marshal::Unmarshal;

    let mut egress = RtpEgress {
        header: rtp::header::Header {
            version: 2,
            sequence_number: 10,
            ssrc: 77,
            ..Default::default()
        },
        wire: vec![0; 172].into_boxed_slice(),
        pending: None,
        epoch: 1,
        digit: None,
    };
    assert_eq!(egress.begin_digit(b'#', 115, 8_000, 100), 0);
    let mut reports = Vec::new();
    for now in (100..=320).step_by(20) {
        egress
            .poll_digit(now, |wire| {
                let mut payload = wire;
                let header = rtp::header::Header::unmarshal(&mut payload).unwrap();
                reports.push((header, <[u8; 4]>::try_from(payload).unwrap()));
                Ok(wire.len())
            })
            .unwrap();
        egress
            .poll_digit(now + 1, |_| {
                panic!("a keypad report was sent before its turn")
            })
            .unwrap();
    }
    assert_eq!(reports.len(), 12);
    for (index, (header, payload)) in reports.iter().enumerate() {
        assert_eq!(header.payload_type, 115);
        assert_eq!(header.timestamp, 800);
        assert_eq!(header.sequence_number, 10 + index as u16);
        assert_eq!(header.marker, index == 0);
        assert_eq!(payload[0], 11);
        assert_eq!(payload[1], 12 | if index >= 9 { 0x80 } else { 0 });
        assert_eq!(
            u16::from_be_bytes([payload[2], payload[3]]),
            (160 * (index as u16 + 1)).min(1_600)
        );
    }

    egress
        .poll_digit(369, |_| {
            panic!("the final guard must not repeat an end report")
        })
        .unwrap();
    assert_eq!(egress.begin_digit(b'1', 115, 8_000, 369), 1);
    egress
        .poll_digit(370, |_| panic!("releasing a completed digit must not send"))
        .unwrap();
    assert_eq!(egress.begin_digit(b'1', 115, 8_000, 370), 0);
    egress
        .poll_digit(370, |_| Err(ErrorKind::WouldBlock.into()))
        .unwrap();
    assert!(egress.pending.as_ref().is_some_and(|packet| !packet.audio));
    egress
        .poll_digit(820, |_| {
            panic!("a deferred event past its deadline must not send")
        })
        .unwrap();
    assert!(egress.digit.is_none());
    assert!(egress.pending.is_none());

    let late = TimedAudio {
        payload: &[0xff; 160],
        marker: true,
        timestamp: 8_000,
        deadline_ms: 900,
        epoch: 1,
    };
    assert_eq!(
        egress.send(late, 840, |_| Err(ErrorKind::WouldBlock.into())),
        Ok(SendStatus::WouldBlock)
    );
    assert_eq!(
        egress.send(late, 900, |_| panic!("obsolete audio must not reach UDP")),
        Ok(SendStatus::Expired)
    );
    assert!(egress.pending.is_none());
    let fresh = TimedAudio {
        payload: &[0x80; 160],
        timestamp: 8_160,
        deadline_ms: 980,
        epoch: egress.retire().unwrap(),
        ..late
    };
    assert_eq!(
        egress.send(fresh, 910, |wire| {
            let mut payload = wire;
            let header = rtp::header::Header::unmarshal(&mut payload).unwrap();
            assert_eq!(header.sequence_number, 22);
            assert_eq!(header.timestamp, fresh.timestamp);
            assert!(header.marker);
            assert_eq!(payload, fresh.payload);
            Ok(wire.len())
        }),
        Ok(SendStatus::Sent)
    );
}

#[test]
fn failed_audio_and_expired_keypad_events_do_not_poison_the_sender() {
    use std::io::{Error, ErrorKind};

    let mut egress = RtpEgress {
        header: rtp::header::Header {
            version: 2,
            sequence_number: u16::MAX,
            ssrc: 77,
            ..Default::default()
        },
        wire: vec![0; 172].into_boxed_slice(),
        pending: None,
        epoch: 1,
        digit: None,
    };
    for (digit, payload, rate, now) in [
        (b'E', 115, 8_000, 100),
        (b'1', 95, 8_000, 100),
        (b'1', 115, 12_000, 100),
        (b'1', 115, 8_000, u32::MAX),
    ] {
        assert_eq!(egress.begin_digit(digit, payload, rate, now), -1);
        assert!(egress.digit.is_none());
    }
    assert_eq!(egress.begin_digit(b'9', 115, 8_000, 100), 0);
    egress
        .poll_digit(301, |_| panic!("an expired first event cannot reach UDP"))
        .unwrap();
    assert!(egress.digit.is_none());

    let bytes = [0x80; 160];
    let audio = TimedAudio {
        payload: &bytes,
        marker: true,
        timestamp: 8_000,
        deadline_ms: 430,
        epoch: 1,
    };
    let short = TimedAudio {
        payload: &bytes[..159],
        ..audio
    };
    assert_eq!(
        egress.send(short, 320, |_| panic!("a short frame cannot reach UDP")),
        Err(MediaError::InvalidPacket)
    );
    let premature = TimedAudio {
        deadline_ms: 521,
        ..audio
    };
    assert_eq!(
        egress.send(premature, 320, |_| panic!(
            "a deadline outside the send window cannot reach UDP"
        )),
        Err(MediaError::InvalidPacket)
    );
    assert_eq!(
        egress.send(audio, 320, |_| Err(Error::from_raw_os_error(
            libc::ECONNREFUSED
        ))),
        Err(MediaError::Socket(libc::ECONNREFUSED))
    );
    assert!(egress.pending.is_none());
    assert_eq!(egress.header.sequence_number, u16::MAX);
    assert_eq!(
        egress.send(audio, 321, |wire| Ok(wire.len())),
        Ok(SendStatus::Sent)
    );
    assert_eq!(egress.header.sequence_number, 0);

    assert_eq!(egress.begin_digit(b'1', 115, 8_000, 330), 0);
    let audio = TimedAudio {
        timestamp: 16_000,
        deadline_ms: 900,
        ..audio
    };
    assert_eq!(
        egress.send(audio, 779, |_| Err(ErrorKind::WouldBlock.into())),
        Ok(SendStatus::WouldBlock)
    );
    egress
        .poll_digit(780, |_| panic!("the expired keypad event cannot reach UDP"))
        .unwrap();
    assert!(egress.digit.is_none());
    assert!(egress.pending.as_ref().is_some_and(|packet| packet.audio));
    assert_eq!(
        egress.send(audio, 781, |wire| Ok(wire.len())),
        Ok(SendStatus::Sent)
    );

    assert_eq!(egress.begin_digit(b'2', 115, 8_000, 782), 0);
    assert_eq!(
        egress.poll_digit(782, |_| Err(Error::from_raw_os_error(libc::ECONNREFUSED))),
        Err(MediaError::Socket(libc::ECONNREFUSED))
    );
    assert!(egress.pending.is_none());
    assert_eq!(egress.header.sequence_number, 1);
    egress.poll_digit(783, |wire| Ok(wire.len())).unwrap();
    assert_eq!(egress.header.sequence_number, 2);

    egress.epoch = u64::MAX;
    egress.poll_digit(1232, |_| unreachable!()).unwrap();
    assert_eq!(egress.begin_digit(b'1', 115, 8_000, 1233), 0);
    egress
        .poll_digit(1233, |_| Err(ErrorKind::WouldBlock.into()))
        .unwrap();
    assert!(egress.pending.is_some());
    assert_eq!(egress.retire(), Err(MediaError::Retired));
    assert!(egress.digit.is_none() && egress.pending.is_none());
    assert_eq!(egress.begin_digit(b'1', 115, 8_000, 1234), -1);
    egress
        .poll_digit(1234, |_| panic!("a retired keypad event cannot reach UDP"))
        .unwrap();
    assert_eq!(
        egress.send(audio, 1234, |_| panic!("a retired source cannot reach UDP")),
        Ok(SendStatus::Expired)
    );
}

#[tokio::test]
async fn inadmissible_rtp_endpoints_fail_before_starting_media() {
    let local = "127.0.0.1:0".parse().unwrap();
    let peer = std::net::UdpSocket::bind(local).unwrap();
    let peer_address = peer.local_addr().unwrap();
    let description = MediaDescription::parse(&sdp(
        &format!("m=audio {} RTP/AVP 0", peer_address.port()),
        "",
    ))
    .unwrap();
    for address in ["127.0.0.1:0", "0.0.0.0:9000", "224.0.0.1:9000"] {
        let address = address.parse().unwrap();
        let invalid = MediaDescription {
            remote: address,
            ..description.clone()
        };
        assert!(matches!(
            RtpEndpoint::bind(local, invalid, 1, 0).await,
            Err(MediaError::UnsupportedDescription)
        ));
        assert_eq!(
            description.answer(address, 1),
            Err(MediaError::UnsupportedDescription)
        );
    }
    let unusable_send = MediaDescription {
        send_payload: 128,
        ..description.clone()
    };
    let unusable_receive = MediaDescription {
        receive_payload: 128,
        ..description.clone()
    };
    for invalid in [&unusable_send, &unusable_receive] {
        assert!(matches!(
            RtpEndpoint::bind(local, invalid.clone(), 1, 0).await,
            Err(MediaError::UnsupportedDescription)
        ));
    }
    assert!(matches!(
        RtpEndpoint::bind(peer_address, description.clone(), 1, 0).await,
        Err(MediaError::Network)
    ));

    let different_family = MediaDescription {
        remote: "[::1]:9000".parse().unwrap(),
        ..description.clone()
    };
    for answer in [unusable_send, unusable_receive, different_family] {
        let early = RtpEndpoint::bind(local, description.clone(), 1, 0)
            .await
            .unwrap();
        assert!(matches!(
            early.select_answer(answer).await,
            Err(MediaError::UnsupportedDescription)
        ));
    }
}

#[tokio::test]
async fn rtp_keypad_maps_are_distinct_in_each_direction() {
    use webrtc_util::marshal::Marshal;

    let local = "127.0.0.1:0".parse().unwrap();
    let remote = std::net::UdpSocket::bind(local).unwrap();
    let keypad = |receive_payload, send_payload, clock_rate_hz| TelephoneEvent {
        receive_payload,
        send_payload,
        clock_rate_hz,
    };
    let narrowband = keypad(101, 111, 8_000);
    let wideband = keypad(102, 112, 16_000);
    let selected = MediaDescription::parse_answer(&sdp(
        &format!("m=audio {} RTP/AVP 119 111 112", remote.local_addr().unwrap().port()),
        "a=rtpmap:119 L16/16000/1\r\na=rtpmap:111 telephone-event/8000\r\na=rtpmap:112 telephone-event/16000\r\n",
    ))
    .unwrap();
    assert_eq!(selected.codec, AudioProfile::L16Wideband);
    assert_eq!((selected.receive_payload, selected.send_payload), (99, 119));
    assert_eq!(
        selected.telephone_events,
        [Some(narrowband), Some(wideband)]
    );
    assert_eq!(selected.transmit_event(), Some(wideband));
    let mut endpoint = RtpEndpoint::bind(local, selected.clone(), 1, 0)
        .await
        .unwrap();
    assert_ne!(endpoint.local_addr().unwrap(), selected.remote);

    // A frame filling the entire receive buffer cannot be distinguished from truncation.
    let mut full_buffer = rtp::header::Header {
        version: 2,
        payload_type: selected.receive_payload,
        ssrc: 28,
        ..Default::default()
    }
    .marshal()
    .unwrap()
    .to_vec();
    full_buffer.resize(2_048, 0);
    assert_eq!(
        endpoint.receive_wire(&full_buffer, &mut [0; 2_048], &|_| {
            panic!("a full receive buffer must be rejected before decoding")
        }),
        Err(MediaError::InvalidPacket)
    );

    // A fax gateway's T.30 calling tone (IANA event 36) is not a keypad digit.
    let mut fax = rtp::header::Header {
        version: 2,
        payload_type: narrowband.receive_payload,
        sequence_number: 1,
        timestamp: 1600,
        ssrc: 28,
        ..Default::default()
    }
    .marshal()
    .unwrap()
    .to_vec();
    fax.extend([36, 0x8c, 0x0f, 0xa0]);
    assert_eq!(
        endpoint.receive_wire(&fax, &mut [], &|_| panic!("telephone event has no PCM")),
        Err(MediaError::InvalidPacket)
    );
    assert!(endpoint.source.is_none());
    assert!(endpoint.events.iter().all(Option::is_none));
    assert_eq!(
        endpoint.digit(8_000, 1_600, &[1, 0x4c, 0, 160]),
        Err(MediaError::InvalidPacket)
    );
    assert!(endpoint.events.iter().all(Option::is_none));

    // Equal numeric timestamps at two negotiated clocks do not identify one event.
    let ended = RtpEvent::Digit {
        digit: b'1',
        ended: true,
    };
    for (sequence, payload, duration, expected) in [
        (1, 101, 160u16, ended),
        (2, 102, 320, ended),
        (3, 101, 160, RtpEvent::None),
        (4, 102, 320, RtpEvent::None),
    ] {
        let mut packet = rtp::header::Header {
            version: 2,
            payload_type: payload,
            sequence_number: sequence,
            timestamp: 1600,
            ssrc: 7,
            ..Default::default()
        }
        .marshal()
        .unwrap()
        .to_vec();
        let [high, low] = duration.to_be_bytes();
        packet.extend([1, 0x8c, high, low]);
        assert_eq!(
            endpoint.receive_wire(&packet, &mut [], &|_| panic!("keypad has no PCM")),
            Ok(expected)
        );
    }
    let next = RtpEvent::Digit {
        digit: b'2',
        ended: true,
    };
    assert_eq!(endpoint.digit(8_000, 1_600, &[2, 0x8c, 0, 160]), Ok(next));
    assert_eq!(endpoint.digit(8_000, 1_760, &[2, 0x8c, 0, 160]), Ok(next));

    for (first, second) in [
        (keypad(101, 111, 16_000), wideband),
        (keypad(95, 111, 8_000), wideband),
        (keypad(101, 128, 8_000), wideband),
        (keypad(99, 111, 8_000), wideband),
        (keypad(101, 119, 8_000), wideband),
        (narrowband, keypad(101, 112, 16_000)),
        (narrowband, keypad(102, 111, 16_000)),
    ] {
        let invalid = MediaDescription {
            telephone_events: [Some(first), Some(second)],
            ..selected.clone()
        };
        assert!(matches!(
            RtpEndpoint::bind(local, invalid, 1, 0).await,
            Err(MediaError::UnsupportedDescription)
        ));
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "current_thread")]
async fn refused_provisional_rtp_keeps_its_receipt_floor_and_can_adopt_a_listening_peer() {
    use std::{net::UdpSocket, time::Duration};
    use webrtc_util::marshal::Marshal;

    let provisional = UdpSocket::bind("127.0.0.1:0").unwrap();
    let answered = UdpSocket::bind("127.0.0.1:0").unwrap();
    let description = |socket: &UdpSocket| {
        MediaDescription::parse(&sdp(
            &format!("m=audio {} RTP/AVP 0", socket.local_addr().unwrap().port()),
            "",
        ))
        .unwrap()
    };
    let mut endpoint = RtpEndpoint::bind(
        "127.0.0.1:0".parse().unwrap(),
        description(&provisional),
        7,
        1,
    )
    .await
    .unwrap();
    let local = endpoint.local_addr().unwrap();
    let wire = |ssrc| {
        let mut packet = rtp::header::Header {
            version: 2,
            sequence_number: 1,
            timestamp: 160,
            ssrc,
            ..Default::default()
        }
        .marshal()
        .unwrap()
        .to_vec();
        packet.extend([0x99; 160]);
        packet
    };
    async fn receive(endpoint: &mut RtpEndpoint, ssrc: u32) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                endpoint.socket.readable().await.unwrap();
                if let Some((event, _)) = endpoint
                    .try_receive(&mut [0; 160], &|bytes| Ok(bytes.len() as u32))
                    .unwrap()
                {
                    assert!(
                        matches!(event, RtpEvent::Audio { ssrc: id, span: 160, .. } if id == ssrc)
                    );
                    break;
                }
            }
        })
        .await
        .unwrap();
    }

    provisional.send_to(&wire(15), local).unwrap();
    receive(&mut endpoint, 15).await;
    let floor = endpoint.receipt_floor;
    drop(provisional);
    // Linux reports the retired connected loopback peer on the next receive.
    // Wait for the kernel error itself without consuming SO_ERROR.
    endpoint.socket.send(&wire(7)).await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        endpoint.socket.ready(tokio::io::Interest::ERROR),
    )
    .await
    .unwrap()
    .unwrap();
    let received = endpoint
        .try_receive(&mut [0; 160], &|_| panic!("failed receive has no payload"))
        .map(|_| ());
    assert_eq!(received, Err(MediaError::Socket(libc::ECONNREFUSED)));
    let provisional_result = super::super::call_media::Media::provisional_read_result;
    assert_eq!(provisional_result(received), Ok(()));
    for fatal in [MediaError::Socket(libc::EBADF), MediaError::SourceContract] {
        assert_eq!(provisional_result(Err(fatal)), Err(fatal));
    }
    assert_eq!(endpoint.receipt_floor, floor);
    assert_eq!(endpoint.source, Some(15));

    // Clear Tokio's cached read readiness with an actual empty receive.
    assert_eq!(
        endpoint.try_receive(&mut [0; 160], &|_| panic!("empty socket has no payload")),
        Ok(None)
    );
    let floor = endpoint.receipt_floor;
    let send_to_retired_peer = |endpoint: &RtpEndpoint| {
        let packet = wire(7);
        assert_eq!(endpoint.socket.try_send(&packet).unwrap(), packet.len());
        let mut fd = libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(&endpoint.socket),
            events: libc::POLLERR,
            revents: 0,
        };
        // SAFETY: This live descriptor and one writable poll record stay valid.
        // Waiting on the kernel avoids servicing Tokio readiness on this thread;
        // poll observes the pending error without consuming it.
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 2000) }, 1);
        assert_ne!(fd.revents & libc::POLLERR, 0);
    };
    send_to_retired_peer(&endpoint);
    assert_eq!(
        endpoint.try_receive(&mut [0; 160], &|_| panic!("failed peek has no payload")),
        Err(MediaError::Socket(libc::ECONNREFUSED))
    );
    assert_eq!(endpoint.receipt_floor, floor);
    assert_eq!(endpoint.source, Some(15));

    send_to_retired_peer(&endpoint);
    assert_eq!(
        endpoint.discard_incoming(),
        Err(MediaError::Socket(libc::ECONNREFUSED))
    );
    assert_eq!(endpoint.receipt_floor, floor);
    assert_eq!(endpoint.source, Some(15));

    let mut endpoint = endpoint
        .select_answer(description(&answered))
        .await
        .unwrap();
    assert_eq!(endpoint.local_addr().unwrap(), local);
    assert_eq!(endpoint.source, None);
    answered.send_to(&wire(22), local).unwrap();
    receive(&mut endpoint, 22).await;
}

#[tokio::test]
async fn a_buffered_audio_handoff_requires_a_real_empty_observation() {
    use std::{net::UdpSocket, time::Duration};
    use webrtc_util::marshal::Marshal;

    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut media = RtpEndpoint::bind(
        "127.0.0.1:0".parse().unwrap(),
        MediaDescription::parse(&sdp(
            &format!("m=audio {} RTP/AVP 0", peer.local_addr().unwrap().port()),
            "",
        ))
        .unwrap(),
        7,
        1,
    )
    .await
    .unwrap();
    let local = media.local_addr().unwrap();
    let send_chunk = |sequence_number: u16| {
        let mut wire = rtp::header::Header {
            version: 2,
            sequence_number,
            timestamp: u32::from(sequence_number) * 160,
            ssrc: 15,
            ..Default::default()
        }
        .marshal()
        .unwrap()
        .to_vec();
        wire.extend([0xff; 160]);
        assert_eq!(peer.send_to(&wire, local).unwrap(), wire.len());
    };
    let mut output = [0; 160];
    let inspect = |bytes: &[u8]| {
        assert_eq!(bytes, &[0xff; 160]);
        Ok(160)
    };
    send_chunk(0);
    let first = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            media.socket.readable().await.unwrap();
            if let Some(packet) = media.try_receive(&mut output, &inspect).unwrap() {
                break packet;
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(first.0, RtpEvent::Audio { sequence: 0, .. }));
    let received_at = media.receipt_floor;

    for sequence in 1..=65 {
        send_chunk(sequence);
    }
    assert_eq!(media.discard_incoming(), Err(MediaError::Network));
    assert_eq!(media.source, Some(15));
    assert_eq!(media.receipt_floor, received_at);

    media.discard_incoming().unwrap();
    assert_eq!(media.source, None);
    assert!(media.receipt_floor >= received_at);
    assert!(media.try_receive(&mut output, &inspect).unwrap().is_none());
}

#[tokio::test]
async fn negotiated_udp_audio_preserves_receipt_floor_and_restarts_dtmf_on_answer() {
    use std::{net::UdpSocket, time::Duration};
    use webrtc_util::marshal::Marshal;

    let peer = || UdpSocket::bind("127.0.0.1:0").unwrap();
    let early = peer();
    let answered = peer();
    let description = |peer: &UdpSocket, payload| {
        let port = peer.local_addr().unwrap().port();
        MediaDescription::parse(&sdp(
            &format!("m=audio {port} RTP/AVP 0 {payload}"),
            &format!("a=rtpmap:{payload} telephone-event/8000\r\na=fmtp:{payload} 0-15\r\n"),
        ))
        .unwrap()
    };
    let mut endpoint = RtpEndpoint::bind(
        "127.0.0.1:0".parse().unwrap(),
        description(&early, 110),
        7,
        1,
    )
    .await
    .unwrap();
    let local = endpoint.local_addr().unwrap();
    let inspect = |payload: &[u8]| {
        assert_eq!(payload, &[0x80; 160]);
        Ok(160)
    };
    let mut output = [0; 160];
    assert!(
        endpoint
            .try_receive(&mut output, &inspect)
            .unwrap()
            .is_none()
    );
    let floor = endpoint.receipt_floor;

    let send = |peer: &UdpSocket, header: rtp::header::Header, payload: &[u8]| {
        let mut wire = header.marshal().unwrap().to_vec();
        wire.extend_from_slice(payload);
        assert_eq!(peer.send_to(&wire, local).unwrap(), wire.len());
    };
    let first = rtp::header::Header {
        version: 2,
        ssrc: 41,
        sequence_number: 3,
        timestamp: 160,
        padding: true,
        ..Default::default()
    };
    let mut voice = [0x80; 164];
    voice[160..].copy_from_slice(&[0, 0, 0, 4]);
    send(&early, first.clone(), &voice);
    let queued = endpoint.try_receive(&mut output, &inspect).unwrap();
    assert_eq!(
        endpoint.receipt_floor, floor,
        "queued media cannot gain a later receipt floor"
    );
    let (event, received) = match queued {
        Some(record) => record,
        None => admitted(&mut endpoint, &mut output, &inspect).await,
    };
    assert_eq!(received, floor);
    assert!(matches!(
        event,
        RtpEvent::Audio {
            sequence: 3,
            timestamp: 160,
            ssrc: 41,
            length: 160,
            span: 160
        }
    ));
    assert_eq!(output, [0x80; 160]);

    let first_digit = rtp::header::Header {
        padding: false,
        sequence_number: 4,
        timestamp: 320,
        payload_type: 110,
        ..first
    };
    for (sequence, marker, flags, duration, expectation) in [
        (4, true, 12, 160_u16, Some(false)),
        (5, false, 12, 320, None),
        (6, false, 0x8c, 320, Some(true)),
        (7, false, 0x8c, 320, None),
    ] {
        let [high, low] = duration.to_be_bytes();
        send(
            &early,
            rtp::header::Header {
                sequence_number: sequence,
                marker,
                ..first_digit.clone()
            },
            &[11, flags, high, low],
        );
        let event = admitted(&mut endpoint, &mut output, &inspect).await.0;
        match (event, expectation) {
            (RtpEvent::Digit { digit: b'#', ended }, Some(expected)) => assert_eq!(ended, expected),
            (RtpEvent::None, None) => {}
            _ => panic!("unexpected negotiated telephone event"),
        }
    }
    send(&early, first_digit.clone(), &[11, 0x8c, 1, 64]);
    let mut endpoint = endpoint
        .select_answer(description(&answered, 112))
        .await
        .unwrap();
    assert_eq!(endpoint.local_addr().unwrap(), local);
    assert!(
        endpoint
            .try_receive(&mut output, &inspect)
            .unwrap()
            .is_none()
    );
    send(
        &answered,
        rtp::header::Header {
            payload_type: 112,
            ssrc: 99,
            ..first_digit
        },
        &[11, 0x8c, 1, 64],
    );
    assert!(matches!(
        admitted(&mut endpoint, &mut output, &inspect).await.0,
        RtpEvent::Digit {
            digit: b'#',
            ended: true
        }
    ));

    answered
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let receive = || {
        use webrtc_util::marshal::Unmarshal;
        let mut packet = [0; 2048];
        let (length, origin) = answered.recv_from(&mut packet).unwrap();
        assert_eq!(origin, local);
        let mut data = &packet[..length];
        let header = rtp::header::Header::unmarshal(&mut data).unwrap();
        (header, data.to_vec())
    };
    let epoch = endpoint.retire_audio().unwrap();
    endpoint.socket.writable().await.unwrap();
    let audio = TimedAudio {
        payload: &[0x80; 160],
        marker: true,
        timestamp: 960,
        deadline_ms: endpoint.elapsed_ms() + 200,
        epoch,
    };
    assert_eq!(endpoint.try_send_audio(audio), Ok(SendStatus::Sent));
    let (header, audio_payload) = receive();
    assert_eq!(
        (header.payload_type, header.timestamp, header.ssrc),
        (0, 960, 7)
    );
    assert!(header.marker);
    assert_eq!(audio_payload, audio.payload);

    assert_eq!(endpoint.send_digit(b'A'), 0);
    endpoint.socket.writable().await.unwrap();
    endpoint.poll_digit().unwrap();
    let (digit, digits) = receive();
    assert_eq!((digit.payload_type, digit.ssrc), (112, 7));
    assert_eq!(
        digit.sequence_number,
        header.sequence_number.wrapping_add(1)
    );
    assert!(digit.marker);
    assert_eq!(digits, [12, 12, 0, 160]);

    assert_ne!(endpoint.retire_audio().unwrap(), epoch);
    assert_eq!(endpoint.try_send_audio(audio), Ok(SendStatus::Expired));

    async fn admitted(
        endpoint: &mut RtpEndpoint,
        output: &mut [u8],
        inspect: &impl Fn(&[u8]) -> Result<u32, MediaError>,
    ) -> (RtpEvent, Instant) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                endpoint.socket.readable().await.unwrap();
                if let Some(record) = endpoint.try_receive(output, inspect).unwrap() {
                    return record;
                }
            }
        })
        .await
        .expect("valid loopback RTP did not reach the negotiating endpoint")
    }
}

#[tokio::test(flavor = "current_thread")]
async fn rejected_rtp_packets_leave_negotiated_audio_and_keypad_alive() {
    use crate::{abi, sip::call_media::Media};
    use std::{ffi::c_void, net::UdpSocket, time::Duration};
    use webrtc_util::marshal::Marshal;

    #[derive(Default)]
    struct Capture {
        original: usize,
        marked: usize,
        gaps: u32,
        digits: Vec<u8>,
    }

    unsafe extern "C" fn audio(
        context: *mut c_void,
        _: u64,
        pcm: *const f32,
        frames: usize,
        concealed: u32,
        _: *const abi::rptadv_source_birth_v1,
    ) -> usize {
        let capture = unsafe { &mut *context.cast::<Capture>() };
        if concealed == 0 {
            capture.original += frames;
            let samples = unsafe { std::slice::from_raw_parts(pcm, frames) };
            capture.marked += samples.iter().filter(|&&sample| sample > 0.01).count();
        }
        frames
    }

    unsafe extern "C" fn gap(context: *mut c_void, _: u64, frames: u32) -> u32 {
        unsafe { &mut *context.cast::<Capture>() }.gaps += frames;
        frames
    }

    unsafe extern "C" fn digit(context: *mut c_void, symbol: u32) -> i32 {
        let capture = unsafe { &mut *context.cast::<Capture>() };
        capture.digits.push(symbol as u8);
        i32::from(capture.digits.len() == 1)
    }

    unsafe extern "C" fn reset(_: *mut c_void) -> i32 {
        0
    }

    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = peer.local_addr().unwrap().port();
    let offer = sdp(
        &format!("m=audio {port} RTP/AVP 0 110"),
        "a=rtpmap:110 telephone-event/8000\r\na=fmtp:110 0-15\r\n",
    );
    let catalog = super::super::codec::load_catalog().unwrap();
    let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
        .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
    let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
    let mut media = Media::new(&offer, 87, jitter, [40, 60, 100], &catalog)
        .await
        .unwrap();
    let local = MediaDescription::parse_answer(media.answer())
        .unwrap()
        .remote;
    let send = |sequence_number, timestamp, payload_type, ssrc, payload: &[u8]| {
        let header = rtp::header::Header {
            version: 2,
            sequence_number,
            timestamp,
            payload_type,
            ssrc,
            ..Default::default()
        };
        let mut wire = header.marshal().unwrap().to_vec();
        wire.extend_from_slice(payload);
        assert_eq!(peer.send_to(&wire, local).unwrap(), wire.len());
    };

    let mut capture = Capture::default();
    let mut sink = abi::rptadv_peer_source_sink_v1 {
        struct_size: std::mem::size_of::<abi::rptadv_peer_source_sink_v1>() as u32,
        abi_version: 1,
        context: std::ptr::from_mut(&mut capture).cast(),
        host_clock_epoch: 7,
        audio_timed: Some(audio),
        gap: Some(gap),
        source_discontinuity: Some(reset),
        digit: Some(digit),
        ..unsafe { std::mem::zeroed() }
    };
    let mut read = || {
        sink.reference_now_ns = crate::frontend::monotonic_ns();
        let mut result = unsafe { std::mem::zeroed() };
        // SAFETY: the sink borrows the captured audio and digit records for this turn.
        unsafe { media.read(0, &sink, &mut result) }.unwrap();
        assert_eq!(result.state, 1);
        result.progress
    };

    send(1, 160, 0, 87, &[0x99; 160]);
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            read();
            if capture.original != 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(capture.original, 160);

    assert_eq!(peer.send_to(&[0x80, 0], local).unwrap(), 2);
    send(2, 320, 8, 87, &[0x19; 160]);
    send(3, 320, 0, 88, &[0x19; 160]);
    send(4, 320, 0, 87, &[0x19; 241]);
    send(5, 320, 110, 87, &[11, 0x8c, 1]);
    send(6, 320, 110, 87, &[11, 0x8c, 0, 0]);
    send(7, 320, 110, 87, &[11, 12, 0, 160]);
    send(8, 320, 110, 87, &[11, 0x8c, 1, 64]);
    send(9, 320, 110, 87, &[11, 0x8c, 1, 64]);
    send(10, 320, 0, 87, &[0x99; 160]);

    tokio::time::timeout(Duration::from_secs(4), async {
        while capture.original < 320 || capture.digits.len() < 2 {
            let offered = capture.digits.len();
            let progress = read();
            if offered == 0 && capture.digits.len() == 1 {
                assert_eq!(progress, 2, "the sink refused the first completed digit");
                assert_eq!(capture.original, 160, "later audio overtook the held digit");
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        (capture.original, capture.marked, capture.gaps),
        (320, 320, 0)
    );
    assert_eq!(
        capture.digits,
        [b'#', b'#'],
        "one digit offered twice on backpressure"
    );
}
