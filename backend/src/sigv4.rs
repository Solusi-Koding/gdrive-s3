use axum::http::HeaderMap;
use chrono::{NaiveDateTime, TimeZone, Utc};

use crate::{
    error::{S3Error, S3Result},
    util::{constant_eq, hmac_sha256, sha256_hex},
};

pub const UNSIGNED: &str = "UNSIGNED-PAYLOAD";

#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    Unsigned,
    Sha256(String),
    /// aws-chunked body; chunk signatures, when present, are checked by `ChunkSigner`.
    Chunked,
}

#[derive(Debug)]
pub struct ParsedAuth {
    pub access_key: String,
    scope_date: String,
    region: String,
    service: String,
    signed_headers: Vec<String>,
    signature: String,
    amz_date: String,
    payload_hash: String,
    presigned: bool,
}

impl ParsedAuth {
    pub fn payload(&self) -> Payload {
        match self.payload_hash.as_str() {
            UNSIGNED => Payload::Unsigned,
            h if h.starts_with("STREAMING-") => Payload::Chunked,
            h => Payload::Sha256(h.to_ascii_lowercase()),
        }
    }
}

pub struct RequestParts<'a> {
    pub method: &'a str,
    pub raw_path: &'a str,
    pub raw_query: &'a str,
    pub headers: &'a HeaderMap,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

pub fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

pub fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len() * 3 / 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b'/' if keep_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn parse_query(raw: &str) -> Vec<(String, String)> {
    raw.split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => (decode(k), decode(v)),
            None => (decode(pair), String::new()),
        })
        .collect()
}

fn parse_credential(cred: &str) -> S3Result<(String, String, String, String)> {
    let parts: Vec<&str> = cred.split('/').collect();
    if parts.len() != 5 || parts[4] != "aws4_request" {
        return Err(S3Error::new(
            axum::http::StatusCode::BAD_REQUEST,
            "AuthorizationHeaderMalformed",
            "Malformed credential scope",
        ));
    }
    Ok((
        parts[0].into(),
        parts[1].into(),
        parts[2].into(),
        parts[3].into(),
    ))
}

fn parse_amz_date(s: &str) -> S3Result<i64> {
    NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%SZ")
        .map(|d| Utc.from_utc_datetime(&d).timestamp())
        .map_err(|_| S3Error::access_denied("Invalid X-Amz-Date"))
}

