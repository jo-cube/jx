//! Differential tests: the block reader against the byte-by-byte framer it
//! replaced, over generated inputs, reader capacities and block sizes.

use super::{Records, matches_byte};
use std::io::{self, BufRead, BufReader, Cursor, Read};

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn push_bounded(buffer: &mut Vec<u8>, byte: u8, limit: usize) -> io::Result<()> {
    if buffer.len() >= limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "record exceeds --max-record-bytes",
        ));
    }
    buffer.push(byte);
    Ok(())
}

/// The byte-by-byte framer this reader replaced, kept as an oracle.
/// Read one complete JSON value (NDJSON, pretty-printed multi-line, or
/// concatenated/whitespace-separated) into `buffer` without exceeding `limit`
/// bytes. Returns the 1-based starting line number, or `Ok(None)` at EOF.
fn next_value(
    reader: &mut impl BufRead,
    buffer: &mut Vec<u8>,
    limit: usize,
    line: &mut usize,
) -> io::Result<Option<usize>> {
    buffer.clear();
    // Skip leading JSON whitespace while bounding any single non-newline run so
    // pathological whitespace-only inputs cannot stream unboundedly.
    let mut gap_bytes = 0usize;
    let first = loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(None);
        }
        let mut consumed = 0;
        let mut found = None;
        for &byte in available {
            if is_ws(byte) {
                consumed += 1;
                if byte == b'\n' {
                    *line += 1;
                    gap_bytes = 0;
                } else {
                    gap_bytes += 1;
                    if gap_bytes > limit {
                        reader.consume(consumed);
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "record exceeds --max-record-bytes",
                        ));
                    }
                }
            } else {
                found = Some(byte);
                break;
            }
        }
        reader.consume(consumed);
        if let Some(byte) = found {
            break byte;
        }
    };

    let start_line = *line;
    match first {
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut in_string = false;
            let mut escaped = false;
            loop {
                let available = reader.fill_buf()?;
                if available.is_empty() {
                    return Ok(Some(start_line));
                }
                let mut consumed = 0;
                let mut done = false;
                for &byte in available {
                    if buffer.len() >= limit {
                        reader.consume(consumed);
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "record exceeds --max-record-bytes",
                        ));
                    }
                    buffer.push(byte);
                    consumed += 1;
                    if byte == b'\n' {
                        *line += 1;
                    }
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if byte == b'\\' {
                            escaped = true;
                        } else if byte == b'"' {
                            in_string = false;
                        }
                    } else {
                        match byte {
                            b'"' => in_string = true,
                            b'{' | b'[' => depth += 1,
                            b'}' | b']' => {
                                depth -= 1;
                                if depth == 0 {
                                    done = true;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                reader.consume(consumed);
                if done {
                    return Ok(Some(start_line));
                }
            }
        }
        b'"' => {
            let mut started = false;
            let mut escaped = false;
            loop {
                let available = reader.fill_buf()?;
                if available.is_empty() {
                    return Ok(Some(start_line));
                }
                let mut consumed = 0;
                let mut done = false;
                for &byte in available {
                    if buffer.len() >= limit {
                        reader.consume(consumed);
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "record exceeds --max-record-bytes",
                        ));
                    }
                    buffer.push(byte);
                    consumed += 1;
                    if byte == b'\n' {
                        *line += 1;
                    }
                    if !started {
                        started = true;
                    } else if escaped {
                        escaped = false;
                    } else if byte == b'\\' {
                        escaped = true;
                    } else if byte == b'"' {
                        done = true;
                        break;
                    }
                }
                reader.consume(consumed);
                if done {
                    return Ok(Some(start_line));
                }
            }
        }
        _ => {
            // Primitive (number, true, false, null) or unexpected leading token.
            loop {
                let available = reader.fill_buf()?;
                if available.is_empty() {
                    return Ok(Some(start_line));
                }
                let mut consumed = 0;
                let mut done = false;
                for &byte in available {
                    if !buffer.is_empty()
                        && (is_ws(byte)
                            || matches!(byte, b'{' | b'[' | b'"' | b'}' | b']' | b',' | b':'))
                    {
                        done = true;
                        break;
                    }
                    push_bounded(buffer, byte, limit)?;
                    consumed += 1;
                    if matches!(byte, b'}' | b']' | b',' | b':') {
                        done = true;
                        break;
                    }
                }
                reader.consume(consumed);
                if done {
                    return Ok(Some(start_line));
                }
            }
        }
    }
}

