//! HTTP gzip and encoding-specific strong validators for the HAL API.
use std::{borrow::Cow, io::Write};

use flate2::{Compression, write::GzEncoder};
use hyper::{
    HeaderMap, Response,
    header::{self, HeaderValue},
};

const GZIP_TAG: &str = "-gzip";

pub(super) fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut gzip = None;
    let mut any = None;
    for coding in headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let mut parts = coding.trim().split(';');
        let name = parts.next().unwrap_or_default();
        let enabled = match parts.next() {
            Some(value) => value
                .trim()
                .strip_prefix("q=")
                .and_then(|q| q.parse::<f32>().ok())
                .is_some_and(|quality| quality > 0.0 && quality <= 1.0 && parts.next().is_none()),
            None => true,
        };
        if name.trim().eq_ignore_ascii_case("gzip") {
            gzip = Some(gzip.unwrap_or(false) || enabled);
        } else if name.trim() == "*" {
            any = Some(any.unwrap_or(false) || enabled);
        }
    }
    gzip.or(any).unwrap_or(false)
}

pub(super) fn canonical_validators(value: &HeaderValue) -> HeaderValue {
    let Ok(value_text) = value.to_str() else {
        return value.clone();
    };
    if !value_text.contains(GZIP_TAG) {
        return value.clone();
    }
    let normalized = value_text
        .split(',')
        .map(|part| canonical_validator(part.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    HeaderValue::from_str(&normalized).unwrap_or_else(|_| value.clone())
}

/// Translate this server's gzip-specific strong validator to its logical identity.
pub fn canonical_validator(tag: &str) -> Cow<'_, str> {
    let digest = tag
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .and_then(|value| value.strip_suffix(GZIP_TAG));
    match digest {
        Some(digest)
            if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            Cow::Owned(format!("\"{digest}\""))
        }
        _ => Cow::Borrowed(tag),
    }
}

pub(super) fn no_transform(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::CACHE_CONTROL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|policy| policy.trim().eq_ignore_ascii_case("no-transform"))
}

pub(super) fn apply(mut response: Response<Vec<u8>>, gzip: bool) -> Response<Vec<u8>> {
    let headers = response.headers();
    let compressible = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| {
            matches!(
                media,
                "application/json" | "application/hal+json" | "application/problem+json"
            )
        });
    if !compressible
        || headers.contains_key(header::CONTENT_ENCODING)
        || no_transform(headers)
        || !(256..=super::RESPONSE_BYTES).contains(&response.body().len())
    {
        return response;
    }
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if !gzip {
        return response;
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    if encoder.write_all(response.body()).is_err() {
        return response;
    }
    let Ok(body) = encoder.finish() else {
        return response;
    };
    if body.len() >= response.body().len() {
        return response;
    }
    let (mut parts, _) = response.into_parts();
    if let Some(validator) = parts.headers.get_mut(header::ETAG)
        && let Ok(tag) = validator.to_str()
        && let Some(tag) = tag
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
        && tag.len() == 64
        && tag.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        *validator =
            HeaderValue::from_str(&format!("\"{tag}{GZIP_TAG}\"")).expect("encoded digest");
    }
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    Response::from_parts(parts, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read;

    #[test]
    fn gzip_obeys_the_header_and_preserves_the_logical_write_validator() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("*;q=1, gzip;q=0"),
        );
        assert!(!accepts_gzip(&headers));
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("br, gzip;q=0.8"),
        );
        assert!(accepts_gzip(&headers));
        let data = serde_json::to_vec(&"same contents ".repeat(300)).unwrap();
        let tag = format!("\"{}\"", "b".repeat(64));
        let response = Response::builder()
            .header(header::ETAG, &tag)
            .header(header::CONTENT_TYPE, "application/hal+json")
            .body(data.clone())
            .unwrap();
        let compressed = apply(response, true);
        assert_eq!(compressed.headers()[header::VARY], "Accept-Encoding");
        assert_eq!(compressed.headers()[header::CONTENT_ENCODING], "gzip");
        assert_ne!(compressed.headers()[header::ETAG], tag);
        assert_eq!(
            canonical_validators(&compressed.headers()[header::ETAG]),
            tag
        );
        let mut body = Vec::new();
        GzDecoder::new(compressed.body().as_slice())
            .read_to_end(&mut body)
            .unwrap();
        assert_eq!(data, body);
    }
}
