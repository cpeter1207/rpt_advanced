use provider::Config;
use rpt_advanced_core::media::{Cancellation, MediaError};
#[cfg(file_adapter)]
use rpt_advanced_core::media::{FilePreparer, FileRequest};
#[cfg(speech_adapter)]
use rpt_advanced_core::media::{SpeechPreparer, SpeechRequest};
#[cfg(file_adapter)]
use rptadv_file_adapter as provider;
#[cfg(speech_adapter)]
use rptadv_speech_adapter as provider;
#[path = "support/consumer.rs"]
mod consumer;
use consumer::MediaAdapter;
use std::{fs, path::Path, time::Duration};

#[cfg(speech_adapter)]
fn fixture_program(name: &str) -> std::path::PathBuf {
    std::env::current_exe()
        .unwrap()
        .with_file_name(format!("rptadv-{name}-{}", std::process::id()))
}

#[cfg(speech_adapter)]
fn write_model_config(model: &Path) {
    fs::write(model, b"fixture model").unwrap();
    let mut config = model.as_os_str().to_os_string();
    config.push(".json");
    fs::write(config, br#"{"audio":{"sample_rate":22050}}"#).unwrap();
}

#[cfg(speech_adapter)]
fn remove_model_config(model: &Path) {
    fs::remove_file(model).unwrap();
    let mut config = model.as_os_str().to_os_string();
    config.push(".json");
    fs::remove_file(config).unwrap();
}

#[test]
#[cfg(file_adapter)]
fn decodes_opened_local_wave_at_source_rate_with_normalized_pcm() {
    let directory = std::env::temp_dir().join(format!("rptadv-media-test-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let path = directory.join("source.wav");
    let mut wave = Vec::from(*b"RIFF\x5e\x11\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x22\x56\0\0\x44\xac\0\0\x02\0\x10\0data\x3a\x11\0\0");
    for _ in 0..2205 {
        wave.extend_from_slice(&1000_i16.to_le_bytes());
    }
    fs::write(&path, wave).unwrap();
    let adapter = MediaAdapter::new(Config {
        #[cfg(file_adapter)]
        ffmpeg: Path::new("ffmpeg").into(),
        #[cfg(speech_adapter)]
        piper: Path::new("missing-piper").into(),
        process_timeout: Duration::from_secs(30),
        child_reaper: None,
    })
    .unwrap();
    let result = adapter.prepare_file(&FileRequest {
        path: &path,
        cancellation: &Cancellation::default(),
    });
    drop(adapter);
    fs::remove_file(path).unwrap();
    assert_eq!(
        fs::read_dir(&directory).unwrap().count(),
        0,
        "adapter leaked temporary resources"
    );
    fs::remove_dir(directory).unwrap();
    let audio = result.unwrap();
    assert_eq!(audio.sample_rate_hz(), 22050);
    assert_eq!(audio.samples().len(), 2205);
    assert!(audio.samples().iter().all(|sample| *sample == 0.030517578));
}

#[test]
#[cfg(speech_adapter)]
fn synthesizes_literal_text_with_speed_and_speech_only_gain() {
    let directory = std::env::temp_dir().join(format!("rptadv-speech-test-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let program = fixture_program("speech-test");
    assert!(
        std::process::Command::new("rustc")
            .args([
                "--edition=2024",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../media-support/tests/fixtures/piper.rs"
                ),
                "-o"
            ])
            .arg(&program)
            .status()
            .unwrap()
            .success()
    );
    let adapter = MediaAdapter::new(Config {
        #[cfg(file_adapter)]
        ffmpeg: "must-not-run-ffmpeg-for-speech".into(),
        #[cfg(speech_adapter)]
        piper: program.clone(),
        process_timeout: Duration::from_secs(30),
        child_reaper: None,
    })
    .unwrap();
    for (speed, scale) in [
        (1, "100.000000"),
        (50, "002.000000"),
        (100, "001.000000"),
        (1000, "000.100000"),
        (333, "000.300300"),
    ] {
        let model = directory.join(format!("{scale}.voice"));
        write_model_config(&model);
        let audio = adapter
            .prepare_speech(&SpeechRequest {
                text: "Identifier; $(not a command)\n",
                model: &model,
                speed_percent: speed,
                level_db: -20,
                cancellation: &Cancellation::default(),
            })
            .unwrap();
        assert_eq!(audio.sample_rate_hz(), 22050);
        assert_eq!(audio.samples().len(), 2205);
        assert!((audio.samples()[1102] - 0.0030517578).abs() < 0.000000001);
        remove_model_config(&model);
    }
    let neural = directory.join("voice.part.onnx");
    write_model_config(&neural);
    let rewritten = adapter.prepare_speech(&SpeechRequest {
        text: "Identifier; $(not a command)\n",
        model: &neural,
        speed_percent: 100,
        level_db: 0,
        cancellation: &Cancellation::default(),
    });
    remove_model_config(&neural);
    assert!(
        rewritten.is_err(),
        "neural selector reached a non-neural helper"
    );
    let model = directory.join("001.000000.voice");
    write_model_config(&model);
    fs::write(
        model.with_extension("voice.json"),
        br#"{"audio":{"sample_rate":{"$serde_json::private::Number":"22050"}}}"#,
    )
    .unwrap();
    let result = adapter.prepare_speech(&SpeechRequest {
        text: "Identifier; $(not a command)\n",
        model: &model,
        speed_percent: 100,
        level_db: -20,
        cancellation: &Cancellation::default(),
    });
    remove_model_config(&model);
    fs::remove_file(program).unwrap();
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
    fs::remove_dir(directory).unwrap();
    assert!(matches!(result, Err(MediaError::InvalidOutput)));
}

/// Both speech streams finish independently while their adapter owns one worker.
#[test]
#[cfg(all(speech_adapter, target_os = "linux"))]
fn sequential_sherpa_streams_share_one_worker_until_adapter_drop() {
    use std::{os::unix::fs::PermissionsExt, process::Command};

    const CHILD_DIRECTORY: &str = "RPTADV_TEST_SHERPA_DIRECTORY";
    if let Some(directory) = std::env::var_os(CHILD_DIRECTORY) {
        let directory = Path::new(&directory);
        let adapter = MediaAdapter::new(Config {
            piper: directory.join("unused-piper"),
            process_timeout: Duration::from_secs(5),
            child_reaper: None,
        })
        .unwrap();
        for (text, expected) in [
            ("first phrase", [-0.25, 0.125, 0.5]),
            ("second phrase", [0.25, -0.125, -0.5]),
        ] {
            let audio = adapter
                .prepare_speech(&SpeechRequest {
                    text,
                    model: &directory.join("voice.onnx"),
                    speed_percent: 100,
                    level_db: 0,
                    cancellation: &Cancellation::default(),
                })
                .unwrap();
            assert_eq!(audio.sample_rate_hz(), 16_000);
            assert_eq!(audio.samples(), expected);
        }

        let pids = fs::read_to_string(directory.join("worker-pids")).unwrap();
        let requests: Vec<_> = pids.lines().collect();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0], requests[1],
            "each stream used a different worker"
        );
        let worker = Path::new("/proc").join(requests[0]);
        assert!(worker.is_dir(), "worker should outlive both speech streams");
        drop(adapter);
        assert!(!worker.exists(), "adapter did not reap its worker");
        return;
    }

    let directory =
        std::env::temp_dir().join(format!("rptadv-sherpa-stream-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let program = directory.join("worker");
    fs::write(directory.join("voice.onnx"), b"fixture model").unwrap();
    fs::write(
        &program,
        r#"#!/usr/bin/env python3
import json, os, pathlib, struct, sys
root = pathlib.Path(__file__).parent
for line in sys.stdin:
    request = json.loads(line)
    assert pathlib.Path(request["model"]) == root / "voice.onnx"
    assert request["speed"] == 100
    sign = {"first phrase": 1, "second phrase": -1}[request["text"]]
    with (root / "worker-pids").open("a") as pids:
        print(os.getpid(), file=pids)
    reply = struct.pack("<IIffIfI", 16000, 2, -.25 * sign, .125 * sign, 1, .5 * sign, 0)
    sys.stdout.buffer.write(reply)
    sys.stdout.buffer.flush()
"#,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sequential_sherpa_streams_share_one_worker_until_adapter_drop",
        ])
        .env(CHILD_DIRECTORY, &directory)
        .env("RPTADV_SHERPA_WORKER", &program)
        .output()
        .unwrap();
    let worker_started = directory.join("worker-pids").is_file();
    fs::remove_dir_all(directory).unwrap();
    assert!(
        output.status.success() && worker_started,
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn rejects_bad_settings_and_reports_individual_media_failures() {
    let adapter = MediaAdapter::new(Config {
        #[cfg(file_adapter)]
        ffmpeg: "missing-ffmpeg".into(),
        #[cfg(speech_adapter)]
        piper: "missing-piper".into(),
        process_timeout: Duration::from_secs(30),
        child_reaper: None,
    })
    .unwrap();
    let token = Cancellation::default();
    #[cfg(speech_adapter)]
    for (speed, level, text) in [
        (0, 0, "text"),
        (1001, 0, "text"),
        (100, -61, "text"),
        (100, 1, "text"),
        (100, 0, ""),
    ] {
        assert_eq!(
            adapter.prepare_speech(&SpeechRequest {
                text,
                model: Path::new("model"),
                speed_percent: speed,
                level_db: level,
                cancellation: &token
            }),
            Err(MediaError::InvalidRequest)
        );
    }
    #[cfg(speech_adapter)]
    assert_eq!(
        adapter.prepare_speech(&SpeechRequest {
            text: "text",
            model: Path::new(""),
            speed_percent: 100,
            level_db: 0,
            cancellation: &token
        }),
        Err(MediaError::InvalidRequest)
    );
    #[cfg(file_adapter)]
    assert_eq!(
        adapter.prepare_file(&FileRequest {
            path: Path::new("missing-file"),
            cancellation: &token
        }),
        Err(MediaError::Unavailable)
    );
    #[cfg(speech_adapter)]
    assert_eq!(
        adapter.prepare_speech(&SpeechRequest {
            text: "text",
            model: Path::new("model"),
            speed_percent: 100,
            level_db: 0,
            cancellation: &token
        }),
        Err(MediaError::Unavailable)
    );
    token.cancel();
    #[cfg(file_adapter)]
    assert_eq!(
        adapter.prepare_file(&FileRequest {
            path: Path::new("missing-file"),
            cancellation: &token
        }),
        Err(MediaError::Cancelled)
    );
    #[cfg(speech_adapter)]
    assert_eq!(
        adapter.prepare_speech(&SpeechRequest {
            text: "text",
            model: Path::new("model"),
            speed_percent: 100,
            level_db: 0,
            cancellation: &token
        }),
        Err(MediaError::Cancelled)
    );
}

#[test]
#[cfg(speech_adapter)]
fn failed_timed_out_and_cancelled_streams_are_reaped_without_files() {
    let directory =
        std::env::temp_dir().join(format!("rptadv-lifecycle-test-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let program = fixture_program("lifecycle-test");
    assert!(
        std::process::Command::new("rustc")
            .args([
                "--edition=2024",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../media-support/tests/fixtures/piper.rs"
                ),
                "-o"
            ])
            .arg(&program)
            .status()
            .unwrap()
            .success()
    );
    let marker = directory.join("child-pid");
    let model = directory.join("002.000000.voice");
    write_model_config(&model);
    for (text, expected) in [
        ("fail", MediaError::ProcessFailed),
        ("invalid", MediaError::InvalidOutput),
        ("empty", MediaError::ProcessFailed),
    ] {
        let adapter = MediaAdapter::new(Config {
            #[cfg(file_adapter)]
            ffmpeg: "ffmpeg".into(),
            #[cfg(speech_adapter)]
            piper: program.clone(),
            process_timeout: Duration::from_secs(5),
            child_reaper: None,
        })
        .unwrap();
        assert_eq!(
            adapter.prepare_speech(&SpeechRequest {
                text,
                model: &model,
                speed_percent: 50,
                level_db: 0,
                cancellation: &Cancellation::default()
            }),
            Err(expected)
        );
        if marker.exists() {
            assert_reaped(&marker);
            fs::remove_file(&marker).unwrap();
        }
        assert_eq!(
            fs::read_dir(&directory).unwrap().count(),
            2,
            "unexpected file appeared after {text}"
        );
    }
    let waiting_text = format!("wait={}", marker.display());
    let adapter = MediaAdapter::new(Config {
        #[cfg(file_adapter)]
        ffmpeg: "ffmpeg".into(),
        #[cfg(speech_adapter)]
        piper: program.clone(),
        process_timeout: Duration::from_millis(200),
        child_reaper: None,
    })
    .unwrap();
    assert_eq!(
        adapter.prepare_speech(&SpeechRequest {
            text: &waiting_text,
            model: &model,
            speed_percent: 50,
            level_db: 0,
            cancellation: &Cancellation::default()
        }),
        Err(MediaError::TimedOut)
    );
    assert_reaped(&marker);
    fs::remove_file(&marker).unwrap();
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
    let token = Cancellation::default();
    let cancellation = token.clone();
    let adapter = MediaAdapter::new(Config {
        #[cfg(file_adapter)]
        ffmpeg: "ffmpeg".into(),
        #[cfg(speech_adapter)]
        piper: program.clone(),
        process_timeout: Duration::from_secs(30),
        child_reaper: None,
    })
    .unwrap();
    let worker_model = model.clone();
    let worker_text = waiting_text.clone();
    let worker = std::thread::spawn(move || {
        adapter.prepare_speech(&SpeechRequest {
            text: &worker_text,
            model: &worker_model,
            speed_percent: 50,
            level_db: 0,
            cancellation: &cancellation,
        })
    });
    let started = std::time::Instant::now();
    while !marker.exists() {
        assert!(started.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    token.cancel();
    assert_eq!(worker.join().unwrap(), Err(MediaError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_reaped(&marker);
    fs::remove_file(marker).unwrap();
    fs::remove_file(program).unwrap();
    remove_model_config(&model);
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
    fs::remove_dir(directory).unwrap();
}

#[cfg(speech_adapter)]
fn assert_reaped(marker: &Path) {
    let pid = fs::read_to_string(marker).unwrap();
    assert!(
        !Path::new("/proc").join(pid).exists(),
        "owned child was not reaped"
    );
}

#[test]
#[cfg(file_adapter)]
fn host_reaper_guards_spawn_failure_and_success_while_source_is_opened_once() {
    use std::sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    };
    static PATHS: OnceLock<(std::path::PathBuf, std::path::PathBuf)> = OnceLock::new();
    static ACQUIRED: AtomicUsize = AtomicUsize::new(0);
    static RELEASED: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn acquire() {
        if ACQUIRED.fetch_add(1, Ordering::SeqCst) == 0 {
            let (source, original) = PATHS.get().unwrap();
            fs::rename(source, original).unwrap();
            fs::write(source, b"replaced source must not be reopened").unwrap();
        }
    }
    extern "C" fn release() {
        RELEASED.fetch_add(1, Ordering::SeqCst);
    }
    let directory = std::env::temp_dir().join(format!("rptadv-reaper-test-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let source = directory.join("source.wav");
    let original = directory.join("original.wav");
    let mut wave = Vec::from(*b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x22\x56\0\0\x44\xac\0\0\x02\0\x10\0data\x04\0\0\0");
    wave.extend_from_slice(&[0, 128, 255, 127]);
    fs::write(&source, wave).unwrap();
    PATHS.set((source.clone(), original.clone())).unwrap();
    let adapter = MediaAdapter::new(Config {
        #[cfg(file_adapter)]
        ffmpeg: "ffmpeg".into(),
        #[cfg(speech_adapter)]
        piper: "missing-piper".into(),
        process_timeout: Duration::from_secs(30),
        child_reaper: Some(provider::ChildReaper { acquire, release }),
    })
    .unwrap();
    let token = Cancellation::default();
    let audio = adapter
        .prepare_file(&FileRequest {
            path: &source,
            cancellation: &token,
        })
        .unwrap();
    assert_eq!(audio.samples(), &[-1.0, 0.9999695]);
    assert_eq!(ACQUIRED.load(Ordering::SeqCst), 1);
    assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
    fs::remove_file(source).unwrap();
    fs::remove_file(original).unwrap();
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
    fs::remove_dir(directory).unwrap();
}
