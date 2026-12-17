use std::io::Read;

use axum::http::{header, HeaderMap};

const MAX_DECODED_BYTES: usize = 128 * 1024 * 1024;

fn read_limited<R: Read>(reader: R, encoding: &str) -> Result<Vec<u8>, String> {
    let mut limited = reader.take(MAX_DECODED_BYTES as u64 + 1);
    let mut output = Vec::new();
    limited
        .read_to_end(&mut output)
        .map_err(|error| format!("failed to decode {encoding} request body: {error}"))?;
    if output.len() > MAX_DECODED_BYTES {
        return Err(format!("decoded {encoding} request body exceeds size limit"));
    }
    Ok(output)
}

/// Decode a request body according to `Content-Encoding` (gzip, deflate, zstd).
/// Identity/absent leaves bytes untouched.
pub fn decode_request_body(headers: &HeaderMap, body: &[u8]) -> Result<Vec<u8>, String> {
    let encoding_header = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();
    if encoding_header.is_empty() || body.is_empty() {
        return Ok(body.to_vec());
    }
    let encodings: Vec<String> = encoding_header
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty() && part != "identity")
        .collect();
    let mut data = body.to_vec();
    for encoding in encodings.iter().rev() {
        data = match encoding.as_str() {
            "gzip" | "x-gzip" => read_limited(flate2::read::GzDecoder::new(data.as_slice()), encoding)?,
            "deflate" => read_limited(flate2::read::ZlibDecoder::new(data.as_slice()), encoding)
                .or_else(|_| read_limited(flate2::read::DeflateDecoder::new(data.as_slice()), encoding))?,
            "zstd" => {
                let decoder = zstd::stream::read::Decoder::new(data.as_slice())
                    .map_err(|error| format!("failed to decode zstd request body: {error}"))?;
                read_limited(decoder, encoding)?
            }
            other => return Err(format!("unsupported content-encoding: {other}")),
        };
    }
    Ok(data)
}
