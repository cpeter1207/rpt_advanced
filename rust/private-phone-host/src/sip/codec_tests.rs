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
