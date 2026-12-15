//! Format 1 is a zlib stream of length-prefixed metadata and regular files.
//! Only immutable namespaces and the selector travel. No mode, link, device,
//! working file or absolute path is representable. Recreate the lock locally.
use super::*;
use flate2::{Compression, bufread::ZlibDecoder, write::ZlibEncoder};
use rustix::fs::{self as dir, Dir, Mode, OFlags};
use std::collections::BTreeSet;

const FILES: usize = 8193; // descriptor permits 8192 artifacts plus the selector
const FILE: usize = 8 << 20;
const TOTAL: usize = 64 << 20;
const PATH: usize = 512;
const NAMESPACES: [&str; 4] = ["manifests", "journals", "objects", "private"];
const FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

fn canonical(name: &str) -> bool {
    let id = |s: &str| Uuid::parse_str(s).is_ok_and(|u| u.to_string() == s);
    let leaf = |s: &str| {
        s.strip_suffix(".json")
            .is_some_and(|v| !matches!(v, "" | "." | ".."))
    };
    match name.split('/').collect::<Vec<_>>().as_slice() {
        ["state.json"] => true,
        ["journals" | "manifests", file] => leaf(file),
        ["objects", object, file] => id(object) && leaf(file),
        ["private", record, file] => {
            id(record) && file.strip_suffix(".sealed.json").is_some_and(id)
        }
        _ => false,
    }
}

/// Share descriptor limits in both directions and reject duplicate paths.
#[derive(Default)]
struct Budget {
    names: BTreeSet<String>,
    bytes: usize,
}
impl Budget {
    fn admit(&mut self, name: &str, size: usize) -> Result<()> {
        self.bytes += size;
        require(self.bytes <= TOTAL && self.names.len() < FILES, LIMIT)?;
        require(
            canonical(name) && self.names.insert(name.to_owned()),
            DAMAGED,
        )
    }
    fn complete(&self, summary: &Value) -> Result<()> {
        require(
            self.names.contains("state.json") && summary["artifacts"] == self.names.len() - 1,
            DAMAGED,
        )
    }
}

fn frame(out: &mut impl Write, bytes: &[u8], limit: usize) -> Result<()> {
    require(bytes.len() <= limit, LIMIT)?;
    storage(out.write_all(&(bytes.len() as u32).to_be_bytes()))?;
    storage(out.write_all(bytes))
}

fn read_frame(input: &mut impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut len = [0; 4];
    input.read_exact(&mut len).map_err(|_| DAMAGED)?;
    let size = u32::from_be_bytes(len) as usize;
    require(size <= limit, LIMIT)?;
    let mut buf = vec![0; size];
    input.read_exact(&mut buf).map_err(|_| DAMAGED)?;
    Ok(buf)
}

/// Pin every directory handed back by the lower-privilege capture process.
fn collect(parent: &File, prefix: &str, out: &mut impl Write, budget: &mut Budget) -> Result<()> {
    for item in Dir::read_from(parent).map_err(|_| STORAGE)? {
        let entry = item.map_err(|_| STORAGE)?;
        let leaf = entry.file_name().to_str().map_err(|_| DAMAGED)?;
        if matches!(leaf, "." | "..") {
            continue;
        }
        if prefix.is_empty() && leaf != "state.json" && !NAMESPACES.contains(&leaf) {
            continue;
        }
        let name = format!("{prefix}{leaf}");
        let file =
            File::from(dir::openat(parent, leaf, FLAGS, Mode::empty()).map_err(|_| DAMAGED)?);
        let info = storage(file.metadata())?;
        if info.is_dir() {
            require(name.split('/').count() <= 2, DAMAGED)?;
            collect(&file, &format!("{name}/"), out, budget)?;
        } else {
            require(info.is_file() && info.nlink() == 1, DAMAGED)?;
            let mut bytes = Vec::new();
            storage(file.take((FILE + 1) as u64).read_to_end(&mut bytes))?;
            budget.admit(&name, bytes.len())?;
            frame(out, name.as_bytes(), PATH)?;
            frame(out, &bytes, FILE)?;
        }
    }
    Ok(())
}

pub(super) fn pack(source: &Path, store: Uuid, summary: &Value) -> Result<Vec<u8>> {
    let mut out = ZlibEncoder::new(Vec::new(), Compression::fast());
    let header = json!({"store_uuid":store,"summary":summary});
    frame(&mut out, header.to_string().as_bytes(), 65536)?;
    let mut budget = Budget::default();
    collect(&storage(File::open(source))?, "", &mut out, &mut budget)?;
    budget.complete(summary)?;
    frame(&mut out, &[], 0)?;
    storage(out.finish())
}

/// Called only on a fresh root-owned 0700 directory in a trusted parent.
/// Keep that parent inaccessible to the helper until every inode is durable.
pub(super) fn unpack(bytes: &[u8], root: &Path, store: Uuid, owner: u32) -> Result<Value> {
    let mut input = ZlibDecoder::new(bytes);
    let header: Value =
        serde_json::from_slice(&read_frame(&mut input, 65536)?).map_err(|_| DAMAGED)?;
    require(header["store_uuid"] == store.to_string(), "wrong_store")?;
    let mut budget = Budget::default();
    let mut directories = BTreeSet::from([root.to_owned()]);
    for namespace in NAMESPACES.into_iter().chain(["working"]) {
        directories.insert(root.join(namespace));
    }
    loop {
        let name = String::from_utf8(read_frame(&mut input, PATH)?).map_err(|_| DAMAGED)?;
        if name.is_empty() {
            break;
        }
        let data = read_frame(&mut input, FILE)?;
        budget.admit(&name, data.len())?;
        let path = root.join(name);
        let parent = path.parent().ok_or(DAMAGED)?.to_owned();
        storage(
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&parent),
        )?;
        directories.insert(parent);
        install(&path, &data, owner)?;
    }
    require(
        input.read(&mut [0]).map_err(|_| DAMAGED)? == 0 && input.get_ref().is_empty(),
        DAMAGED,
    )?;
    budget.complete(&header["summary"])?;
    install(&root.join("edit.lock"), &[], owner)?;
    for directory in directories.into_iter().rev() {
        storage(
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&directory),
        )?;
        let handle = storage(File::open(&directory))?;
        storage(chown(&directory, Some(owner), None))?;
        storage(handle.sync_all())?;
    }
    Ok(header["summary"].clone())
}

fn install(path: &Path, data: &[u8], owner: u32) -> Result<()> {
    let mut file = storage(
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path),
    )?;
    storage(file.write_all(data))?;
    storage(chown(path, Some(owner), None))?;
    storage(file.sync_all())
}