type Outcome = Vec<Result<(usize, Vec<u8>), String>>;

fn oracle(input: &[u8], capacity: usize, limit: usize) -> Outcome {
    let mut reader = BufReader::with_capacity(capacity, Cursor::new(input));
    let (mut buffer, mut line, mut out) = (Vec::new(), 1, Vec::new());
    loop {
        match next_value(&mut reader, &mut buffer, limit, &mut line) {
            Ok(Some(start)) => out.push(Ok((start, buffer.clone()))),
            Ok(None) => return out,
            Err(error) => {
                out.push(Err(format!("line {line}: {error}")));
                return out;
            }
        }
    }
}

/// Returns at most `capacity` bytes per read, like a pipe delivering chunks.
struct Chunked<'a> {
    data: &'a [u8],
    capacity: usize,
}

impl Read for Chunked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.capacity.min(buf.len()).min(self.data.len());
        buf[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}

fn framed(input: &[u8], capacity: usize, limit: usize, block: usize) -> Outcome {
    let reader = Chunked {
        data: input,
        capacity,
    };
    let mut records = Records::with_block_bytes(reader, limit, block);
    let mut out = Vec::new();
    loop {
        match records.next_record() {
            Ok(Some((start, bytes))) => out.push(Ok((start, bytes.to_vec()))),
            Ok(None) => return out,
            Err(error) => {
                out.push(Err(error.to_string()));
                return out;
            }
        }
    }
}

const FRAGMENTS: &[&str] = &[
    "{\"a\":1}",
    "{\"id\":\"x\",\"n\":[1,2,{\"b\":null}]}",
    "{\n  \"a\": [\n    2,\n    3\n  ]\n}",
    "[1,[2,[3,[]]]]",
    "{\"s\":\"q \\\" } ] { [ \\\\\"}",
    "\"plain\"",
    "\"esc \\\" \\\\ \\n\"",
    "\"\\\\\"",
    "\"line\nbreak\"",
    "123",
    "-4.5e-6",
    "true",
    "false",
    "null",
    "tru",
    "}",
    "]",
    ",",
    ":",
    "x",
    "{\"a\":1]",
    "[}",
    "{\"long\":\"aaaa}]]]]bbbb[[[[cccc\",\"x\":[[[[1]]]],\"y\":{\"z\":\"}}}}}}}}\"}}",
    "[\"0123456789abcdef\",[\"\\\"]]]]]]]]\",\"\\\\\"],{\"k\":[{},[],{}]}]",
    "{\"a\":{\"b\":{\"c\":{\"d\":[\"\",\"\",\"\",\"\"]}}}}{\"next\":1}",
    "\u{e9}t\u{e9}",
    "{\"u\":\"\u{65e5}\u{672c}\"}",
];

const GAPS: &[&str] = &[
    "", "", "\n", "\n", "\r\n", " ", "  \t ", "\n\n", "\t", "   \n  ",
];

/// Deterministic xorshift generator; tests stay reproducible without a dependency.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let mut inputs: Vec<Vec<u8>> = [
        "",
        " ",
        "\n\n",
        "{\"a\":1}\r\n\n{\"a\":null}\n{\n  \"a\": [\n    2,\n    3\n  ]\n}",
        "{\"a\":1}{\"b\":2}[3]\"s\"4 5\n",
        "1,2:3",
        "{\"open\": [1, 2",
        "{\"a\":1}\n{\"unterminated\":\"str\\",
        "\"open string \\\"",
        "        ",
        "  \n  \n  \n        x",
        "12345678901234567890",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for _ in 0..240 {
        let mut input = Vec::new();
        for _ in 0..1 + rng.below(6) {
            input.extend_from_slice(GAPS[rng.below(GAPS.len())].as_bytes());
            input.extend_from_slice(FRAGMENTS[rng.below(FRAGMENTS.len())].as_bytes());
        }
        if rng.below(3) == 0 {
            input.extend_from_slice(GAPS[rng.below(GAPS.len())].as_bytes());
        }
        if rng.below(8) == 0 {
            let cut = rng.below(input.len() + 1);
            input.truncate(cut);
        }
        inputs.push(input);
    }
    inputs
}

