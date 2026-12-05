//! Exercise the actual released codec providers used by the SIP transport.
use super::*;

#[test]
fn a_finite_sip_packet_keeps_real_pcm_credit_separate_from_padding() {
    let catalog = load_catalog().unwrap();
    for profile in AudioProfile::ALL {
        let parameters = profile.parameters();
        let mut codec = AudioCodec::from_catalog(&catalog, profile).unwrap();
        let source_frames = parameters.packet_frames / 2;
        let mut packet = vec![0; parameters.packet_bytes];
        let pcm = vec![0.5; parameters.packet_frames as usize];
        let source = &pcm[..source_frames as usize];
        let short = packet.len() - 1;
        let full = codec.encode_packet(source, &mut packet[..short], true);
        let rejected = full.unwrap_err();
        assert_eq!(rejected.status, Status::OutputFull, "{profile:?}");
        assert_eq!(
            rejected.required_capacity, parameters.packet_bytes,
            "{profile:?}"
        );

        let finished = codec.encode_packet(source, &mut packet, true).unwrap();
        assert_eq!(finished.status, Status::Complete, "{profile:?}");
        assert_eq!(finished.consumed_frames, source.len(), "{profile:?}");
        assert_eq!(finished.source_frames, source_frames, "{profile:?}");
        assert_eq!(
            finished.packet_frames, parameters.packet_frames,
            "{profile:?}"
        );
        assert_eq!(finished.encoded_bytes, packet.len(), "{profile:?}");
        assert_eq!(
            codec.inspect(&packet),
            Ok(parameters.packet_frames),
            "{profile:?}"
        );
        assert_eq!(
            codec.inspect(&[]),
            Err(MediaError::InvalidPacket),
            "{profile:?}"
        );
        let mut decoded = vec![0.0; pcm.len()];
        assert_eq!(
            codec.decode(&packet, &mut decoded),
            Ok(DecodeProvenance::Original),
            "{profile:?}"
        );
        assert_eq!(codec.decoded_spans().len(), 1, "{profile:?}");
        assert_eq!(
            codec.decoded_spans()[0].frame_count,
            parameters.packet_frames,
            "{profile:?}"
        );
        assert_eq!(
            codec.decode(&packet, &mut decoded[..source.len()]),
            Err(MediaError::Codec),
            "{profile:?}"
        );
        assert!(codec.decoded_spans().is_empty(), "{profile:?}");

        let rejected = codec.encode_packet(&pcm, &mut packet, false).unwrap_err();
        assert_eq!(rejected.status, Status::Malformed, "{profile:?}");
        codec.reset_encoder().unwrap();
        let encoded = codec.encode_packet(&pcm, &mut packet, false).unwrap();
        assert_eq!(
            encoded.source_frames, parameters.packet_frames,
            "{profile:?}"
        );
        assert_eq!(encoded.encoded_bytes, packet.len(), "{profile:?}");
    }
}

#[test]
fn sip_prepare_replaces_stale_results_and_drains_one_packet_at_a_time() {
    let catalog = load_catalog().unwrap();
    let mut codec = AudioCodec::from_catalog(&catalog, AudioProfile::Mulaw).unwrap();
    let mut packet = [0; 160];
    let mut result: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    result.struct_size = size_of::<abi::rptadv_codec_encode_result_v1>() as u32;
    let programme = [0.25; 320];

    assert_eq!(
        codec.prepare(&programme[..80], &mut packet, 0, &mut result),
        Status::NeedInput.as_raw() as i32
    );
    assert_eq!((result.consumed_frames, result.encoded_bytes), (80, 0));
    assert_eq!(
        codec.prepare(&programme[80..], &mut packet, 1, &mut result),
        0
    );
    assert_eq!((result.consumed_frames, result.source_frames), (80, 160));
    assert_eq!(
        codec.prepare(&programme[160..], &mut packet, 1, &mut result),
        0
    );
    assert_eq!((result.consumed_frames, result.source_frames), (160, 160));
    assert_eq!(result.source_start_frames, 160);

    assert_eq!(
        codec.prepare(&[], &mut packet, 2, &mut result),
        Status::Malformed.as_raw() as i32
    );
    assert_eq!((result.source_start_frames, result.consumed_frames), (0, 0));
    assert_eq!(
        (
            result.source_frames,
            result.packet_frames,
            result.encoded_bytes
        ),
        (0, 0, 0)
    );
    assert_eq!(result.required_capacity, 0);
    assert_eq!(
        codec.prepare(&[], &mut packet, 0, &mut result),
        Status::Malformed.as_raw() as i32
    );
    assert_eq!(codec.prepare(&[], &mut packet, 1, &mut result), 0);
    assert_eq!(
        (
            result.source_frames,
            result.packet_frames,
            result.encoded_bytes
        ),
        (0, 0, 0)
    );
}

#[test]
fn completed_provider_turn_must_match_the_negotiated_packet() {
    let catalog = load_catalog().unwrap();
    let mut codec = AudioCodec::from_catalog(&catalog, AudioProfile::Mulaw).unwrap();
    let mut packet = [0; 160];
    let inconsistent: [fn(&mut EncodeResult); 4] = [
        |result| result.status = Status::NeedInput,
        |result| result.encoded_bytes -= 1,
        |result| result.packet_frames += 1,
        |result| result.source_frames -= 1,
    ];
    for change in inconsistent {
        let mut result = codec
            .encode_packet(&[0.25; 160], &mut packet, false)
            .unwrap();
        assert!(matches_completed_packet(&result, 160, 160));
        change(&mut result);
        assert!(!matches_completed_packet(&result, 160, 160));
    }
}

#[test]
fn ilbc_distinguishes_native_recovery_from_fallback_and_bad_framing() {
    let catalog = load_catalog().unwrap();
    let mut codec = AudioCodec::from_catalog(&catalog, AudioProfile::Ilbc30).unwrap();
    let mut packet = [0; 50];
    let mut decoded = [0.0; 240];
    codec
        .encode_packet(&[0.25; 240], &mut packet, false)
        .unwrap();
    assert_eq!(codec.inspect(&packet[..49]), Err(MediaError::InvalidPacket));
    assert_eq!(codec.inspect(&[0; 51]), Err(MediaError::InvalidPacket));
    assert_eq!(
        codec.decode(&packet[..49], &mut decoded),
        Err(MediaError::Codec)
    );
    assert_eq!(
        codec.decode(&packet, &mut decoded),
        Ok(DecodeProvenance::Original)
    );

    // The provider's wire fixture uses the iLBC bad-frame marker to exercise
    // damaged complete units without making their packet framing invalid.
    packet[49] |= 1;
    assert_eq!(codec.inspect(&packet), Ok(240));
    assert_eq!(
        codec.decode(&packet, &mut decoded),
        Ok(DecodeProvenance::Concealed)
    );
    assert_eq!(codec.decoded_spans()[0].frame_count, 240);
    assert_eq!(
        codec.conceal(240, &mut decoded),
        Ok(DecodeProvenance::Concealed)
    );
    assert_eq!(
        codec.conceal(160, &mut decoded),
        Ok(DecodeProvenance::Missing)
    );
    assert_eq!(
        codec.conceal(240, &mut decoded[..239]),
        Err(MediaError::Codec)
    );
}