pub fn parse(req: &RequestParts, now: i64) -> S3Result<ParsedAuth> {
    if let Some(auth) = header(req.headers, "authorization") {
        let rest = auth
            .strip_prefix("AWS4-HMAC-SHA256")
            .ok_or_else(|| S3Error::access_denied("Only AWS Signature Version 4 is supported"))?;
        let mut credential = None;
        let mut signed = None;
        let mut signature = None;
        for field in rest.split(',') {
            let field = field.trim();
            if let Some(v) = field.strip_prefix("Credential=") {
                credential = Some(v);
            } else if let Some(v) = field.strip_prefix("SignedHeaders=") {
                signed = Some(v);
            } else if let Some(v) = field.strip_prefix("Signature=") {
                signature = Some(v);
            }
        }
        let (Some(credential), Some(signed), Some(signature)) = (credential, signed, signature)
        else {
            return Err(S3Error::access_denied("Malformed Authorization header"));
        };
        let (access_key, scope_date, region, service) = parse_credential(credential)?;
        let amz_date = header(req.headers, "x-amz-date")
            .map(str::to_string)
            .or_else(|| {
                header(req.headers, "date").and_then(|d| {
                    chrono::DateTime::parse_from_rfc2822(d)
                        .ok()
                        .map(|d| d.with_timezone(&Utc).format("%Y%m%dT%H%M%SZ").to_string())
                })
            })
            .ok_or_else(|| S3Error::access_denied("Missing X-Amz-Date"))?;
        if (parse_amz_date(&amz_date)? - now).abs() > 15 * 60 {
            return Err(S3Error::new(
                axum::http::StatusCode::FORBIDDEN,
                "RequestTimeTooSkewed",
                "The difference between the request time and the server's time is too large.",
            ));
        }
        let payload_hash = header(req.headers, "x-amz-content-sha256")
            .unwrap_or(UNSIGNED)
            .to_string();
        return Ok(ParsedAuth {
            access_key,
            scope_date,
            region,
            service,
            signed_headers: signed.split(';').map(|s| s.to_ascii_lowercase()).collect(),
            signature: signature.to_ascii_lowercase(),
            amz_date,
            payload_hash,
            presigned: false,
        });
    }

    let query = parse_query(req.raw_query);
    let get = |name: &str| {
        query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    if get("X-Amz-Algorithm").as_deref() == Some("AWS4-HMAC-SHA256") {
        let credential = get("X-Amz-Credential")
            .ok_or_else(|| S3Error::access_denied("Missing X-Amz-Credential"))?;
        let amz_date =
            get("X-Amz-Date").ok_or_else(|| S3Error::access_denied("Missing X-Amz-Date"))?;
        let expires: i64 = get("X-Amz-Expires")
            .and_then(|v| v.parse().ok())
            .unwrap_or(900);
        if !(1..=604800).contains(&expires) {
            return Err(S3Error::invalid_argument(
                "X-Amz-Expires must be between 1 and 604800",
            ));
        }
        let signed_at = parse_amz_date(&amz_date)?;
        if now > signed_at + expires {
            return Err(S3Error::access_denied("Request has expired"));
        }
        if signed_at - now > 15 * 60 {
            return Err(S3Error::access_denied("Request is not valid yet"));
        }
        let (access_key, scope_date, region, service) = parse_credential(&credential)?;
        return Ok(ParsedAuth {
            access_key,
            scope_date,
            region,
            service,
            signed_headers: get("X-Amz-SignedHeaders")
                .unwrap_or_else(|| "host".into())
                .split(';')
                .map(|s| s.to_ascii_lowercase())
                .collect(),
            signature: get("X-Amz-Signature")
                .unwrap_or_default()
                .to_ascii_lowercase(),
            amz_date,
            payload_hash: get("X-Amz-Content-Sha256").unwrap_or_else(|| UNSIGNED.into()),
            presigned: true,
        });
    }

    Err(S3Error::access_denied("Anonymous access is not allowed"))
}

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Verifies the signature chain of a signed aws-chunked body, seeded by the request signature.
#[derive(Debug)]
pub struct ChunkSigner {
    key: Vec<u8>,
    amz_date: String,
    scope: String,
    prev: String,
}

impl ChunkSigner {
    pub fn new(auth: &ParsedAuth, secret: &str) -> Option<Self> {
        if !auth.payload_hash.starts_with("STREAMING-AWS4-HMAC-SHA256-PAYLOAD") {
            return None;
        }
        Some(Self {
            key: signing_key(secret, &auth.scope_date, &auth.region, &auth.service),
            amz_date: auth.amz_date.clone(),
            scope: format!(
                "{}/{}/{}/aws4_request",
                auth.scope_date, auth.region, auth.service
            ),
            prev: auth.signature.clone(),
        })
    }

    pub fn verify_chunk(&mut self, data_sha256: &str, signature: &str) -> bool {
        let to_sign = format!(
            "AWS4-HMAC-SHA256-PAYLOAD\n{}\n{}\n{}\n{EMPTY_SHA256}\n{data_sha256}",
            self.amz_date, self.scope, self.prev
        );
        let expected = hex::encode(hmac_sha256(&self.key, to_sign.as_bytes()));
        let signature = signature.to_ascii_lowercase();
        if constant_eq(expected.as_bytes(), signature.as_bytes()) {
            self.prev = expected;
            true
        } else {
            false
        }
    }
}

pub fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
    let k = hmac_sha256(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = hmac_sha256(&k, region.as_bytes());
    let k = hmac_sha256(&k, service.as_bytes());
    hmac_sha256(&k, b"aws4_request")
}

fn canonical_query(raw: &str, presigned: bool) -> String {
    let mut pairs: Vec<(String, String)> = parse_query(raw)
        .into_iter()
        .filter(|(k, _)| !(presigned && k == "X-Amz-Signature"))
        .map(|(k, v)| (uri_encode(&k, false), uri_encode(&v, false)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn canonical_headers(
    auth: &ParsedAuth,
    headers: &HeaderMap,
    accept_encoding: Option<&str>,
) -> String {
    let mut out = String::new();
    for name in &auth.signed_headers {
        if let Some(v) = accept_encoding.filter(|_| name == "accept-encoding") {
            out.push_str(&format!("accept-encoding:{v}\n"));
            continue;
        }
        let values: Vec<String> = headers
            .get_all(name.as_str())
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(|v| v.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        out.push_str(name);
        out.push(':');
        out.push_str(&values.join(","));
        out.push('\n');
    }
    out
}

pub fn verify(auth: &ParsedAuth, secret: &str, req: &RequestParts) -> S3Result<()> {
    if auth.service != "s3" {
        return Err(S3Error::access_denied(
            "Credential scope service must be s3",
        ));
    }
    if !auth.signed_headers.iter().any(|h| h == "host") {
        return Err(S3Error::access_denied("The host header must be signed"));
    }
    let query = canonical_query(req.raw_query, auth.presigned);
    // Cloudflare and other CDNs rewrite Accept-Encoding, which rclone and the AWS SDK for Go sign.
    // The header has no effect here, so the values those clients send are accepted in its place.
    let mut header_variants = vec![canonical_headers(auth, req.headers, None)];
    if auth.signed_headers.iter().any(|h| h == "accept-encoding") {
        for v in ["identity", "gzip", "gzip, deflate", "gzip, deflate, br", ""] {
            header_variants.push(canonical_headers(auth, req.headers, Some(v)));
        }
    }
    let signed = auth.signed_headers.join(";");
    let scope = format!(
        "{}/{}/{}/aws4_request",
        auth.scope_date, auth.region, auth.service
    );
    let key = signing_key(secret, &auth.scope_date, &auth.region, &auth.service);

    // Clients disagree on how strictly they percent-encode paths, so try the normalized form first
    // and fall back to the path exactly as it arrived.
    let normalized = uri_encode(&decode(req.raw_path), true);
    let candidates = [normalized.as_str(), req.raw_path];
    for (i, path) in candidates.iter().enumerate() {
        if i == 1 && candidates[0] == candidates[1] {
            break;
        }
        for headers in &header_variants {
            let canonical = format!(
                "{}\n{}\n{}\n{}\n{}\n{}",
                req.method, path, query, headers, signed, auth.payload_hash
            );
            let to_sign = format!(
                "AWS4-HMAC-SHA256\n{}\n{}\n{}",
                auth.amz_date,
                scope,
                sha256_hex(canonical.as_bytes())
            );
            let expected = hex::encode(hmac_sha256(&key, to_sign.as_bytes()));
            if constant_eq(expected.as_bytes(), auth.signature.as_bytes()) {
                return Ok(());
            }
        }
    }
    tracing::debug!(
        method = req.method,
        path = req.raw_path,
        "signature mismatch"
    );
    Err(S3Error::signature_mismatch())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    // Example "GET Object" from the AWS SigV4 S3 documentation.
    #[test]
    fn aws_doc_get_object_example() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "host",
            HeaderValue::from_static("examplebucket.s3.amazonaws.com"),
        );
        headers.insert("range", HeaderValue::from_static("bytes=0-9"));
        headers.insert(
            "x-amz-content-sha256",
            HeaderValue::from_static(
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
        );
        headers.insert("x-amz-date", HeaderValue::from_static("20130524T000000Z"));
        headers.insert(
            "authorization",
            HeaderValue::from_static(
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
            ),
        );
        let req = RequestParts {
            method: "GET",
            raw_path: "/test.txt",
            raw_query: "",
            headers: &headers,
        };
        let now = parse_amz_date("20130524T000000Z").unwrap();
        let auth = parse(&req, now).unwrap();
        assert_eq!(auth.access_key, "AKIAIOSFODNN7EXAMPLE");
        verify(&auth, "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", &req).unwrap();
    }

    #[test]
    fn survives_a_cdn_rewriting_accept_encoding() {
        let signed = |sent: &str, received: &str, range: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("host", HeaderValue::from_static("s3.example.com"));
            headers.insert("range", HeaderValue::from_static("bytes=0-9"));
            headers.insert("accept-encoding", HeaderValue::from_str(sent).unwrap());
            let mut auth = ParsedAuth {
                access_key: "AK".into(),
                scope_date: "20130524".into(),
                region: "us-east-1".into(),
                service: "s3".into(),
                signed_headers: vec!["accept-encoding".into(), "host".into(), "range".into()],
                signature: String::new(),
                amz_date: "20130524T000000Z".into(),
                payload_hash: UNSIGNED.into(),
                presigned: false,
            };
            let canonical = format!(
                "GET\n/b/k\n\n{}\naccept-encoding;host;range\n{UNSIGNED}",
                canonical_headers(&auth, &headers, None)
            );
            let to_sign = format!(
                "AWS4-HMAC-SHA256\n20130524T000000Z\n20130524/us-east-1/s3/aws4_request\n{}",
                sha256_hex(canonical.as_bytes())
            );
            let key = signing_key("secret", "20130524", "us-east-1", "s3");
            auth.signature = hex::encode(hmac_sha256(&key, to_sign.as_bytes()));
            headers.insert("accept-encoding", HeaderValue::from_str(received).unwrap());
            headers.insert("range", HeaderValue::from_str(range).unwrap());
            let req = RequestParts {
                method: "GET",
                raw_path: "/b/k",
                raw_query: "",
                headers: &headers,
            };
            verify(&auth, "secret", &req).is_ok()
        };
        assert!(signed("identity", "gzip, br", "bytes=0-9"));
        assert!(signed("gzip", "gzip, br", "bytes=0-9"));
        assert!(!signed("identity", "gzip, br", "bytes=0-99"));
    }

    #[test]
    fn aws_doc_presigned_example() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "host",
            HeaderValue::from_static("examplebucket.s3.amazonaws.com"),
        );
        let query = "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404";
        let req = RequestParts {
            method: "GET",
            raw_path: "/test.txt",
            raw_query: query,
            headers: &headers,
        };
        let now = parse_amz_date("20130524T010000Z").unwrap();
        let auth = parse(&req, now).unwrap();
        verify(&auth, "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", &req).unwrap();
    }
}