#[test]
fn block_reader_frames_like_the_byte_framer() {
    let limits = [1, 2, 3, 4, 5, 6, 7, 8, 10, 13, 16, 24, 64, 1 << 20];
    for input in corpus() {
        for limit in limits {
            let expected = oracle(&input, 7, limit);
            for capacity in 1..=7 {
                assert_eq!(
                    oracle(&input, capacity, limit),
                    expected,
                    "oracle capacity {capacity}"
                );
                for block in [1, 2, 3, 4, 5, 7, 16, 64] {
                    assert_eq!(
                        framed(&input, capacity, limit, block),
                        expected,
                        "input {:?} limit {limit} capacity {capacity} block {block}",
                        String::from_utf8_lossy(&input)
                    );
                }
            }
            assert_eq!(framed(&input, 1 << 16, limit, 1 << 20), expected);
        }
    }
}

#[test]
fn records_straddle_block_boundaries_at_every_offset() {
    let record = "{\"k\":\"v \\\" \\\\\",\"n\":[1,{\"m\":true}]}";
    for pad in 0..40 {
        let input = format!(
            "{}{record}\r\n{record}\n\"s\" 7 {record}",
            " \n".repeat(pad)
        );
        let expected = oracle(input.as_bytes(), 64, 1 << 10);
        for block in [8, 16, 33, 64] {
            for capacity in [1, 3, 64] {
                assert_eq!(framed(input.as_bytes(), capacity, 1 << 10, block), expected);
            }
        }
    }
}

#[test]
fn whitespace_and_oversized_records_stay_bounded() {
    let spaces = vec![b' '; 100_000];
    let mut records = Records::with_block_bytes(
        Chunked {
            data: &spaces,
            capacity: 3,
        },
        8,
        4,
    );
    let error = records.next_record().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(spaces.len() - records.reader.data.len() <= 16);

    let long = format!("[{}]", "1,".repeat(50_000));
    let mut records = Records::with_block_bytes(
        Chunked {
            data: long.as_bytes(),
            capacity: 1024,
        },
        100,
        16,
    );
    assert!(records.next_record().is_err());
    assert!(records.block.len() <= 101);
    assert!(long.len() - records.reader.data.len() <= 101 + 1024);
}

#[test]
fn byte_matches_are_exact_in_every_lane() {
    for byte in 0..=255u8 {
        for other in [
            0u8,
            0x7f,
            0x80,
            0xff,
            byte ^ 1,
            byte ^ 0x80,
            byte.wrapping_add(1),
        ] {
            for lane in 0..8 {
                let mut word = [other; 8];
                word[lane] = byte;
                let expected = (0..8).fold(0u64, |mask, i| {
                    mask | (u64::from(word[i] == byte) << (8 * i + 7))
                });
                assert_eq!(matches_byte(u64::from_le_bytes(word), byte), expected);
            }
        }
    }
}

#[test]
fn owned_blocks_frame_like_sequential_records_at_small_read_sizes() {
    struct Chunked<'a>(&'a [u8], usize);
    impl Read for Chunked<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let len = output.len().min(self.1);
            self.0.read(&mut output[..len])
        }
    }
    fn collect(mut records: Records<impl Read>) -> (Vec<(usize, Vec<u8>)>, Option<String>) {
        let mut result = Vec::new();
        loop {
            match records.next_record() {
                Ok(Some((line, record))) => result.push((line, record.to_vec())),
                Ok(None) => return (result, None),
                Err(error) => return (result, Some(error.to_string())),
            }
        }
    }
    let cases = [
        "1\n{\n\"a\":[1,2]}\"hello\\\"x\"true false\r\n{}[]\n",
        "{}[1,]\nnull\n\n",
        "1\n     \n2",
        "\n",
        "",
        "1\n{\n\"long\":\"abcdefghijklmnopqrstuvwxyz\"}",
        "{}\n\"unterminated",
        "{}\n12345678901234567890",
    ];
    for input in cases {
        for limit in [4, 16, 64] {
            for size in 1..=33 {
                let expected = collect(Records::with_block_bytes(input.as_bytes(), limit, size));
                let mut records =
                    Records::with_block_bytes(Chunked(input.as_bytes(), 1 + size % 7), limit, size);
                let (mut result, mut error) = (Vec::new(), None);
                loop {
                    match records.next_block() {
                        Ok(Some(block)) => {
                            let (values, failure) = collect(Records::from_block(block, limit));
                            result.extend(values);
                            if failure.is_some() {
                                error = failure;
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(failure) => {
                            error = Some(failure.to_string());
                            break;
                        }
                    }
                }
                assert_eq!(
                    (result, error),
                    expected,
                    "{input:?}, limit {limit}, size {size}"
                );
            }
        }
    }
}
