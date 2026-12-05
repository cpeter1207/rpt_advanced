//! Convert self-contained Piper VITS models using their JSON phoneme metadata.
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Write},
    os::fd::{AsRawFd, FromRawFd},
    path::Path,
};

pub(super) struct Converted {
    model: File,
    tokens: File,
}

impl Converted {
    pub(super) fn new(source: &Path) -> io::Result<Self> {
        if !source.is_file() {
            return Err(incompatible());
        }
        let sidecar = fs::read(source.with_extension("onnx.json"))?;
        let config = rptadv_json::decode_value(&sidecar).map_err(io::Error::other)?;
        let (metadata, vocabulary) = migration_data(&config).ok_or_else(incompatible)?;
        let mut model = memfd(c"rpt-sherpa-model")?;
        io::copy(&mut File::open(source)?, &mut model)?;
        model.write_all(&metadata)?;
        let mut tokens = memfd(c"rpt-sherpa-tokens")?;
        tokens.write_all(vocabulary.as_bytes())?;
        Ok(Self { model, tokens })
    }

    pub(super) fn paths(&self) -> (String, String) {
        let filename = |file: &File| format!("/proc/self/fd/{}", file.as_raw_fd());
        (filename(&self.model), filename(&self.tokens))
    }
}

fn incompatible() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "incompatible Piper voice metadata",
    )
}

fn memfd(name: &std::ffi::CStr) -> io::Result<File> {
    // SAFETY: name is NUL-terminated and successful memfd_create returns an owned descriptor.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the new file descriptor has exactly one owner.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn migration_data(config: &Value) -> Option<(Vec<u8>, String)> {
    if config["phoneme_type"]
        .as_str()
        .is_some_and(|kind| kind != "espeak")
    {
        return None;
    }
    let rate = config["audio"]["sample_rate"].as_u64()?;
    let voice = config["espeak"]["voice"].as_str()?;
    let language = config["language"]["name_english"].as_str().unwrap_or(voice);
    let num_speakers = config["num_speakers"].as_u64()?;
    if !(8_000..=192_000).contains(&rate)
        || !(1..=65_535).contains(&num_speakers)
        || voice.is_empty()
        || voice.chars().any(char::is_control)
        || language.is_empty()
        || language.chars().any(char::is_control)
    {
        return None;
    }
    let map = config["phoneme_id_map"].as_object()?;
    if ["_", "^", "$", " "]
        .iter()
        .any(|token| !map.contains_key(*token))
    {
        return None;
    }
    let mut vocabulary = String::new();
    use std::fmt::Write as _;
    for (symbol, ids) in map {
        let mut chars = symbol.chars();
        let character = chars.next()?;
        if chars.next().is_some() || character.is_control() {
            return None;
        }
        let [id] = ids.as_array()?.as_slice() else {
            return None;
        };
        let id = i32::try_from(id.as_u64()?).ok()?;
        writeln!(vocabulary, "{symbol} {id}").ok()?;
    }

    // ONNX ModelProto.metadata_props is repeated StringStringEntryProto (field 14).
    // Appending these fields follows Sherpa's documented Piper metadata conversion
    // without a protobuf/ONNX tool at runtime or writes to the installed model.
    let mut metadata = Vec::new();
    for (key, value) in [
        ("model_type", "vits"),
        ("comment", "piper"),
        ("language", language),
        ("voice", voice),
        ("has_espeak", "1"),
        ("n_speakers", &num_speakers.to_string()),
        ("sample_rate", &rate.to_string()),
    ] {
        let mut entry = Vec::new();
        field(&mut entry, 1, key.as_bytes());
        field(&mut entry, 2, value.as_bytes());
        field(&mut metadata, 14, &entry);
    }
    Some((metadata, vocabulary))
}

fn field(output: &mut Vec<u8>, tag: u8, data: &[u8]) {
    output.push((tag << 3) | 2);
    let mut size = data.len();
    while size >= 128 {
        output.push((size & 127) as u8 | 128);
        size >>= 7;
    }
    output.push(size as u8);
    output.extend_from_slice(data);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_piper_metadata_and_single_codepoint_vocabulary() {
        let config = serde_json::json!({
            "audio": {"sample_rate": 16000},
            "espeak": {"voice": "en-us"},
            "num_speakers": 1,
            "phoneme_id_map": {"_": [0], "^": [1], "$": [2], " ": [3], "ʊ": [4]}
        });
        let (metadata, tokens) = migration_data(&config).unwrap();
        assert_eq!(metadata[0], (14 << 3) + 2);
        assert!(metadata.windows(5).any(|bytes| bytes == b"16000"));
        assert!(tokens.contains("ʊ 4\n"));
        let mut incompatible = config;
        incompatible["phoneme_id_map"]["ʊ"] = serde_json::json!([4, 5]);
        assert!(migration_data(&incompatible).is_none());
    }
}
