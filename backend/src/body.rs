use std::sync::{Arc, Mutex};

use bytes::{Buf, Bytes, BytesMut};
use futures::{Stream, StreamExt};
use md5::{Digest as _, Md5};
use sha2::Sha256;

use crate::{drive::ByteStream, sigv4::ChunkSigner};

fn io_err(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.into())
}

/// Strips aws-chunked framing (`<hex-size>[;chunk-signature=..]\r\n<data>\r\n ... 0\r\n<trailers>\r\n`).
/// With a signer, every chunk's signature is checked; a bad one fails the stream before the
/// upload is committed.
pub fn decode_aws_chunked(input: ByteStream, signer: Option<ChunkSigner>) -> ByteStream {
    Box::pin(async_stream::try_stream! {
        let mut input = input;
        let mut signer = signer;
        let mut buf = BytesMut::new();
        let mut eof = false;
        loop {
            let header_end = loop {
                if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                    break pos;
                }
                if eof || buf.len() > 4096 {
                    Err(io_err("malformed aws-chunked header"))?;
                }
                match input.next().await {
                    Some(chunk) => buf.extend_from_slice(&chunk?),
                    None => eof = true,
                }
            };
            let line = String::from_utf8_lossy(&buf[..header_end]).into_owned();
            buf.advance(header_end + 2);
            let mut fields = line.split(';');
            let size_hex = fields.next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_hex, 16).map_err(|_| io_err("bad aws-chunked size"))?;
            let chunk_sig = fields
                .find_map(|f| f.trim().strip_prefix("chunk-signature="))
                .map(str::to_string);
            let mut sha = signer.is_some().then(Sha256::new);
            let mut remaining = size;
            loop {
                if remaining > 0 && buf.is_empty() {
                    match input.next().await {
                        Some(chunk) => buf.extend_from_slice(&chunk?),
                        None => Err(io_err("truncated aws-chunked body"))?,
                    }
                    continue;
                }
                let take = remaining.min(buf.len());
                remaining -= take;
                let piece = buf.split_to(take).freeze();
                if let Some(h) = sha.as_mut() {
                    sha2::Digest::update(h, &piece);
                }
                // Checked before the chunk's last bytes go out: consumers stop polling once they
                // have the full length, so a check after the final yield might never run.
                if remaining == 0
                    && let (Some(signer), Some(h)) = (signer.as_mut(), sha.take())
                {
                    let digest = hex::encode(sha2::Digest::finalize(h));
                    let valid = chunk_sig
                        .as_deref()
                        .is_some_and(|sig| signer.verify_chunk(&digest, sig));
                    if !valid {
                        Err(io_err("SignatureDoesNotMatch: aws-chunked chunk signature is invalid"))?;
                    }
                }
                if !piece.is_empty() {
                    yield piece;
                }
                if remaining == 0 {
                    break;
                }
            }
            if size == 0 {
                break;
            }
            while buf.len() < 2 {
                match input.next().await {
                    Some(chunk) => buf.extend_from_slice(&chunk?),
                    None => Err(io_err("truncated aws-chunked body"))?,
                }
            }
            if &buf[..2] != b"\r\n" {
                Err(io_err("missing CRLF after aws-chunked data"))?;
            }
            buf.advance(2);
        }
        // Trailing checksum headers, if any, are drained and ignored.
        while input.next().await.is_some() {}
    })
}

#[derive(Default)]
pub struct Digests {
    pub md5: String,
    pub size: u64,
}

/// Wraps a body stream, hashing it as it flows. Fails the stream on a SHA-256 mismatch or a length
/// mismatch so the upstream upload aborts instead of committing bad data.
pub fn hashing(
    input: ByteStream,
    expected_len: u64,
    expected_sha256: Option<String>,
) -> (ByteStream, Arc<Mutex<Digests>>) {
    let out = Arc::new(Mutex::new(Digests::default()));
    let sink = out.clone();
    let stream = async_stream::try_stream! {
        let mut input = input;
        let mut md5 = Md5::new();
        let mut sha = expected_sha256.as_ref().map(|_| Sha256::new());
        let mut total = 0u64;
        while let Some(chunk) = input.next().await {
            let chunk: Bytes = chunk?;
            total += chunk.len() as u64;
            if total > expected_len {
                Err(io_err("request body is longer than Content-Length"))?;
            }
            md5.update(&chunk);
            if let Some(sha) = sha.as_mut() {
                sha2::Digest::update(sha, &chunk);
            }
            if total == expected_len {
                if let (Some(sha), Some(expected)) = (sha.take(), expected_sha256.as_ref())
                    && hex::encode(sha2::Digest::finalize(sha)) != *expected {
                        Err(io_err("XAmzContentSHA256Mismatch"))?;
                    }
                let mut d = sink.lock().unwrap();
                d.md5 = hex::encode(md5.clone().finalize());
                d.size = total;
            }
            yield chunk;
        }
        if total != expected_len {
            Err(io_err("request body is shorter than Content-Length"))?;
        }
        if expected_len == 0 {
            if let (Some(sha), Some(expected)) = (sha.take(), expected_sha256.as_ref())
                && hex::encode(sha2::Digest::finalize(sha)) != *expected {
                    Err(io_err("XAmzContentSHA256Mismatch"))?;
                }
            let mut d = sink.lock().unwrap();
            d.md5 = hex::encode(md5.finalize());
        }
    };
    (Box::pin(stream), out)
}

