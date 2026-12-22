use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use crate::process::{ProcessChunk, ProcessStream};
use crate::tools::ToolError;

pub(super) fn render_stream_chars(
    chunks: &[ProcessChunk],
    stream: ProcessStream,
    limit: usize,
) -> String {
    let mut bytes = Vec::new();
    for chunk in chunks.iter().filter(|chunk| chunk.stream == stream) {
        bytes.extend_from_slice(&chunk.bytes);
    }
    let text = decode_output(&bytes);
    match text.char_indices().nth(limit) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

pub(super) fn render_stream_bytes(
    chunks: &[ProcessChunk],
    stream: ProcessStream,
    limit: usize,
) -> String {
    let mut bytes = Vec::new();
    for chunk in chunks.iter().filter(|chunk| chunk.stream == stream) {
        bytes.extend_from_slice(&chunk.bytes);
    }
    bytes.truncate(limit);
    decode_output(&bytes)
}

pub(super) fn decode_output(bytes: &[u8]) -> String {
    if let Some(body) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        return String::from_utf8_lossy(body).into_owned();
    }
    if let Some(body) = bytes.strip_prefix(b"\xff\xfe") {
        return decode_utf16(body, true);
    }
    if let Some(body) = bytes.strip_prefix(b"\xfe\xff") {
        return decode_utf16(body, false);
    }
    match utf16_endianness(bytes) {
        Some(little_endian) => decode_utf16(bytes, little_endian),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(|&pair| {
        if little_endian {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        }
    });
    char::decode_utf16(units)
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn utf16_endianness(bytes: &[u8]) -> Option<bool> {
    let sampled = bytes.len().min(512) & !1;
    if sampled < 4 {
        return None;
    }
    let (mut trailing, mut leading) = (0_usize, 0_usize);
    for (index, byte) in bytes.iter().take(sampled).enumerate() {
        if *byte == 0 {
            if index.is_multiple_of(2) {
                leading += 1;
            } else {
                trailing += 1;
            }
        }
    }
    let expected = sampled / 2;
    let threshold = expected - expected / 4;
    if trailing >= threshold && leading == 0 {
        return Some(true);
    }
    (leading >= threshold && trailing == 0).then_some(false)
}

pub(super) fn read_file_window(
    path: &Path,
    cursor: u64,
    limit: usize,
    running: bool,
) -> Result<(String, u64, bool), ToolError> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((String::new(), cursor, false));
        }
        Err(error) => {
            return Err(ToolError::Execution(format!(
                "`{}` cannot be read: {error}",
                path.display()
            )));
        }
    };
    let size = file
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or_default();
    if cursor >= size {
        return Ok((String::new(), size, false));
    }
    file.seek(SeekFrom::Start(cursor)).map_err(|error| {
        ToolError::Execution(format!("`{}` cannot be read: {error}", path.display()))
    })?;
    let mut buffer = vec![0_u8; limit];
    let read = file.read(&mut buffer).map_err(|error| {
        ToolError::Execution(format!("`{}` cannot be read: {error}", path.display()))
    })?;
    buffer.truncate(read);
    if running || size > cursor.saturating_add(read as u64) {
        trim_incomplete_utf8_suffix(&mut buffer);
    }
    let next_cursor = cursor.saturating_add(buffer.len() as u64);
    Ok((decode_output(&buffer), next_cursor, size > next_cursor))
}

fn utf8_sequence_length(lead: u8) -> Option<usize> {
    match lead {
        0x00..=0x7f => Some(1),
        0xc0..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf7 => Some(4),
        _ => None,
    }
}

fn trim_incomplete_utf8_suffix(buffer: &mut Vec<u8>) {
    for back in 1..=buffer.len().min(4) {
        let byte = buffer[buffer.len() - back];
        if (0x80..0xc0).contains(&byte) {
            continue;
        }
        if utf8_sequence_length(byte).is_some_and(|expected| back < expected) {
            buffer.truncate(buffer.len() - back);
        }
        return;
    }
}

pub(super) fn skip_utf8_continuation_prefix(path: &Path, cursor: u64) -> u64 {
    if cursor == 0 {
        return cursor;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return cursor;
    };
    if file.seek(SeekFrom::Start(cursor)).is_err() {
        return cursor;
    }
    let mut prefix = [0_u8; 3];
    let Ok(read) = file.read(&mut prefix) else {
        return cursor;
    };
    for (index, byte) in prefix[..read].iter().enumerate() {
        if (0x80..0xc0).contains(byte) {
            continue;
        }
        return cursor.saturating_add(index as u64);
    }
    cursor.saturating_add(read as u64)
}
