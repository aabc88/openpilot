use crate::route::RequestError;
use std::io::{self, Read};

const LIMIT_ERROR: &str = "decompressed response exceeds limit";

fn read_bounded(reader: impl Read, max_body: u64) -> io::Result<Vec<u8>> {
    let mut decoded = Vec::new();
    reader
        .take(max_body.saturating_add(1))
        .read_to_end(&mut decoded)?;
    if decoded.len() as u64 > max_body {
        return Err(io::Error::new(io::ErrorKind::InvalidData, LIMIT_ERROR));
    }
    Ok(decoded)
}

fn is_limit_error(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::InvalidData && error.to_string() == LIMIT_ERROR
}

pub(super) fn decompress(
    mut bytes: Vec<u8>,
    encoding: &str,
    max_body: u64,
) -> io::Result<Vec<u8>> {
    if matches!(encoding, "gzip" | "br") {
        return Ok(bytes);
    }
    let lower = encoding.to_lowercase();
    let modes: Vec<_> = lower.split(',').map(str::trim).collect();
    if !modes
        .iter()
        .any(|mode| matches!(*mode, "gzip" | "x-gzip" | "br" | "deflate"))
    {
        return Ok(bytes);
    }
    if modes.len() > 5 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many content encodings",
        ));
    }
    for mode in modes.into_iter().rev() {
        bytes = match mode {
            "gzip" | "x-gzip" => read_bounded(
                flate2::read::MultiGzDecoder::new(bytes.as_slice()),
                max_body,
            )?,
            "br" => read_bounded(
                brotli_decompressor::Decompressor::new(bytes.as_slice(), 4096),
                max_body,
            )?,
            _ => match read_bounded(flate2::read::ZlibDecoder::new(bytes.as_slice()), max_body) {
                Ok(decoded) => decoded,
                Err(error) if is_limit_error(&error) => return Err(error),
                Err(_) => read_bounded(
                    flate2::read::DeflateDecoder::new(bytes.as_slice()),
                    max_body,
                )?,
            },
        };
    }
    Ok(bytes)
}

pub(super) fn body_json(
    bytes: &[u8],
    content_type: &str,
    fallback: &str,
) -> Result<serde_json::Value, RequestError> {
    let specified = content_type.contains("text")
        || content_type.contains("application/json")
        || content_type.split(';').skip(1).any(|item| {
            item.trim()
                .split_once('=')
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("charset"))
        });
    if !specified && bytes.len() > 3 {
        if let Some(encoding) = json_encoding(bytes) {
            match charset_norm::codecs::decode(
                bytes,
                encoding,
                charset_norm::codecs::Errors::Strict,
            ) {
                Ok(text) => return serde_json::from_str(&text).map_err(RequestError::from),
                Err(charset_norm::codecs::DecodeError::Invalid) => {}
                Err(charset_norm::codecs::DecodeError::Unknown) => {
                    return Err(RequestError::Transport("JSON encoding unavailable".into()))
                }
            }
        }
    }
    serde_json::from_str(fallback).map_err(RequestError::from)
}

fn json_encoding(bytes: &[u8]) -> Option<&'static str> {
    let first = bytes.get(..4)?;
    if first.starts_with(b"\x00\x00\xfe\xff") || first.starts_with(b"\xff\xfe\x00\x00") {
        return Some("utf-32");
    }
    if first.starts_with(b"\xef\xbb\xbf") {
        return Some("utf-8-sig");
    }
    if first.starts_with(b"\xff\xfe") || first.starts_with(b"\xfe\xff") {
        return Some("utf-16");
    }
    match first.iter().filter(|&&byte| byte == 0).count() {
        0 => Some("utf-8"),
        2 if first[0] == 0 && first[2] == 0 => Some("utf-16-be"),
        2 if first[1] == 0 && first[3] == 0 => Some("utf-16-le"),
        3 if first[..3] == [0, 0, 0] => Some("utf-32-be"),
        3 if first[1..] == [0, 0, 0] => Some("utf-32-le"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{
        write::{DeflateEncoder, GzEncoder, ZlibEncoder},
        Compression,
    };
    use std::io::Write;

    fn gzip_bytes(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn zlib_bytes(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn raw_deflate_bytes(data: &[u8]) -> Vec<u8> {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn decompress_allows_payloads_up_to_limit() {
        let payload = vec![b'a'; 128];
        assert_eq!(
            decompress(gzip_bytes(&payload), "x-gzip", 128).unwrap(),
            payload
        );
        assert_eq!(
            decompress(zlib_bytes(&payload), "deflate", 128).unwrap(),
            payload
        );
        assert_eq!(
            decompress(raw_deflate_bytes(&payload), "deflate", 128).unwrap(),
            payload
        );
        let chained = gzip_bytes(&zlib_bytes(&payload));
        assert_eq!(
            decompress(chained, "deflate, gzip", 128).unwrap(),
            payload
        );
    }

    #[test]
    fn decompress_rejects_gzip_and_deflate_bombs_exceeding_limit() {
        let bomb = vec![0_u8; 64 * 1024];

        let gzip_err = decompress(gzip_bytes(&bomb), "x-gzip", 1024).unwrap_err();
        assert_eq!(gzip_err.kind(), io::ErrorKind::InvalidData);
        assert!(gzip_err.to_string().contains("exceeds limit"));

        let zlib_err = decompress(zlib_bytes(&bomb), "deflate", 1024).unwrap_err();
        assert_eq!(zlib_err.kind(), io::ErrorKind::InvalidData);
        assert!(zlib_err.to_string().contains("exceeds limit"));

        let raw_err = decompress(raw_deflate_bytes(&bomb), "deflate", 1024).unwrap_err();
        assert_eq!(raw_err.kind(), io::ErrorKind::InvalidData);
        assert!(raw_err.to_string().contains("exceeds limit"));
    }
}