pub fn from_axum(body: axum::body::Body) -> ByteStream {
    Box::pin(
        body.into_data_stream()
            .map(|r| r.map_err(std::io::Error::other)),
    )
}

pub fn concat(
    streams: impl Stream<Item = std::io::Result<ByteStream>> + Send + 'static,
) -> ByteStream {
    Box::pin(
        streams
            .map(|r| match r {
                Ok(s) => s,
                Err(e) => Box::pin(futures::stream::once(async move { Err(e) })) as ByteStream,
            })
            .flatten(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::TryStreamExt;

    #[tokio::test]
    async fn decodes_chunked_with_signatures_and_trailer() {
        let raw = b"5;chunk-signature=abc\r\nhello\r\n6;chunk-signature=def\r\n world\r\n0;chunk-signature=xyz\r\nx-amz-checksum-crc32:AAAA\r\n\r\n";
        let parts: Vec<std::io::Result<Bytes>> = raw
            .chunks(7)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();
        let decoded = decode_aws_chunked(Box::pin(futures::stream::iter(parts)), None);
        let out: Vec<Bytes> = decoded.try_collect().await.unwrap();
        assert_eq!(out.concat(), b"hello world");
    }

    // "Signature Calculations for the Authorization Header: Transferring Payload in Multiple Chunks"
    // example from the AWS SigV4 documentation.
    fn aws_doc_chunked(tamper: bool) -> (ByteStream, ChunkSigner) {
        use crate::sigv4::{ChunkSigner, RequestParts, parse, verify};
        use axum::http::{HeaderMap, HeaderValue};
        let mut headers = HeaderMap::new();
        for (k, v) in [
            ("host", "s3.amazonaws.com"),
            ("x-amz-date", "20130524T000000Z"),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ("content-encoding", "aws-chunked"),
            ("x-amz-decoded-content-length", "66560"),
            ("x-amz-content-sha256", "STREAMING-AWS4-HMAC-SHA256-PAYLOAD"),
            ("content-length", "66824"),
            (
                "authorization",
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,SignedHeaders=content-encoding;content-length;host;x-amz-content-sha256;x-amz-date;x-amz-decoded-content-length;x-amz-storage-class,Signature=4f232c4386841ef735655705268965c44a0e4690baa4adea153f7db9fa80a0a9",
            ),
        ] {
            headers.insert(k, HeaderValue::from_static(v));
        }
        let req = RequestParts {
            method: "PUT",
            raw_path: "/examplebucket/chunkObject.txt",
            raw_query: "",
            headers: &headers,
        };
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let auth = parse(&req, 1369353600).unwrap();
        verify(&auth, secret, &req).unwrap();
        let signer = ChunkSigner::new(&auth, secret).unwrap();

        let mut raw = Vec::new();
        raw.extend_from_slice(b"10000;chunk-signature=ad80c730a21e5b8d04586a2213dd63b9a0e99e0e2307b0ade35a65485a288648\r\n");
        raw.extend(std::iter::repeat_n(b'a', 65536));
        raw.extend_from_slice(b"\r\n400;chunk-signature=0055627c9e194cb4542bae2aa5492e3c1575bbb81b612b7d234b86a503ef5497\r\n");
        raw.extend(std::iter::repeat_n(if tamper { b'b' } else { b'a' }, 1024));
        raw.extend_from_slice(b"\r\n0;chunk-signature=b6c6ea8a5354eaf15b3cb7646744f4275b71ea724fed81ceb9323e279d449df9\r\n\r\n");
        let parts: Vec<std::io::Result<Bytes>> = raw
            .chunks(4000)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();
        (Box::pin(futures::stream::iter(parts)), signer)
    }

    #[tokio::test]
    async fn verifies_chunk_signatures() {
        let (raw, signer) = aws_doc_chunked(false);
        let out: Vec<Bytes> = decode_aws_chunked(raw, Some(signer)).try_collect().await.unwrap();
        assert_eq!(out.concat().len(), 66560);

        let (raw, signer) = aws_doc_chunked(true);
        let (stream, _) = hashing(decode_aws_chunked(raw, Some(signer)), 66560, None);
        assert!(stream.try_collect::<Vec<_>>().await.is_err());
    }

    #[tokio::test]
    async fn hashing_rejects_bad_sha() {
        let body: ByteStream =
            Box::pin(futures::stream::iter(vec![Ok(Bytes::from_static(b"abc"))]));
        let (s, _) = hashing(body, 3, Some("00".into()));
        assert!(s.try_collect::<Vec<_>>().await.is_err());

        let (s, _) = hashing(Box::pin(futures::stream::empty()), 0, Some("00".into()));
        assert!(s.try_collect::<Vec<_>>().await.is_err());
    }
}
