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
pub const BLOCK_BYTES: usize = 1024 * 1024;

fn is_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_delimiter(byte: u8) -> bool {
    is_ws(byte) || matches!(byte, b'{' | b'[' | b'"' | b'}' | b']' | b',' | b':')
}

const LOW_BITS: u64 = 0x0101_0101_0101_0101;

/// The high bit of each byte of `word` that equals `byte`, without carries
/// between bytes.
fn matches_byte(word: u64, byte: u8) -> u64 {
    const LOW7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let x = word ^ (LOW_BITS * u64::from(byte));
    !(((x & LOW7) + LOW7) | x | LOW7)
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
        while let Some(word) = record.get(self.offset..self.offset + 8) {
            let word: [u8; 8] = word.try_into().expect("eight bytes");
            if !self.skip_word(u64::from_le_bytes(word)) {
                for (i, &byte) in word.iter().enumerate() {
                    if self.step(byte) {
                        self.offset += i + 1;
                        return Some(self.offset);
                    }
                }
            }
            self.offset += 8;
        }
        while let Some(&byte) = record.get(self.offset) {
            self.offset += 1;
            if self.step(byte) {
                return Some(self.offset);
            }
        }
        None
    }

    /// Advance the state over one byte; `true` when it ends the record.
    fn step(&mut self, byte: u8) -> bool {
        if self.in_string {
            if self.escaped {
                self.escaped = false;
            } else if byte == b'\\' {
                self.escaped = true;
            } else if byte == b'"' {
                self.in_string = false;
                return self.depth == 0;
            }
            return false;
        }
        match byte {
            b'"' => self.in_string = true,
            b'{' | b'[' => self.depth += 1,
            b'}' | b']' => {
                self.depth -= 1;
                return self.depth == 0;
            }
            _ => {}
        }
        false
    }

    /// Advance over eight bytes at once when they hold no backslash and
    /// cannot end the record: string state follows the parity of quotes,
    /// and brackets outside strings change the depth. Returns `false` to
    /// leave the word to `step`.
    fn skip_word(&mut self, word: u64) -> bool {
        if self.escaped || matches_byte(word, b'\\') != 0 {
            return false;
        }
        // Bit 8*i is set when byte i is a quote; a prefix XOR makes it the
        // string state after byte i.
        let mut inside = matches_byte(word, b'"') >> 7;
        inside ^= inside << 8;
        inside ^= inside << 16;
        inside ^= inside << 32;
        if self.in_string {
            inside ^= LOW_BITS;
        }
        let outside = !inside & LOW_BITS;
        // Setting bit 5 maps `[` to `{` and `]` to `}` and no other byte to either.
        let folded = word | (LOW_BITS * 0x20);
        let opens = (matches_byte(folded, b'{') >> 7 & outside).count_ones() as usize;
        let closes = (matches_byte(folded, b'}') >> 7 & outside).count_ones() as usize;
        if closes >= self.depth {
            return false;
        }
        self.depth = self.depth + opens - closes;
        self.in_string = inside >> 56 != 0;
        true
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
    pub read_bytes: usize,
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

    /// Hand off complete records from the current read, keeping its partial tail.
    pub fn next_block(&mut self) -> io::Result<Option<(usize, Vec<u8>)>> {
        let Some((line, record)) = self.next_record()? else {
            return Ok(None);
        };
        let len = record.len();
        let start = self.pos - len;
        let first_end = self.pos;
        let mut cut = first_end;
        let mut pos = cut;
        while pos < self.end {
            while pos < self.end && is_ws(self.block[pos]) {
                pos += 1;
            }
            if pos == self.end {
                break;
            }
            let first = self.block[pos];
            let mut scan = Scan {
                in_string: first == b'"',
                offset: usize::from(first == b'"'),
                ..Scan::default()
            };
            let record = &self.block[pos..self.end];
            let len = if matches!(first, b'{' | b'[' | b'"') {
                scan.container(record)
            } else {
                scan.scalar(record)
            };
            let Some(len) = len else { break };
            pos += len;
            cut = pos;
        }
        self.line += count_newlines(&self.block[first_end..cut]);
        let mut block =
            std::mem::replace(&mut self.block, vec![0; BLOCK_BYTES.max(self.end - cut)]);
        self.end -= cut;
        self.block[..self.end].copy_from_slice(&block[cut..cut + self.end]);
        self.pos = 0;
        block.truncate(cut);
        block.drain(..start);
        Ok(Some((line, block)))
    }

    fn with_block_bytes(reader: R, limit: usize, block_bytes: usize) -> Self {
        Self {
            read_bytes: 0,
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
        self.read_bytes = self.read_bytes.saturating_add(read);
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

impl Records<io::Empty> {
    pub fn from_block((line, block): (usize, Vec<u8>), limit: usize) -> Self {
        Self {
            read_bytes: 0,
            end: block.len(),
            block,
            line,
            limit,
            reader: io::empty(),
            pos: 0,
            eof: true,
        }
    }
}

fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

#[cfg(test)]
#[path = "records_tests.rs"]
mod tests;
