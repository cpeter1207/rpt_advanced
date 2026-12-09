//! Ephemeral certificates shared by HTTPS transport and admission lifecycle tests.
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::{fs, path::PathBuf, process::Command};

pub(crate) struct Pki(pub(crate) PathBuf);

impl Pki {
    pub(crate) fn new() -> Self {
        let dir = Command::new("mktemp").arg("-d").output().unwrap();
        assert!(dir.status.success());
        let pki = Self(PathBuf::from(String::from_utf8(dir.stdout).unwrap().trim()));
        let output = Command::new("sh")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/https-pki.sh"))
            .arg(&pki.0)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "test PKI creation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        pki
    }

    pub(crate) fn cert(&self, name: &str) -> CertificateDer<'static> {
        CertificateDer::from_pem_file(self.0.join(format!("{name}.pem"))).unwrap()
    }

    pub(crate) fn key(&self, name: &str) -> PrivateKeyDer<'static> {
        PrivateKeyDer::from_pem_file(self.0.join(format!("{name}.key"))).unwrap()
    }
}

impl Drop for Pki {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
