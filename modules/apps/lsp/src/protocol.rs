//! LSP message framing, position encodings, and local file URIs.
use std::{
    fmt::Write as _,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use folio_ide::{Position, PositionEncoding, Range};
use serde_json::{Value, json};

use super::LspError;

pub(super) type Output = Arc<Mutex<io::Stdout>>;

pub(super) fn send(output: &Output, value: &Value) -> Result<(), LspError> {
    let started = std::time::Instant::now();
    let bytes = serde_json::to_vec(value).map_err(|error| LspError::Protocol(error.to_string()))?;
    let serialize_us = started.elapsed().as_micros();
    let lock_started = std::time::Instant::now();
    let mut stream = output
        .lock()
        .map_err(|_poisoned| LspError::Protocol("stdout lock poisoned".into()))?;
    let output_wait_us = lock_started.elapsed().as_micros();
    let write_started = std::time::Instant::now();
    write!(stream, "Content-Length: {}\r\n\r\n", bytes.len())?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    drop(stream);
    tracing::trace!(id = ?value.get("id"), method = value.get("method").and_then(|method| method.as_str()),
        bytes = bytes.len(), serialize_us, output_wait_us,
        write_us = write_started.elapsed().as_micros(), "sent LSP message");
    Ok(())
}

pub(super) fn read_message(reader: &mut impl BufRead) -> Result<Option<Value>, LspError> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return if length.is_none() {
                Ok(None)
            } else {
                Err(LspError::Protocol("incomplete LSP header".into()))
            };
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("Content-Length")
        {
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_poisoned| LspError::Protocol("invalid Content-Length".into()))?,
            );
        }
    }
    let length = length.ok_or_else(|| LspError::Protocol("missing Content-Length".into()))?;
    if length > 16 * 1024 * 1024 {
        return Err(LspError::Protocol("LSP message exceeds 16 MiB".into()));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| LspError::Protocol(error.to_string()))
}

pub(super) fn negotiate_encoding(params: &Value) -> PositionEncoding {
    let encodings = params["capabilities"]["general"]["positionEncodings"].as_array();
    if encodings.is_some_and(|items| items.iter().any(|item| item.as_str() == Some("utf-8"))) {
        PositionEncoding::Utf8
    } else {
        PositionEncoding::Utf16
    }
}

pub(super) fn parse_position(value: &Value) -> Option<Position> {
    Some(Position {
        line: u32::try_from(value["line"].as_u64()?).ok()?,
        character: u32::try_from(value["character"].as_u64()?).ok()?,
    })
}

pub(super) fn parse_range(value: &Value) -> Option<Range> {
    Some(Range {
        start: parse_position(&value["start"])?,
        end: parse_position(&value["end"])?,
    })
}

pub(super) fn range_json(range: Range) -> Value {
    json!({"start":{"line":range.start.line,"character":range.start.character},"end":{"line":range.end.line,"character":range.end.character}})
}

pub(super) fn uri_to_path(uri: &str) -> Option<PathBuf> {
    canonical_or_parent(&file_uri_path(uri)?)
}

/// Decode the client spelling independently of the current filesystem.
pub(super) fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file://")?;
    let decoded = percent_decode(encoded)?;
    #[cfg(windows)]
    {
        let path = decoded
            .strip_prefix('/')
            .unwrap_or(&decoded)
            .replace('/', "\\");
        Some(path.into())
    }
    #[cfg(not(windows))]
    {
        Some(decoded.into())
    }
}

pub(super) fn canonical_or_parent(path: &Path) -> Option<PathBuf> {
    folio_project_resolve::io::canonical_allow_missing(path).ok()
}

/// Compare the logical path sent by a client with the path used for registration.
/// Keep canonical paths untouched for filesystem access and document identity.
pub(super) fn client_path(path: &Path) -> &Path {
    #[cfg(windows)]
    if let Some(plain) = path
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix("//?/")))
    {
        return Path::new(plain);
    }
    path
}

pub(super) fn path_to_uri(path: &Path) -> String {
    let path = client_path(path).to_string_lossy().replace('\\', "/");
    let prefix = if path.starts_with('/') {
        "file://"
    } else {
        "file:///"
    };
    let mut result = prefix.to_owned();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b':' | b'-' | b'_' | b'.' | b'~') {
            result.push(byte as char);
        } else {
            write!(result, "%{byte:02X}").expect("formatting into String cannot fail");
        }
    }
    result
}

pub(super) fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let source = text.as_bytes();
    let mut index = 0;
    while index < source.len() {
        if source[index] == b'%' {
            let hex = source.get(index + 1..index + 3)?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            index += 3;
        } else {
            bytes.push(source[index]);
            index += 1;
        }
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests;
