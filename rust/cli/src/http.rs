//! Bounded mutually authenticated requests on the controller's loopback origin.
use crate::{Error, Result};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::Value;
use std::{
    io::{self, Read},
    net::{SocketAddr, ToSocketAddrs},
    sync::Arc,
    time::Duration,
};
use url::Url;

const BODY_LIMIT: usize = 4 * 1024 * 1024;

/// Report the class without printing request paths, bodies or credential material.
#[derive(Debug)]
pub struct TransportFailure(ureq::ErrorKind);

impl std::fmt::Display for TransportFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "management transport: {}", self.0)
    }
}

impl std::error::Error for TransportFailure {}

#[derive(Debug)]
pub struct HttpStatus(pub u16);

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP {}", self.0)
    }
}
impl std::error::Error for HttpStatus {}

/// Read at most the client's transfer limit, including on bodies of unknown length.
pub fn bounded(reader: impl Read) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader
        .take((BODY_LIMIT + 1) as u64)
        .read_to_end(&mut data)?;
    if data.len() > BODY_LIMIT {
        return Err("management body too large".into());
    }
    Ok(data)
}

fn require_loopback(addresses: Vec<SocketAddr>) -> io::Result<Vec<SocketAddr>> {
    if addresses.is_empty() || addresses.iter().any(|address| !address.ip().is_loopback()) {
        return Err(io::Error::other("API endpoint must resolve to loopback"));
    }
    Ok(addresses)
}

/// One HAL representation and its target-specific strong validator.
pub struct Reply {
    pub body: Value,
    pub etag: Option<String>,
    /// Transfer bytes reserved against the command's aggregate response budget.
    pub body_bytes: usize,
}

/// This client never follows redirects, and connects only to loopback addresses.
pub struct Client {
    agent: ureq::Agent,
    pub root: Url,
}

impl Client {
    pub fn new(endpoint: &str, ca: &str, cert: &str, key: &str) -> Result<Self> {
        let root = Url::parse(endpoint)?;
        // The URL parser requires a host for the HTTPS scheme.
        if root.scheme() != "https"
            || !root.username().is_empty()
            || root.password().is_some()
            || root.fragment().is_some()
            || root.query().is_some()
        {
            return Err("expected an HTTPS API root".into());
        }
        let mut trust = rustls::RootCertStore::empty();
        for certificate in CertificateDer::pem_file_iter(ca)? {
            trust.add(certificate?)?;
        }
        let chain =
            CertificateDer::pem_file_iter(cert)?.collect::<std::result::Result<Vec<_>, _>>()?;
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(trust)
            .with_client_auth_cert(chain, PrivateKeyDer::from_pem_file(key)?)?;
        let agent = ureq::AgentBuilder::new()
            .try_proxy_from_env(false)
            .redirects(0)
            .timeout(Duration::from_secs(15))
            .tls_config(Arc::new(tls))
            .resolver(|address: &str| require_loopback(address.to_socket_addrs()?.collect()))
            .build();
        Ok(Self { agent, root })
    }

    pub fn href(&self, link: &str) -> Result<Url> {
        if !link.starts_with('/') || link.starts_with("//") {
            return Err("expected an origin-relative HAL link".into());
        }
        let url = self.root.join(link)?;
        if url.origin() != self.root.origin() || url.fragment().is_some() {
            return Err("invalid HAL origin or fragment".into());
        }
        Ok(url)
    }

    pub fn request(
        &self,
        method: &str,
        url: &Url,
        data: Option<&[u8]>,
        condition: Option<(&str, &str)>,
    ) -> Result<Reply> {
        let mut request = self.agent.request(method, url.as_str()).set(
            "Accept",
            "application/hal+json, application/schema+json, application/json",
        );
        if let Some((name, value)) = condition {
            request = request.set(name, value);
        }
        let response = if let Some(body) = data {
            let content_type = if method == "PATCH" {
                "application/json-patch+json"
            } else {
                "application/hal+json"
            };
            request.set("Content-Type", content_type).send_bytes(body)
        } else {
            request.call()
        };
        let response = match response {
            Ok(r) if (200..300).contains(&r.status()) => r,
            Ok(r) | Err(ureq::Error::Status(_, r)) => {
                let status = r.status();
                // Drain a bounded error response so an owned lease can still be released
                // over the same connection. The status remains the reported diagnostic.
                let _ = io::copy(
                    &mut r.into_reader().take((BODY_LIMIT + 1) as u64),
                    &mut io::sink(),
                );
                return Err(HttpStatus(status).into());
            }
            Err(ureq::Error::Transport(e)) => return Err(TransportFailure(e.kind()).into()),
        };
        let etag = response.header("ETag").map(str::to_owned);
        let bytes = bounded(response.into_reader())?;
        Ok(Reply {
            body_bytes: bytes.len(),
            body: if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes)?
            },
            etag,
        })
    }

    pub fn get(&self, url: &Url) -> Result<Reply> {
        self.request("GET", url, None, None)
    }

    pub fn follow(&self, doc: &Value, rel: &str) -> Result<Url> {
        let link = &doc["_links"][rel];
        let href = link["href"]
            .as_str()
            .ok_or_else(|| Error::from("missing or ambiguous HAL relation"))?;
        self.href(href)
    }

    pub fn target(&self, name: Option<&str>) -> Result<Url> {
        match name {
            None => Ok(self.root.clone()),
            Some(n) if n.starts_with('/') => self.href(n),
            Some(n) => self.follow(&self.get(&self.root)?.body, n),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_limit_accepts_exactly_four_mebibytes() {
        let size = 4 * 1024 * 1024;
        assert_eq!(
            bounded(io::repeat(7).take(size)).unwrap().len(),
            size as usize
        );
        assert_eq!(
            bounded(io::repeat(7).take(size + 1))
                .unwrap_err()
                .to_string(),
            "management body too large"
        );
    }

    #[test]
    fn resolver_rejects_empty_or_mixed_address_sets() {
        let ipv4 = "127.0.0.1:8443".parse().unwrap();
        let ipv6 = "[::1]:8443".parse().unwrap();
        let nonlocal = "192.0.2.1:8443".parse().unwrap();
        assert_eq!(require_loopback(vec![ipv4, ipv6]).unwrap(), [ipv4, ipv6]);
        for invalid in [vec![], vec![nonlocal], vec![ipv4, nonlocal]] {
            assert_eq!(
                require_loopback(invalid).unwrap_err().to_string(),
                "API endpoint must resolve to loopback"
            );
        }
    }
}
