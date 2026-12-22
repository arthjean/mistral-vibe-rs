use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use crate::sync::lock;

#[cfg(test)]
mod console_tests;

const CURSOR_POSITION_REQUEST: &[u8] = b"\x1b[6n";
const CURSOR_POSITION_REPORT: &[u8] = b"\x1b[1;1R";

const HOST_MODES: [&[u8]; 4] = [
    b"\x1b[?9001h",
    b"\x1b[?9001l",
    b"\x1b[?1004h",
    b"\x1b[?1004l",
];

const PROLOGUE: [&[u8]; 2] = [b"\x1b[m", b"\x1b[?25h"];

const MAX_SEQUENCE: usize = 4096;

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

#[must_use]
pub fn pseudoconsole_streams(
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
) -> (Box<dyn Read + Send>, Box<dyn Write + Send>) {
    if !cfg!(windows) {
        return (reader, writer);
    }
    let shared: SharedWriter = Arc::new(Mutex::new(writer));
    (
        Box::new(ConsoleReader::new(reader, Arc::clone(&shared))),
        Box::new(ConsoleWriter(shared)),
    )
}

struct ConsoleReader {
    inner: Box<dyn Read + Send>,
    writer: SharedWriter,
    pending: Vec<u8>,
    ready: VecDeque<u8>,
    started: bool,
}

impl ConsoleReader {
    fn new(inner: Box<dyn Read + Send>, writer: SharedWriter) -> Self {
        Self {
            inner,
            writer,
            pending: Vec::new(),
            ready: VecDeque::new(),
            started: false,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.pending.is_empty() {
                if byte == 0x1b {
                    self.pending.push(byte);
                } else {
                    self.started = true;
                    self.ready.push_back(byte);
                }
                continue;
            }
            self.pending.push(byte);
            if sequence_complete(&self.pending) {
                let sequence = std::mem::take(&mut self.pending);
                self.settle(&sequence);
            } else if self.pending.len() > MAX_SEQUENCE {
                self.started = true;
                self.ready.extend(self.pending.drain(..));
            }
        }
    }

    fn settle(&mut self, sequence: &[u8]) {
        if sequence == CURSOR_POSITION_REQUEST {
            self.answer();
            return;
        }
        if HOST_MODES.contains(&sequence) {
            return;
        }
        let title = sequence.starts_with(b"\x1b]0;");
        if !self.started && (title || PROLOGUE.contains(&sequence)) {
            return;
        }
        self.started = true;
        self.ready.extend(sequence);
    }

    fn answer(&self) {
        let mut writer = lock(&self.writer);
        let _ = writer
            .write_all(CURSOR_POSITION_REPORT)
            .and_then(|()| writer.flush());
    }
}

fn sequence_complete(sequence: &[u8]) -> bool {
    match sequence.get(1) {
        None => false,
        Some(b'[') => {
            sequence.len() > 2
                && sequence
                    .last()
                    .is_some_and(|byte| (0x40..=0x7e).contains(byte))
        }
        Some(b']') => {
            sequence.ends_with(b"\x07") || sequence.len() > 3 && sequence.ends_with(b"\x1b\\")
        }
        Some(_) => true,
    }
}

impl Read for ConsoleReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut chunk = vec![0_u8; buffer.len().max(1)];
        while self.ready.is_empty() {
            let read = self.inner.read(&mut chunk)?;
            if read == 0 {
                self.ready.extend(self.pending.drain(..));
                break;
            }
            self.feed(chunk.get(..read).unwrap_or_default());
        }
        let count = buffer.len().min(self.ready.len());
        for (slot, byte) in buffer.iter_mut().zip(self.ready.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }
}

struct ConsoleWriter(SharedWriter);

impl Write for ConsoleWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        lock(&self.0).write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        lock(&self.0).flush()
    }
}
