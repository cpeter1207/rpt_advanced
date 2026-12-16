//! The standalone and Asterisk hosts and the separate API use one pinned TLS policy.
use super::{
    CertificateDer, OriginPolicy, PrivateKeyDer, ServerIdentity, ServiceId, ServiceTrust,
    TransportError,
};
use crate::sealed_records::{KeyId, load_systemd_tls};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io::{self, Read},
    net::SocketAddr,
    path::PathBuf,
};

/// The TLS projection of the provisioned service document. It contains only
/// credential references, and has no access to the configuration store.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransportProfile {
    listen: SocketAddr,
    authorities: Vec<String>,
    #[serde(default)]
    origins: Vec<String>,
    server_chain: Vec<String>,
    server_key: String,
    client_issuers: Vec<String>,
    clients: Vec<Client>,
    #[serde(default)]
    refresh_client_pins: bool,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Client {
    identity: String,
    leaf_certificate: String,
    /// This exact provisioned certificate belongs to a trusted browser proxy.
    #[serde(default)]
    browser_principal_proxy: bool,
}

impl TransportProfile {
    /// Read the API portion of the existing service file. The station remains
    /// responsible for validating the other fields and owns the write key.
    pub fn decode(bytes: &[u8]) -> Result<Self, TransportError> {
        if bytes.len() > 64 * 1024 {
            return Err(TransportError::Policy);
        }
        let mut value = rptadv_json::decode_value(bytes).map_err(|_| TransportError::Policy)?;
        let object = value.as_object_mut().ok_or(TransportError::Policy)?;
        for key in [
            "store_path",
            "store_uuid",
            "write_key_id",
            "access",
            "voice_messaging",
            "webrtc_bind_address",
            "webrtc_turn_credential",
        ] {
            object.remove(key);
        }
        let input: Self = serde_json::from_value(value).map_err(|_| TransportError::Policy)?;
        if !input.valid() {
            return Err(TransportError::Policy);
        }
        Ok(input)
    }

    /// Retain the same loopback, mandatory credential and collection limits.
    pub fn valid(&self) -> bool {
        self.listen.ip().is_loopback()
            && !(self.authorities.is_empty()
                || self.server_chain.is_empty()
                || self.client_issuers.is_empty()
                || self.clients.is_empty()
                || [
                    self.server_chain.len(),
                    self.client_issuers.len(),
                    self.clients.len(),
                    self.authorities.len(),
                    self.origins.len(),
                ]
                .into_iter()
                .any(|n| n > 32))
    }

    /// The original loopback endpoint of the public API.
    pub fn listen(&self) -> SocketAddr {
        self.listen
    }

    fn cert(reference: &str) -> Result<CertificateDer<'static>, TransportError> {
        let reference = KeyId::new(reference).map_err(|_| TransportError::Tls)?;
        let contents = load_systemd_tls(&reference).map_err(|_| TransportError::Tls)?;
        Ok(CertificateDer::from(contents.to_vec()))
    }

    fn certs(files: &[String]) -> Result<Vec<CertificateDer<'static>>, TransportError> {
        files.iter().map(|f| Self::cert(f)).collect()
    }

    fn trust_for(
        profile: &[Client],
        issuers: Vec<CertificateDer<'static>>,
        mut resolve: impl FnMut(&str) -> Result<[u8; 32], TransportError>,
    ) -> Result<ServiceTrust, TransportError> {
        let mut clients = Vec::with_capacity(profile.len());
        let mut browser_proxies = Vec::new();
        for client in profile {
            let pin = resolve(&client.leaf_certificate)?;
            clients.push((
                pin,
                ServiceId::new(&client.identity).map_err(|_| TransportError::Tls)?,
            ));
            if client.browser_principal_proxy {
                browser_proxies.push(pin);
            }
        }
        ServiceTrust::new(issuers, clients)
            .and_then(|trust| trust.with_browser_principal_proxies(browser_proxies))
            .map_err(|_| TransportError::Tls)
    }

    /// Verify client pins without loading the server's private key.
    pub fn station_trust(&self) -> Result<ServiceTrust, TransportError> {
        let issuers = Self::certs(&self.client_issuers)?;
        let mut trust = Self::trust_for(&self.clients, issuers.clone(), |name| {
            Ok(ServiceTrust::leaf_pin(&Self::cert(name)?))
        })?;
        trust.rotation = self.refresh_source(issuers);
        Ok(trust)
    }

    pub(super) fn refresh_source(
        &self,
        issuers: Vec<CertificateDer<'static>>,
    ) -> Option<PinSource> {
        self.refresh_client_pins.then(|| PinSource {
            path: "/etc/rpt_advanced/api-client-pins.json".into(),
            clients: self.clients.clone(),
            issuers,
            current: Vec::new(),
        })
    }

    /// Load the TLS identity, pinned clients and exact origin policy for a listener.
    pub fn transport(
        &self,
    ) -> Result<(ServerIdentity, ServiceTrust, OriginPolicy), TransportError> {
        let key_name = KeyId::new(&self.server_key).map_err(|_| TransportError::Tls)?;
        let bytes = load_systemd_tls(&key_name).map_err(|_| TransportError::Tls)?;
        let key = PrivateKeyDer::try_from(&bytes[..])
            .map_err(|_| TransportError::Tls)?
            .clone_key();
        let identity = ServerIdentity::new(Self::certs(&self.server_chain)?, key);
        let trust = self.station_trust()?;
        let policy = OriginPolicy::new(self.authorities.clone(), self.origins.clone())
            .map_err(|_| TransportError::Tls)?;
        Ok((identity, trust, policy))
    }
}

/// The root-owned appliance file can rotate a leaf, never a role or trust anchor.
#[derive(Clone)]
pub(super) struct PinSource {
    pub(super) path: PathBuf,
    clients: Vec<Client>,
    issuers: Vec<CertificateDer<'static>>,
    current: Vec<u8>,
}

impl PinSource {
    pub(super) fn changed(&mut self) -> io::Result<Option<ServiceTrust>> {
        const LIMIT: usize = 16 * 1024;
        let mut bytes = Vec::new();
        std::fs::File::open(&self.path)?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.is_empty() || bytes.len() > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if bytes == self.current {
            return Ok(None);
        }
        let value = rptadv_json::decode_value(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        let mut pins: BTreeMap<String, [u8; 32]> = serde_json::from_value(value)?;
        if pins.len() != self.clients.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let next = TransportProfile::trust_for(&self.clients, self.issuers.clone(), |name| {
            pins.remove(name).ok_or(TransportError::Policy)
        })
        .map_err(|_| io::ErrorKind::InvalidData)?;
        self.current = bytes;
        Ok(Some(next))
    }
}
