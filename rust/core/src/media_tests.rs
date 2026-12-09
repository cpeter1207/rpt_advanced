use super::*;

#[test]
fn uploaded_sound_recognizes_supported_signatures_and_preserves_bytes() {
    for bytes in [
        b"RIFF\x04\0\0\0WAVE".as_slice(),
        b"ID3\x04\0",
        b"\xff\xfb\x90\x64",
        b"fLaC\0",
        b"OggS\0",
    ] {
        let upload = UploadedSound::from_base64(&STANDARD.encode(bytes)).unwrap();
        assert_eq!(upload.bytes(), bytes);
        assert_eq!(format!("{upload:?}"), "UploadedSound { .. }");
    }
    for bytes in [b"RIFF\x04\0\0\0AVI ".as_slice(), b"\xff\x00"] {
        assert!(UploadedSound::from_base64(&STANDARD.encode(bytes)).is_none());
    }
}

#[test]
fn uploaded_sound_enforces_the_decoded_limit_even_with_equal_base64_lengths() {
    let mut bytes = vec![0; UploadedSound::MAX_BYTES];
    bytes[..4].copy_from_slice(b"fLaC");
    let encoded = STANDARD.encode(&bytes);
    let upload = UploadedSound::from_base64(&encoded).unwrap();
    assert_eq!(upload.bytes(), bytes);

    bytes.push(0);
    let one_over = STANDARD.encode(&bytes);
    assert_eq!(one_over.len(), encoded.len());
    assert!(UploadedSound::from_base64(&one_over).is_none());

    bytes.push(0);
    let two_over = STANDARD.encode(&bytes);
    assert!(two_over.len() > encoded.len());
    assert!(UploadedSound::from_base64(&two_over).is_none());
}

#[test]
fn cancellation_is_shared_and_never_resets() {
    let cancellation = Cancellation::default();
    let worker = cancellation.clone();
    assert!(!worker.is_cancelled());
    cancellation.cancel();
    assert!(worker.is_cancelled());
    worker.cancel();
    assert!(cancellation.is_cancelled());
}
#[test]
fn prepared_audio_rejects_unplayable_data_and_retains_source_rate() {
    for (rate, samples) in [
        (0, vec![0.0]),
        (22050, vec![]),
        (22050, vec![f32::NAN]),
        (22050, vec![f32::INFINITY]),
    ] {
        assert_eq!(
            PreparedAudio::new(rate, samples),
            Err(MediaError::InvalidOutput)
        );
    }
    let audio = PreparedAudio::new(22050, vec![-1.0, 32767.0 / 32768.0]).unwrap();
    let retained = audio.clone();
    drop(audio);
    assert_eq!(retained.sample_rate_hz(), 22050);
    assert_eq!(retained.samples(), &[-1.0, 0.9999695]);
}

#[test]
fn prepared_pcm_requires_station_adapter_support() {
    struct LegacyStation;
    impl StationMediaSession for LegacyStation {
        fn register_program(
            &mut self,
            _: MediaProgram,
            _: bool,
        ) -> Result<Box<dyn PcmStreamReader>, MediaError> {
            Err(MediaError::Unavailable)
        }
        fn start(&mut self) -> Result<(), MediaError> {
            Ok(())
        }
    }

    assert!(matches!(
        LegacyStation.register_prepared(PreparedAudio::new(48_000, vec![0.5]).unwrap()),
        Err(MediaError::IncompatibleAdapter)
    ));
}
