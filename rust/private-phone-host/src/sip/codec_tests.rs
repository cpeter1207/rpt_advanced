//! Exercise the actual released codec providers used by the SIP transport.
use super::*;

#[test]
fn a_completed_provider_packet_with_inconsistent_credit_is_not_reported() {
    let catalog = load_catalog().unwrap();
    let pcm = [0.25; 160];
    let mut packet = [0; 160];
    for input in [&pcm[..], &pcm[..80]] {
        let mut codec = AudioCodec::from_catalog(&catalog, AudioProfile::Mulaw).unwrap();
        let mut completed = 0;
        let result =
            codec.encode_native_packet(input, &mut packet, true, |encoder, pcm, out, flush| {
                let mut result = encoder.encode(pcm, out, flush)?;
                if result.status == Status::Complete && result.encoded_bytes != 0 {
                    // Keep the actual encoded packet and change only the copied credit receipt.
                    completed += 1;
                    result.source_frames -= 1;
                }
                Ok(result)
            });
        assert_eq!(completed, 1);
        assert_eq!(result.unwrap_err().status, Status::Failed);
    }
}

#[test]
fn provider_coding_units_must_match_the_negotiated_sip_packet() {
    use rptadv_codec_client::ProfileId;
    let catalog = load_catalog().unwrap();
    // The same released SpanDSP library used for G.722 also publishes LPC10.
    // Its analysis delay makes it unsuitable for these zero-lookahead packets.
    let spandsp = CodecCatalog::load(&[ProviderSelection {
        path: "librptadv_codec_spandsp.so.1".into(),
        profiles: vec![ProfileId::Lpc10],
    }])
    .unwrap();
    let expected = AudioProfile::Mulaw.parameters();
    for (owner, id, mode_id, accepted) in [
        (&catalog, ProfileId::G711Mu, 0, Ok(())),
        (&spandsp, ProfileId::Lpc10, 0, Err(MediaError::Codec)),
        (&catalog, ProfileId::Ilbc, 30, Err(MediaError::Codec)),
        (&catalog, ProfileId::GsmFr, 0, Err(MediaError::Codec)),
    ] {
        let native = owner.profile(id).unwrap();
        let mode = native.modes.iter().find(|mode| mode.id == mode_id).unwrap();
        assert_eq!(
            validate_packetization(expected, native.lookahead_frames, mode),
            accepted,
            "{id:?}"
        );
    }
}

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
    let inconsistent: [fn(&mut EncodeResult); 5] = [
        |result| result.status = Status::NeedInput,
        |result| result.encoded_bytes -= 1,
        |result| result.packet_frames += 1,
        |result| result.source_frames -= 1,
        |result| result.consumed_frames -= 1,
    ];
    for change in inconsistent {
        let mut result = codec
            .encode_packet(&[0.25; 160], &mut packet, false)
            .unwrap();
        require_completed_packet(&result, 160, 160, 160).unwrap();
        change(&mut result);
        assert_eq!(
            require_completed_packet(&result, 160, 160, 160)
                .unwrap_err()
                .status,
            Status::Failed
        );
    }
}

#[test]
fn split_native_turns_must_reconcile_retained_pcm_before_releasing_a_packet() {
    let catalog = load_catalog().unwrap();
    let mut codec = AudioCodec::from_catalog(&catalog, AudioProfile::Mulaw).unwrap();
    let mut packet = [0; 160];
    let mut partial = codec
        .encoder
        .encode(&[0.25; 80], &mut packet, false)
        .unwrap();
    assert_eq!(partial.status, Status::NeedInput);
    assert_eq!(partial.encoded_bytes, 0);
    // A short finite turn fails while retaining the PCM actually accepted by the provider.
    assert_eq!(
        codec
            .record_buffered_input(&partial, 81, true)
            .unwrap_err()
            .status,
        Status::Failed
    );
    assert_eq!(codec.retained, 80);
    // A no-output receipt cannot complete the accumulated source packet.
    assert_eq!(
        codec
            .record_buffered_input(&partial, 80, false)
            .unwrap_err()
            .status,
        Status::Failed
    );
    partial.packet_frames = 160;
    assert_eq!(
        codec
            .record_buffered_input(&partial, 80, false)
            .unwrap_err()
            .status,
        Status::Failed
    );

    let completed = codec
        .encoder
        .encode(&[0.0; 80], &mut packet, false)
        .unwrap();
    require_completed_packet(&completed, 160, 160, 80).unwrap();
    // Half of this packet was consumed on the previous turn. Reading 160
    // from the current input, or consuming less than 80 frames of padding,
    // would move the caller's source cursor incorrectly.
    for expected_input in [160, 81] {
        assert_eq!(
            require_completed_packet(&completed, 160, 160, expected_input)
                .unwrap_err()
                .status,
            Status::Failed
        );
    }
}

