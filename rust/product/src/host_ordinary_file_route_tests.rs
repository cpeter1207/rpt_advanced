use super::*;
use std::os::unix::fs::MetadataExt;

#[test]
fn selected_ordinary_file_offers_original_descriptor_to_authenticated_media_peer() {
    selected_file(Scenario::File);
}

#[test]
fn selected_upload_requires_an_authenticated_sealed_file_grant_before_playback() {
    selected_file(Scenario::Upload);
}

#[test]
fn selected_empty_ordinary_file_uses_the_authored_morse_fallback() {
    selected_file(Scenario::Empty);
}

#[test]
fn keyed_file_loss_drains_the_prefix_and_a_fresh_grant_recovers() {
    selected_file(Scenario::Interrupted);
}

enum Scenario {
    File,
    Upload,
    Interrupted,
    Empty,
}

fn selected_file(scenario: Scenario) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use rpt_advanced_core::controller::TelemetryPhase;
    use rptadv_media_ipc::{Audio, Channel, Input, PcmWriter, admit, reply};
    use tokio::{net::UnixListener, sync::oneshot, time::timeout};
    let uploaded = matches!(scenario, Scenario::Upload);
    let interrupted = matches!(scenario, Scenario::Interrupted);
    let empty = matches!(scenario, Scenario::Empty);
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dir = std::env::temp_dir().join(format!("rpt-f-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join("s"));
            let _ = std::fs::remove_file(self.0.join("source.wav"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let path = dir.join("source.wav");
    let mut wave = Vec::from(*b"RIFF\x5e\x11\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x22\x56\0\0\x44\xac\0\0\x02\0\x10\0data\x3a\x11\0\0");
    for _ in 0..2205 {
        wave.extend_from_slice(&1000_i16.to_le_bytes());
    }
    let body = if uploaded {
        json!({"morse":{"text":"CLIP"},"file_contents":STANDARD.encode(&wave)})
    } else {
        json!({"morse":{"text":"CLIP"},"file":path.to_str().unwrap()})
    };
    std::fs::write(&path, &wave).unwrap();
    let original = std::fs::metadata(&path).unwrap();
    let socket = dir.join("s");
    // SAFETY: geteuid queries the actual process identity without mutating it.
    let uid = unsafe { libc::geteuid() };
    let pid = i32::try_from(std::process::id()).unwrap();
    let peer = crate::media::OrdinaryFilePeer {
        path: socket,
        uid,
        pid,
        source_rate: Default::default(),
    };
    let listener = std::os::unix::net::UnixListener::bind(&peer.path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (uid, pid) = (peer.uid, peer.pid);
    let (go, run) = std::sync::mpsc::channel();
    let (release, hold) = oneshot::channel();
    let (closed, dropped) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = UnixListener::from_std(listener).unwrap();
            let receive = async |cut: Option<oneshot::Receiver<()>>| {
                let (stream, _) = timeout(Duration::from_secs(4), listener.accept())
                    .await
                    .ok()?
                    .unwrap();
                let cred = stream.peer_cred().unwrap();
                assert_eq!(cred.uid(), uid);
                assert_eq!(cred.pid(), Some(pid));
                let exchange = async {
                    let mut channel = Channel::negotiate(stream, uid).await.unwrap();
                    let (grant, input) = admit(&mut channel, uuid::Uuid::new_v4()).await.unwrap();
                    if uploaded {
                        use std::os::unix::fs::FileExt;
                        let Input::File(file, true) = input else {
                            panic!("upload did not arrive as a sealed file");
                        };
                        assert!(!grant.streaming());
                        assert_eq!(file.metadata().unwrap().len(), wave.len() as u64);
                        let mut actual = vec![0; wave.len()];
                        file.read_exact_at(&mut actual, 0).unwrap();
                        assert_eq!(actual, wave);
                        let audio = Audio::prepare(22_050, &[1000.0 / 32768.0; 2205]).unwrap();
                        reply(&mut channel, grant, "ready", Some(audio))
                            .await
                            .unwrap();
                        return grant;
                    }
                    let Input::OrdinaryFile(file) = input else {
                        panic!("authenticated peer received a nonordinary source");
                    };
                    let observed = file.metadata().unwrap();
                    assert_eq!(
                        (observed.dev(), observed.ino()),
                        (original.dev(), original.ino())
                    );
                    // admit already enforces the ordinary descriptor is read-only and regular.
                    let admitted = PcmWriter::admit_ordinary(&mut channel, grant)
                        .await
                        .unwrap();
                    let mut output = admitted.start(22_050).await.unwrap();
                    if empty {
                        output.finish(true).await.unwrap();
                        return grant;
                    }
                    let samples = [1000.0 / 32768.0; 480];
                    if let Some(keyed) = cut {
                        output.write(&samples).await.unwrap();
                        keyed.await.unwrap();
                        // Lose this authenticated connection without a terminal frame.
                        return grant;
                    }
                    for count in [480, 480, 480, 480, 285] {
                        output.write(&samples[..count]).await.unwrap();
                    }
                    output.finish(true).await.unwrap();
                    grant
                };
                Some(
                    timeout(Duration::from_secs(3), exchange).await.expect(
                        "worker accepted connection but its authenticated exchange timed out",
                    ),
                )
            };
            // Startup validates the candidate before a station can play it.
            // Only a second request may use the activated station's grant.
            let validation = if uploaded {
                Some(receive(None).await?)
            } else {
                None
            };
            run.recv_timeout(Duration::from_secs(10)).ok()?;
            let partial = if interrupted {
                let grant = receive(Some(hold)).await?;
                // The exchange owns the socket and has now dropped it.
                closed.send(()).unwrap();
                Some(grant)
            } else {
                None
            };
            let playback = receive(None).await?;
            if let Some(prior) = partial {
                assert_eq!(prior.station, playback.station);
                assert_eq!(prior.catalog, playback.catalog);
                assert_ne!(prior.job, playback.job);
            }
            if let Some(prior) = validation {
                assert_ne!(prior.station, playback.station);
                assert_ne!(prior.catalog, playback.catalog);
                assert_ne!(prior.job, playback.job);
            }
            Some(playback)
        })
    });
    let mut host = Host::fixture_start(
        configuration(
            "native-cm119",
            &[
                (
                    Kind::TxSignaling,
                    "",
                    json!({"ptt":{"timing":{"hang_ms":0}}}),
                ),
                (Kind::Message, "report", body),
            ],
        ),
        media().with_ordinary_file_peer(peer),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let scopes = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap()
        .map(|origin| (origin.port().uuid(), origin.catalog_correlation().unwrap()))
        .collect::<Vec<_>>();
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    go.send(()).unwrap();
    play_message(&mut host, "report");
    let mut matching = 0;
    let mut audible = 0;
    let mut release = Some(release);
    let mut terminal = None;
    let mut failed_id = None;
    let mut recovered = false;
    for _ in 0..2500 {
        let mut output = [0.0; 48];
        let keyed = owners
            .1
            .acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut output);
        if interrupted {
            let (events, lost, _) = host
                .runtime
                .node(LOCAL)
                .unwrap()
                .drain_telemetry_observations();
            assert!(!lost);
            for event in events
                .into_iter()
                .filter(|event| event.category == "message")
            {
                match event.phase {
                    TelemetryPhase::Queued | TelemetryPhase::Started => {}
                    _ => assert!(terminal.replace(event).is_none()),
                }
            }
        }
        host.pump(clock()).unwrap();
        matching += output
            .iter()
            .filter(|&&sample| (sample - 1000.0 / 32768.0).abs() < 0.006)
            .count();
        if empty {
            audible += output.iter().filter(|sample| sample.abs() > 0.001).count();
            if audible >= 48 {
                assert!(keyed);
                break;
            }
        }
        if !interrupted && !empty && matching >= 48 {
            break;
        }
        if interrupted
            && matching >= 48
            && let Some(signal) = release.take()
        {
            assert!(keyed && terminal.is_none());
            signal.send(()).unwrap();
            dropped.recv_timeout(Duration::from_secs(3)).unwrap();
            // Count only the already admitted PCM rendered after the disconnect.
            matching = 0;
        }
        if release.is_none() && failed_id.is_none() && terminal.is_none() {
            assert!(keyed, "PTT dropped before the interrupted grant drained");
        }
        if !keyed
            && output.iter().all(|sample| *sample == 0.0)
            && let Some(event) = terminal.take()
        {
            assert!(release.is_none() && matching >= 48);
            if let Some(prior) = failed_id {
                assert_ne!(event.id, prior);
                assert_eq!(event.phase, TelemetryPhase::Finished);
                recovered = true;
                break;
            }
            assert_eq!(event.phase, TelemetryPhase::Failed);
            assert_eq!(event.reason, Some("media_source"));
            matching = 0;
            failed_id = Some(event.id);
            play_message(&mut host, "report");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let grant = worker.join().expect("real media IPC peer did not panic");
    lease.lock().unwrap().owners = Some(owners);
    assert!(
        !interrupted || recovered,
        "fresh File did not finish and unkey"
    );
    if empty {
        assert!(
            audible >= 48,
            "empty ordinary file did not fall back to authored Morse"
        );
    } else {
        assert!(
            matching >= 48,
            "selected authored File did not produce the expected fixture waveform"
        );
    }
    assert!(
        grant.is_some(),
        "selected waveform played without an authenticated worker descriptor grant"
    );
    let grant = grant.unwrap();
    assert_eq!(scopes, [(grant.station, grant.catalog)]);
}
