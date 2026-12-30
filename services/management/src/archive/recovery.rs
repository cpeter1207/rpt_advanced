//! Local root-only export/import for replacement media. This path never runs
//! in the HTTP service. A terminal secret prompt pipes the passphrase on stdin.
use super::*;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::io::{self, IsTerminal};

const DOMAIN: &[u8] = b"rpt-advanced.offline-recovery.v1";
const USAGE: &str = "usage";
const MAX_RECOVERY: u64 = 65536;
const PW: &str = "invalid_passphrase";

/// Accept exactly `export /absolute/file` or `import /absolute/file`.
pub fn recovery_cli(args: &[String]) -> Result<()> {
    let stdin = io::stdin();
    require(!stdin.is_terminal(), PW)?;
    appliance().recovery(args, stdin.lock(), rustix::process::geteuid().is_root())
}

fn derive(password: &[u8], salt: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
    let mut key = Zeroizing::new([0; 32]);
    argon2::Argon2::default()
        .hash_password_into(password, salt, key.as_mut())
        .map_err(|_| DAMAGED)?;
    Ok(key)
}

/// Write once, flush data and retain the parent directory entry.
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = storage(
        File::options()
            .write(true)
            .mode(0o600)
            .create_new(true)
            .open(path),
    )?;
    storage(file.write_all(bytes))?;
    storage(file.sync_all())?;
    storage(storage(File::open(path.parent().ok_or(STORAGE)?))?.sync_all())
}

#[derive(Serialize, Deserialize)]
struct Header {
    store_uuid: Uuid,
    write_key_id: String,
    keys: Vec<String>,
}

impl Host<'_> {
    pub(super) fn recovery(&self, args: &[String], input: impl Read, root: bool) -> Result<()> {
        require(root, "root_required")?;
        let [action, path] = args else {
            return Err(USAGE);
        };
        let path = Path::new(path);
        require(path.is_absolute(), USAGE)?;
        let mut bytes = Zeroizing::new(Vec::with_capacity(1026));
        storage(input.take(1026).read_to_end(&mut bytes))?;
        let password = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
        require((12..=1024).contains(&password.len()), PW)?;
        match action.as_str() {
            "export" => self.export(path, password),
            "import" => self.import(path, password),
            _ => Err(USAGE),
        }
    }

    fn export(&self, path: &Path, password: &[u8]) -> Result<()> {
        let store = self.store()?;
        let directory = self.config.join("image-credentials");
        let mut keys = key_names(&directory, &store.write_key_id)?;
        keys.push(BACKUP_KEY.into());
        let header = Header {
            store_uuid: store.store_uuid,
            write_key_id: store.write_key_id,
            keys,
        };
        // Format 1 stores only public key names in JSON. Raw key bytes live
        // in one preallocated, zeroizing buffer until in-place encryption.
        let mut data = Zeroizing::new(Vec::with_capacity(MAX_RECOVERY as usize));
        data.extend(json!(header).to_string().as_bytes());
        data.push(b'\n');
        for name in &header.keys {
            data.extend_from_slice(read_key(&directory.join(name))?.as_ref());
        }
        let salt = random::<16>()?;
        let key = derive(password, &salt)?;
        let mut encrypted = salt.to_vec();
        encrypted.extend(seal(&key, DOMAIN, std::mem::take(&mut *data))?);
        write_new(path, &encrypted)
    }

    fn import(&self, path: &Path, password: &[u8]) -> Result<()> {
        let recovered = self.config.join("recovered-store");
        for file in [
            &recovered,
            &self.config.join(SERVICE),
            &self.config.join("image-identity.json"),
        ] {
            require(!storage(file.try_exists())?, "already_provisioned")?;
        }
        let file = storage(
            File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path),
        )?;
        let info = storage(file.metadata())?;
        require(
            info.is_file() && (16..=MAX_RECOVERY).contains(&info.len()),
            DAMAGED,
        )?;
        let mut salt = [0; 16];
        storage((&file).read_exact(&mut salt))?;
        let mut ciphertext = Vec::new();
        storage(file.take(MAX_RECOVERY).read_to_end(&mut ciphertext))?;
        let data = open(&*derive(password, &salt)?, DOMAIN, ciphertext)?;
        let (json, keys) = data.split_at(data.iter().position(|b| *b == b'\n').ok_or(DAMAGED)?);
        let header: Header = serde_json::from_slice(json).map_err(|_| DAMAGED)?;
        let keys = &keys[1..];
        require(keys.len() == 32 * header.keys.len(), DAMAGED)?;
        let stage = Stage::create(self.config, rustix::process::geteuid().as_raw())?;
        for (name, bytes) in header.keys.iter().zip(keys.chunks_exact(32)) {
            require(
                name == BACKUP_KEY || name.strip_prefix(PREFIX).is_some_and(valid_key),
                DAMAGED,
            )?;
            write_new(&stage.path().join(name), bytes)?;
        }
        key_names(stage.path(), &header.write_key_id)?;
        read_key(&stage.path().join(BACKUP_KEY))?;
        let identity = json!({"store_uuid":header.store_uuid,"write_key_id":header.write_key_id});
        crate::save(&stage.path().join("store.json"), &identity)?;
        renameat_with(CWD, stage.path(), CWD, &recovered, RenameFlags::NOREPLACE)
            .map_err(|_| STORAGE)?;
        storage(storage(File::open(self.config))?.sync_all())
    }
}
