use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

#[test]
#[ignore = "requires the isolated actual media worker and signed decoder fixture"]
fn selected_ordinary_file_plays_signed_decoder_source_rate_and_final_marker() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let socket = std::path::PathBuf::from(
        std::env::var_os("RPTADV_FIXTURE_ORDINARY_SOCKET").expect("lab supplied socket"),
    );
    let directory = socket.parent().expect("absolute lab socket");
    assert!(socket.is_absolute());
    let path = directory.join("ordinary.wav");
    // 100ms at each of two distinct levels at 22.05 kHz, not fake worker PCM.
    let (rate, count) = (22_050_u32, 2_205_usize);
    let mut wave = Vec::from(*b"RIFF");
    wave.extend((36 + 4 * count as u32).to_le_bytes());
    wave.extend(b"WAVEfmt ");
    wave.extend(16_u32.to_le_bytes());
    wave.extend(1_u16.to_le_bytes());
    wave.extend(1_u16.to_le_bytes());
    wave.extend(rate.to_le_bytes());
    wave.extend((2 * rate).to_le_bytes());
    wave.extend(2_u16.to_le_bytes());
    wave.extend(16_u16.to_le_bytes());
    wave.extend(b"data");
    wave.extend((4 * count as u32).to_le_bytes());
    for value in [1000_i16, -2800] {
        for _ in 0..count {
            wave.extend(value.to_le_bytes());
        }
    }
    std::fs::write(&path, wave).unwrap();
    let source_rate = Arc::new(AtomicU32::new(0));
    // SAFETY: queries the existing effective uid, which the supervisor uses for
    // both processes. No identity or permission is changed.
    let uid = unsafe { libc::geteuid() };
    let peer = crate::media::OrdinaryFilePeer {
        path: socket,
        uid,
        // Unused by the production Media client. Only the fixture side, when
        // it owns the listener, checks a connecting PID.
        pid: i32::try_from(std::process::id()).unwrap(),
        source_rate: Arc::clone(&source_rate),
    };
    let mut host = Host::fixture_start(
        configuration(
            "native-cm119",
            &[
                (
                    Kind::TxSignaling,
                    "",
                    json!({"ptt":{"timing":{"hang_ms":0}}}),
                ),
                (
                    Kind::Message,
                    "report",
                    json!({"morse":{"text":"CLIP"},"file":path.to_str().unwrap()}),
                ),
            ],
        ),
        media().with_ordinary_file_peer(peer),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    play_message(&mut host, "report");
    let (mut early, mut late) = (0, 0);
    let mut drained = false;
    for _ in 0..250 {
        let mut block = [0.0; 480];
        let keyed = owners
            .1
            .acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut block);
        host.pump(clock()).unwrap();
        for sample in block {
            if late == 0 && (sample - 1000.0 / 32768.0).abs() < 0.006 {
                early += 1;
            }
            if early >= 480 && (sample + 2800.0 / 32768.0).abs() < 0.006 {
                late += 1;
            }
        }
        if late >= 480 && !keyed && block.iter().all(|sample| *sample == 0.0) {
            drained = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    lease.lock().unwrap().owners = Some(owners);
    assert_eq!(
        source_rate.load(Ordering::Acquire),
        rate,
        "typed worker source rate"
    );
    assert!(
        early >= 480 && late >= 480,
        "ordinary decoded start and final markers"
    );
    assert!(
        drained,
        "finite accepted tail must render before normal retirement"
    );
    assert!(
        host.fixture_stop(clock().now_ms),
        "ordinary controller retires"
    );
}
