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
        let (name, weight) = coding
            .split_once(';')
            .map_or((coding, None), |(name, weight)| (name, Some(weight)));
        let name = name.trim();
        let preference = if name.eq_ignore_ascii_case("gzip") {
            &mut gzip
        } else if name == "*" {
            &mut any
        } else {
            continue;
        };
        let enabled = weight.is_none_or(|value| {
            value
                .trim()
                .strip_prefix("q=")
                .and_then(|q| q.parse::<f32>().ok())
                .is_some_and(|quality| quality > 0.0 && quality <= 1.0)
        });
        *preference = Some(preference.unwrap_or(false) || enabled);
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
    quoted_digest(tag, GZIP_TAG)
        .map(|digest| Cow::Owned(format!("\"{digest}\"")))
        .unwrap_or(Cow::Borrowed(tag))
}

fn quoted_digest<'a>(tag: &'a str, suffix: &str) -> Option<&'a str> {
    let digest = tag
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .and_then(|value| value.strip_suffix(suffix))?;
    (digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(digest)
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
    let Ok(body) = encoder
        .write_all(response.body())
        .and_then(|()| encoder.finish())
    else {
        return response;
    };
    if body.len() >= response.body().len() {
        return response;
    }
    let (mut parts, _) = response.into_parts();
    if let Some(validator) = parts.headers.get_mut(header::ETAG)
        && let Ok(tag) = validator.to_str()
        && let Some(tag) = quoted_digest(tag, "")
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

    #[test]
    fn explicit_coding_preferences_take_precedence_across_header_lines() {
        for (lines, enabled) in [
            (&["br, identity"][..], false),
            (&["*;q=0.4"], true),
            (&["*;q=0"], false),
            (&["*", "gzip;q=0.7;extra"], false),
            (&["*", "gzip;q=NaN"], false),
            (&["gzip;q=1.1"], false),
            (&["GZIP ; q=0", "gzip"], true),
            (&["gzip", "gzip;q=0"], true),
        ] {
            let mut headers = HeaderMap::new();
            for line in lines {
                headers.append(
                    header::ACCEPT_ENCODING,
                    HeaderValue::from_str(line).unwrap(),
                );
            }
            assert_eq!(accepts_gzip(&headers), enabled, "{lines:?}");
        }
    }

    #[test]
    fn response_encoding_respects_existing_policy_and_preserves_unrelated_validators() {
        let json = serde_json::to_vec(&"controller status ".repeat(40)).unwrap();
        let make =
            || Response::builder().header(header::CONTENT_TYPE, "application/json; charset=utf-8");
        for (extra, value) in [
            (header::CACHE_CONTROL, "public, NO-TRANSFORM"),
            (header::CONTENT_ENCODING, "br"),
        ] {
            let response = make()
                .header(extra.clone(), value)
                .body(json.clone())
                .unwrap();
            let untouched = apply(response, true);
            assert_eq!(untouched.body(), &json);
            assert_eq!(untouched.headers()[extra], value);
            assert!(!untouched.headers().contains_key(header::VARY));
        }
        let text = b"Controller status is available.\n".repeat(20);
        let non_json = apply(
            Response::builder()
                .header(header::CONTENT_TYPE, "text/plain")
                .body(text.clone())
                .unwrap(),
            true,
        );
        assert_eq!(non_json.body(), &text);
        assert!(!non_json.headers().contains_key(header::CONTENT_ENCODING));
        assert!(!non_json.headers().contains_key(header::VARY));
        let short = apply(make().body(b"[]".to_vec()).unwrap(), true);
        assert!(!short.headers().contains_key(header::VARY));
        let plain = apply(make().body(json.clone()).unwrap(), false);
        assert_eq!(plain.headers()[header::VARY], "Accept-Encoding");
        assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(plain.body(), &json);

        let zipped = apply(make().body(json.clone()).unwrap(), true);
        assert_eq!(zipped.headers()[header::CONTENT_ENCODING], "gzip");
        assert!(!zipped.headers().contains_key(header::ETAG));
        for tag in [
            HeaderValue::from_static("W/\"opaque\""),
            HeaderValue::from_static("\"opaque-gzip\""),
            HeaderValue::from_static("\"\""),
            HeaderValue::from_bytes(b"\"opaque-\x80-gzip\"").unwrap(),
        ] {
            let zipped = apply(
                make()
                    .header(header::ETAG, tag.clone())
                    .body(json.clone())
                    .unwrap(),
                true,
            );
            assert_eq!(zipped.headers()[header::CONTENT_ENCODING], "gzip");
            assert_eq!(zipped.headers()[header::ETAG], tag);
            assert_eq!(canonical_validators(&zipped.headers()[header::ETAG]), tag);
        }
    }

    #[test]
    fn keeps_identity_when_gzip_would_expand_json() {
        // A short JSON string with varied UTF-8 sequences and no repeated words.
        let mut state = 0xa17e93cd_u32;
        let label: String = (0..104)
            .map(|index| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let (start, end) = [
                    (0x21, 0x7f),
                    (0x80, 0x800),
                    (0x800, 0xd800),
                    (0x10000, 0x110000),
                ][index % 4];
                char::from_u32(start + state % (end - start)).unwrap()
            })
            .collect();
        let body = serde_json::to_vec(&label).unwrap();
        assert_eq!(body.len(), 262);
        let response = Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone())
            .unwrap();
        let result = apply(response, true);
        assert_eq!(result.body(), &body);
        assert_eq!(result.headers()[header::VARY], "Accept-Encoding");
        assert!(!result.headers().contains_key(header::CONTENT_ENCODING));
    }
}
