use serde_json::Value;

#[derive(Debug, Default)]
pub struct LineSplitter {
    pending: Vec<u8>,
}

impl LineSplitter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(bytes);
        let held_cr = self.pending.last() == Some(&b'\r');
        if held_cr {
            self.pending.pop();
        }
        let normalized = normalize_newlines(&self.pending);
        let mut pieces: Vec<&[u8]> = normalized.split(|byte| *byte == b'\n').collect();
        let rest = pieces.pop().unwrap_or_default().to_vec();
        let lines = pieces
            .into_iter()
            .map(|line| String::from_utf8_lossy(line).into_owned())
            .collect();
        self.pending = rest;
        if held_cr {
            self.pending.push(b'\r');
        }
        lines
    }

    #[must_use]
    pub fn finish(self) -> Option<String> {
        let mut rest = self.pending;
        if rest.is_empty() {
            return None;
        }
        if rest.last() == Some(&b'\r') {
            rest.pop();
        }
        Some(String::from_utf8_lossy(&rest).into_owned())
    }
}

fn normalize_newlines(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' => {
                out.push(b'\n');
                if bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum DataLine {
    Skip,
    Done,
    Event(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LineError {
    #[error("an event stream line is not formatted as `key: value`")]
    Format,
    #[error("an event stream line carries malformed JSON")]
    Json,
}

pub fn data_line(line: &str) -> Result<DataLine, LineError> {
    if crate::pycompat::strip(line).is_empty() || line.starts_with(':') {
        return Ok(DataLine::Skip);
    }
    if !line.contains(": ") {
        return Err(LineError::Format);
    }
    let Some((key, after)) = line.split_once(':') else {
        return Err(LineError::Format);
    };
    let mut rest = after.chars();
    rest.next();
    let value = rest.as_str();
    if key != "data" {
        return Ok(DataLine::Skip);
    }
    let value = crate::pycompat::strip(value);
    if value == "[DONE]" {
        return Ok(DataLine::Done);
    }
    serde_json::from_str(value)
        .map(DataLine::Event)
        .map_err(|_| LineError::Json)
}
