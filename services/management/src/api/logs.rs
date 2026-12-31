//! Read-only, bounded transfers beneath the appliance log directory.
use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rustix::fs::{self, Dir, Mode, OFlags, ResolveFlags};
use std::{
    fs::File,
    os::unix::fs::{FileExt, MetadataExt},
    path::Path,
};

const CHUNK: usize = 1024 * 1024;

pub(super) fn path(query: &str) -> Result<String> {
    if query.is_empty() {
        return Ok(String::new());
    }
    query
        .strip_prefix("path=")
        .map(str::to_owned)
        .ok_or("invalid")
}

// Pin the directory hierarchy during resolution, including across log rotation.
// Inspect with O_PATH before opening for I/O so even a device cannot be activated.
fn pin(root: &File, name: &str) -> Result<File> {
    let fd = fs::openat2(
        root,
        name,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )
    .map_err(|_| "missing")?;
    Ok(fd.into())
}

pub(crate) fn read(root: &Path, query: &str) -> Result<Value> {
    use std::os::fd::AsRawFd;
    let root = File::from(
        fs::open(
            root,
            OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| "missing")?,
    );
    if query.is_empty() {
        return list(&root, "");
    }
    let (id, cursor) = query.split_once('&').unwrap_or((query, ""));
    let name = String::from_utf8(URL_SAFE_NO_PAD.decode(id).map_err(|_| "invalid")?)
        .map_err(|_| "invalid")?;
    let file = pin(&root, &name)?;
    let meta = file.metadata().map_err(|_| "missing")?;
    if !(meta.is_dir() || (meta.is_file() && meta.nlink() == 1)) {
        return Err("missing");
    }
    let handle =
        File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|_| "missing")?;
    if meta.is_dir() {
        return list(&handle, &name);
    }
    let (offset, size) = if cursor.is_empty() {
        (0, meta.len())
    } else {
        let (token, index) = cursor
            .strip_prefix("at=")
            .and_then(|c| c.split_once('-'))
            .ok_or("invalid")?;
        let (inode, limit) = token.split_once('.').ok_or("invalid")?;
        let size = limit.parse::<u64>().map_err(|_| "invalid")?;
        let offset = index.parse::<u64>().map_err(|_| "invalid")?;
        if inode != meta.ino().to_string() || size > meta.len() || offset >= size {
            return Err("stale");
        }
        (offset, size)
    };
    let mut bytes = vec![0; (size - offset).min(CHUNK as u64) as usize];
    handle
        .read_exact_at(&mut bytes, offset)
        .map_err(|_| "stale")?;
    let end = offset + bytes.len() as u64;
    let mut body = json!({"data":STANDARD.encode(bytes)});
    if end < size {
        body["_links"] =
            json!({"next":{"href":format!("{ROOT}logs/?path={id}&at={}.{size}-{end}",meta.ino())}});
    }
    Ok(body)
}

fn list(parent: &File, path: &str) -> Result<Value> {
    let mut entries = Vec::new();
    for item in Dir::read_from(parent).map_err(|_| "missing")? {
        let entry = item.map_err(|_| "missing")?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if matches!(name, "." | "..") {
            continue;
        }
        let Ok(child) = pin(parent, name).and_then(|f| f.metadata().map_err(|_| "missing")) else {
            continue;
        };
        if child.is_dir() || (child.is_file() && child.nlink() == 1) {
            let relative = Path::new(path).join(name);
            entries.push(
                json!({"name":name,"directory":child.is_dir(),"size":child.len(),
                "id":URL_SAFE_NO_PAD.encode(relative.as_os_str().as_encoded_bytes())}),
            );
        }
    }
    Ok(json!({"entries":entries}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::{
        fs,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };

    #[test]
    fn browse_without_link_escape_and_preserve_snapshot_length() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        assert_eq!(read(&root, ""), Err("missing"));
        fs::create_dir_all(root.join("apt")).unwrap();
        let name = "apt/test & archive.log";
        let file = root.join(name);
        fs::write(&file, vec![0xff; CHUNK + 1]).unwrap();
        symlink("/etc", root.join("escape")).unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, root.join("pipe"), Mode::RUSR).unwrap();
        symlink(&file, root.join("link")).unwrap();
        fs::write(root.join(std::ffi::OsStr::from_bytes(&[255])), []).unwrap();
        let get = |s: &str| read(&root, &URL_SAFE_NO_PAD.encode(s));
        let entries = read(&root, "").unwrap()["entries"].clone();
        assert_eq!(entries.as_array().unwrap().len(), 1);
        assert_eq!(entries[0]["directory"], true);
        let child = get("apt").unwrap();
        assert_eq!(child["entries"][0]["name"], "test & archive.log");
        let doc = get(name).unwrap();
        let next = doc["_links"]["next"]["href"]
            .as_str()
            .unwrap()
            .split_once('?')
            .unwrap()
            .1;
        File::options()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"more")
            .unwrap();
        assert_eq!(
            read(&root, &path(next).unwrap()).unwrap(),
            json!({"data":"/w=="})
        );
        fs::write(&file, []).unwrap();
        assert_eq!(read(&root, &path(next).unwrap()), Err("stale"));
        assert_eq!(get(name).unwrap(), json!({"data":""}));
        fs::hard_link(&file, root.join("other")).unwrap();
        assert!(
            get("apt").unwrap()["entries"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        for key in [
            name,
            "escape/passwd",
            "../etc",
            "/etc/passwd",
            "link",
            "pipe",
            "missing",
        ] {
            assert_eq!(get(key), Err("missing"));
        }
        fs::remove_file(root.join("other")).unwrap();
        let id = URL_SAFE_NO_PAD.encode(name);
        let inode = file.metadata().unwrap().ino();
        for cursor in ["invalid", "at=0-1", "at=0.bad-0", "at=0.0-bad"] {
            assert_eq!(read(&root, &format!("{id}&{cursor}")), Err("invalid"));
        }
        assert_eq!(read(&root, &format!("{id}&at=0.0-0")), Err("stale"));
        assert_eq!(read(&root, &format!("{id}&at={inode}.0-0")), Err("stale"));
        for request in ["!", "_w"] {
            assert!(read(&root, request).is_err());
        }
        assert_eq!(path("other=test"), Err("invalid"));
        fs::remove_dir_all(root).unwrap();
    }
}
