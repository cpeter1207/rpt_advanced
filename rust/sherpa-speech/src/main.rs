#![deny(warnings)]
//! Isolate native model admission and keep the last loaded Sherpa session resident.
mod engine;
#[path = "../../media-support/src/lexicon.rs"]
mod lexicon;
mod migration;

use engine::Engine;
use serde::Deserialize;
use std::{
    io::{self, BufRead, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Request {
    model: PathBuf,
    text: String,
    speed: u32,
    idle: bool,
}

#[derive(Eq, PartialEq)]
struct Identity {
    model: PathBuf,
    onnx: (u64, u64, i64, i64, u64),
    config: Option<(u64, u64, i64, i64, u64)>,
    tokens: Option<(u64, u64, i64, i64, u64)>,
    lexicon: Option<(u64, u64, i64, i64, u64)>,
}

impl Identity {
    fn read(path: &Path) -> Option<Self> {
        let parent = path.parent()?;
        Some(Self {
            model: path.into(),
            onnx: file_identity(path)?,
            config: file_identity(&path.with_extension("onnx.json")),
            tokens: file_identity(&parent.join("tokens.txt")),
            lexicon: file_identity(&parent.join("lexicon.txt")),
        })
    }
}

fn file_identity(path: &Path) -> Option<(u64, u64, i64, i64, u64)> {
    let file = path.metadata().ok()?;
    file.is_file().then(|| {
        (
            file.dev(),
            file.ino(),
            file.mtime(),
            file.mtime_nsec(),
            file.len(),
        )
    })
}

fn main() -> io::Result<()> {
    let mut model = None;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let request: Request = serde_json::from_str(&line).map_err(io::Error::other)?;
        std::thread::scope(|scope| {
            scope
                .spawn(|| render(&request, &mut model))
                .join()
                .map_err(|_| io::Error::other("Sherpa request crashed"))?
        })?;
    }
    Ok(())
}

fn render(request: &Request, model: &mut Option<(Identity, Engine)>) -> io::Result<()> {
    let stdout = io::stdout();
    let mut output = stdout;
    if request.idle {
        let parameters = libc::sched_param { sched_priority: 0 };
        // SAFETY: only the synthesis thread lowers its scheduling priority.
        if unsafe { libc::sched_setscheduler(0, libc::SCHED_IDLE, &parameters) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let current = Identity::read(&request.model);
    if model.as_ref().map(|(identity, _)| identity) != current.as_ref() {
        *model = None;
        if let Some(current) = current {
            *model = Engine::load(&current.model).map(|engine| (current, engine));
        }
    }
    let Some((_, engine)) = model.as_mut().filter(|_| request.model.is_file()) else {
        output.write_all(&0_u32.to_le_bytes())?;
        return output.flush();
    };

    output.write_all(&engine.rate().to_le_bytes())?;
    output.flush()?;
    if !engine.generate(&request.text, request.speed, |samples| {
        send_audio(&mut io::stdout(), samples)
    })? {
        return Err(io::Error::other("empty Sherpa result"));
    }
    output.write_all(&0_u32.to_le_bytes())?;
    output.flush()
}

fn send_audio(output: &mut impl Write, frames: &[f32]) -> io::Result<()> {
    if frames.iter().any(|sample| !sample.is_finite()) {
        return Err(io::Error::other("non-finite Sherpa PCM"));
    }
    let peak = frames
        .iter()
        .fold(1.0_f32, |peak, sample| peak.max(sample.abs()));
    for chunk in frames.chunks(1024) {
        output.write_all(&(chunk.len() as u32).to_le_bytes())?;
        let mut bytes = [0; 4096];
        for (sample, target) in chunk.iter().zip(bytes.chunks_exact_mut(4)) {
            target.copy_from_slice(&(sample / peak).to_le_bytes());
        }
        output.write_all(&bytes[..chunk.len() * 4])?;
        output.flush()?;
    }
    Ok(())
}