#[test]
fn only_the_inspected_amount_of_native_pcm_publishes_decoded_spans() {
    let catalog = load_catalog().unwrap();
    let mut codec = AudioCodec::from_catalog(&catalog, AudioProfile::Mulaw).unwrap();
    let packet = [0x99; 160];
    let expected = codec.inspect(&packet).unwrap() as usize;
    let mut pcm = [0.0; 160];
    for count in [80, 160] {
        let decoded = codec
            .decoder
            .decode_with_provenance(&packet[..count], &mut pcm, &mut codec.decode_spans)
            .unwrap();
        assert_eq!(decoded.frames, count);
        let published = codec.publish_decoded_spans(decoded, expected);
        if count == expected {
            assert_eq!(published, Ok(DecodeProvenance::Original));
            assert_eq!(codec.decoded_spans()[0].frame_count, 160);
        } else {
            assert_eq!(published, Err(MediaError::Codec));
            assert!(codec.decoded_spans().is_empty());
        }
    }
}

#[test]
fn received_packet_inspection_preserves_native_errors_and_negotiated_extent() {
    let catalog = load_catalog().unwrap();
    let expected = AudioProfile::Mulaw.parameters();
    for (profile, outcome) in [
        (AudioProfile::Mulaw, Ok(160)),
        // G.722 uses the same byte count and mode, but returns twice as many PCM frames.
        (AudioProfile::G722, Err(MediaError::Codec)),
        // iLBC has its own provider-local mode.
        (AudioProfile::Ilbc30, Err(MediaError::Codec)),
    ] {
        let mut codec = AudioCodec::from_catalog(&catalog, profile).unwrap();
        let params = profile.parameters();
        let mut packet = vec![0; params.packet_bytes];
        codec
            .encode_packet(
                &vec![0.25; params.packet_frames as usize],
                &mut packet,
                false,
            )
            .unwrap();
        let info = codec.decoder.inspect(&packet).unwrap();
        assert_eq!(
            inspected_frames(Ok(info), expected, packet.len()),
            outcome,
            "{profile:?}"
        );
    }
    for (status, error) in [
        (Status::Malformed, MediaError::InvalidPacket),
        (Status::Failed, MediaError::Codec),
        (Status::Unsupported, MediaError::Codec),
    ] {
        assert_eq!(
            inspected_frames(Err(codec_error(status)), expected, 160),
            Err(error)
        );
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
    assert_eq!(codec.conceal(240, &mut decoded), Ok(true));
    assert_eq!(codec.conceal(160, &mut decoded), Ok(false));
    assert_eq!(
        codec.conceal(240, &mut decoded[..239]),
        Err(MediaError::Codec)
    );
}

#[test]
fn negotiated_receive_limit_accepts_complete_units_across_transmit_packets() {
    let catalog = load_catalog().unwrap();
    for profile in AudioProfile::ALL {
        let mut codec = AudioCodec::from_catalog(&catalog, profile).unwrap();
        let parameters = profile.parameters();
        let pcm = vec![0.25; parameters.packet_frames as usize];
        let mut wire = vec![0; parameters.packet_bytes * 2];
        for packet in wire.chunks_exact_mut(parameters.packet_bytes) {
            let receipt = codec.encode_packet(&pcm, packet, false).unwrap();
            assert_eq!(receipt.encoded_bytes, packet.len(), "{profile:?}");
        }

        // GSM can fit one 20 ms unit. The other formats fit 30 ms, including
        // G.722 with its 16 kHz PCM clock and 8 kHz RTP clock.
        let frames = match profile {
            AudioProfile::Gsm => 160,
            AudioProfile::G722 | AudioProfile::L16Wideband => 480,
            _ => 240,
        };
        let bytes = frames as usize * parameters.packet_bytes / parameters.packet_frames as usize;
        assert_eq!(
            codec.inspect(&wire),
            Err(MediaError::InvalidPacket),
            "{profile:?}"
        );
        assert_eq!(codec.inspect(&wire[..bytes]), Ok(frames), "{profile:?}");
        let mut decoded = vec![0.0; frames as usize];
        assert_eq!(
            codec.decode(&wire[..bytes], &mut decoded),
            Ok(DecodeProvenance::Original),
            "{profile:?}"
        );
        assert_eq!(codec.decoded_spans()[0].frame_count, frames, "{profile:?}");
    }
}
