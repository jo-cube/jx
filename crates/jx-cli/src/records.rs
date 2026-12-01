//! Frames a byte stream into JSON value records over an owned block.
//!
//! A record is one NDJSON line, pretty-printed multi-line document, or
//! concatenated value. Boundaries are found with bulk slice searches over the
//! block; records are returned as slices of it, never copied one by one.
//! A record that crosses the end of the block moves to the start of the next
//! fill; a record larger than the block grows it, up to the record limit.

use std::io::{self, Read};

/// Initial block size. A record larger than the block grows it, up to the
/// record limit.
const BLOCK_BYTES: usize = 1024 * 1024;

fn is_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_delimiter(byte: u8) -> bool {
    is_ws(byte) || matches!(byte, b'{' | b'[' | b'"' | b'}' | b']' | b',' | b':')
}

/// Resumable scan state of the record that starts at `Records::pos`.
#[derive(Default)]
struct Scan {
    /// Offset into the record of the next byte to inspect.
    offset: usize,
    depth: usize,
    in_string: bool,
    escaped: bool,
}

impl Scan {
    /// Advance over `record` (the record's bytes available so far) and return
    /// the record's length once its last byte is present.
    fn container(&mut self, record: &[u8]) -> Option<usize> {
        loop {
            if self.escaped {
                if self.offset == record.len() {
                    return None;
                }
                self.offset += 1;
                self.escaped = false;
            }
            let rest = &record[self.offset..];
            if self.in_string {
                let Some(at) = rest.iter().position(|&b| matches!(b, b'"' | b'\\')) else {
                    self.offset = record.len();
                    return None;
                };
                self.offset += at + 1;
                if rest[at] == b'\\' {
                    self.escaped = true;
                } else {
                    self.in_string = false;
                    if self.depth == 0 {
                        return Some(self.offset);
                    }
                }
            } else {
                let Some(at) = rest
                    .iter()
                    .position(|&b| matches!(b, b'"' | b'{' | b'[' | b'}' | b']'))
                else {
                    self.offset = record.len();
                    return None;
                };
                self.offset += at + 1;
                match rest[at] {
                    b'"' => self.in_string = true,
                    b'{' | b'[' => self.depth += 1,
                    _ => {
                        self.depth -= 1;
                        if self.depth == 0 {
                            return Some(self.offset);
                        }
                    }
                }
            }
        }
    }

    /// A scalar (number, literal or unexpected token) ends before the next
    /// delimiter; a lone `}`, `]`, `,` or `:` is a one-byte record.
    fn scalar(&mut self, record: &[u8]) -> Option<usize> {
        if matches!(record[0], b'}' | b']' | b',' | b':') {
            return Some(1);
        }
        let from = self.offset.max(1);
        match record[from..].iter().position(|&b| is_delimiter(b)) {
            Some(at) => Some(from + at),
            None => {
                self.offset = record.len();
                None
            }
        }
    }
}

fn exceeds_limit(line: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("line {line}: record exceeds --max-record-bytes"),
    )
}

pub struct Records<R> {
    reader: R,
    block: Vec<u8>,
    /// Start of unconsumed bytes in `block`.
    pos: usize,
    /// End of filled bytes in `block`.
    end: usize,
    eof: bool,
    limit: usize,
    /// 1-based line number at `pos`.
    line: usize,
}

impl<R: Read> Records<R> {
    pub fn new(reader: R, limit: usize) -> Self {
        Self::with_block_bytes(reader, limit, BLOCK_BYTES)
    }

    fn with_block_bytes(reader: R, limit: usize, block_bytes: usize) -> Self {
        Self {
            reader,
            block: vec![0; block_bytes.max(1)],
            pos: 0,
            end: 0,
            eof: false,
            limit,
            line: 1,
        }
    }

    /// Move unconsumed bytes to the start of the block, grow it when they fill
    /// it, and read more. Returns `false` at end of input.
    fn fill(&mut self) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        self.block.copy_within(self.pos..self.end, 0);
        self.end -= self.pos;
        self.pos = 0;
        if self.end == self.block.len() {
            let grown = (self.block.len() * 2).min(self.limit.saturating_add(1));
            self.block.resize(grown.max(self.end + 1), 0);
        }
        let read = self
            .reader
            .read(&mut self.block[self.end..])
            .map_err(|error| {
                io::Error::new(error.kind(), format!("line {}: {error}", self.line))
            })?;
        self.end += read;
        self.eof = read == 0;
        Ok(read > 0)
    }

    /// Skip whitespace before the next record, bounding each run of
    /// non-newline whitespace by the record limit. Returns `false` at EOF.
    fn skip_whitespace(&mut self) -> io::Result<bool> {
        let mut gap = 0usize;
        loop {
            while self.pos < self.end {
                match self.block[self.pos] {
                    b'\n' => {
                        self.line += 1;
                        gap = 0;
                    }
                    b' ' | b'\t' | b'\r' => {
                        gap += 1;
                        if gap > self.limit {
                            return Err(exceeds_limit(self.line));
                        }
                    }
                    _ => return Ok(true),
                }
                self.pos += 1;
            }
            if !self.fill()? {
                return Ok(false);
            }
        }
    }

    /// Return the next record and its 1-based starting line, or `None` at the
    /// end of input. Errors carry a `line N: ` prefix.
    pub fn next_record(&mut self) -> io::Result<Option<(usize, &[u8])>> {
        if !self.skip_whitespace()? {
            return Ok(None);
        }
        let first = self.block[self.pos];
        let scalar = !matches!(first, b'{' | b'[' | b'"');
        // A string record is scanned as a container whose opening quote is
        // already consumed at depth zero.
        let mut scan = Scan {
            in_string: first == b'"',
            offset: usize::from(first == b'"'),
            ..Scan::default()
        };
        let len = loop {
            let record = &self.block[self.pos..self.end];
            let found = if scalar {
                scan.scalar(record)
            } else {
                scan.container(record)
            };
            if let Some(len) = found {
                break len;
            }
            if record.len() > self.limit {
                break record.len();
            }
            if !self.fill()? {
                break self.end - self.pos;
            }
        };
        let start_line = self.line;
        if len > self.limit {
            let newlines = count_newlines(&self.block[self.pos..self.pos + self.limit]);
            return Err(exceeds_limit(start_line + newlines));
        }
        let record = &self.block[self.pos..self.pos + len];
        self.line += count_newlines(record);
        self.pos += len;
        Ok(Some((start_line, record)))
    }
}

fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

#[cfg(test)]
#[path = "records_tests.rs"]
mod tests;
