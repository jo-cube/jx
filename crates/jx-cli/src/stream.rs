use std::{
    fmt,
    io::{self, Read, Write},
};

use crate::{args::ErrorPolicy, records::Records};

#[derive(Default)]
pub struct Buffers {
    compact: Vec<u8>,
    output: Vec<u8>,
    workspace: jx::execution::Workspace,
    pub last_status: Option<u8>,
}

/// Error-message prefix naming the input line a record starts on. It is
/// formatted only when an error is reported.
#[derive(Clone, Copy)]
pub struct Context(pub Option<usize>);

impl fmt::Display for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(line) => write!(f, "line {line}: "),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Config {
    pub record_bytes: usize,
    pub output_bytes: usize,
    pub work: Option<usize>,
    pub raw_output: bool,
    pub pretty: bool,
    /// Flush after each record's results instead of when the buffer fills.
    pub unbuffered: bool,
    pub on_error: ErrorPolicy,
}

struct Line<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}

impl Write for Line<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "result exceeds --max-output-bytes",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn eval_options<'e, 'i>(work: Option<usize>) -> jx::EvaluationOptions<'e, 'i> {
    match work {
        Some(max_work) => jx::EvaluationOptions {
            limits: Some(jx::Limits {
                max_work,
                ..Default::default()
            }),
            ..Default::default()
        },
        None => jx::EvaluationOptions::default(),
    }
}

fn format_pretty(compact: &[u8], out: &mut Line<'_>) -> io::Result<()> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < compact.len() {
        let byte = compact[i];
        if in_string {
            let start = i;
            while i < compact.len() {
                let b = compact[i];
                i += 1;
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_string = false;
                    break;
                }
            }
            out.write_all(&compact[start..i])?;
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                out.write_all(b"\"")?;
                i += 1;
            }
            b'{' | b'[' => {
                let close = if byte == b'{' { b'}' } else { b']' };
                if compact.get(i + 1) == Some(&close) {
                    out.write_all(&compact[i..i + 2])?;
                    i += 2;
                } else {
                    depth += 1;
                    out.write_all(&[byte, b'\n'])?;
                    write_indent(out, depth)?;
                    i += 1;
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                out.write_all(b"\n")?;
                write_indent(out, depth)?;
                out.write_all(&[byte])?;
                i += 1;
            }
            b',' => {
                out.write_all(b",\n")?;
                write_indent(out, depth)?;
                i += 1;
            }
            b':' => {
                out.write_all(b": ")?;
                i += 1;
            }
            _ => {
                let start = i;
                i += 1;
                while i < compact.len()
                    && !matches!(compact[i], b'"' | b'{' | b'[' | b'}' | b']' | b',' | b':')
                {
                    i += 1;
                }
                out.write_all(&compact[start..i])?;
            }
        }
    }
    Ok(())
}

fn write_indent(out: &mut Line<'_>, depth: usize) -> io::Result<()> {
    const SPACES: &[u8] = b"                                ";
    let mut remaining = depth.saturating_mul(2);
    while remaining > 0 {
        let chunk = remaining.min(SPACES.len());
        out.write_all(&SPACES[..chunk])?;
        remaining -= chunk;
    }
    Ok(())
}

fn emit_value(
    value: &jx::Value<'_, '_>,
    compact: &mut Vec<u8>,
    output_buf: &mut Vec<u8>,
    output: &mut impl Write,
    config: &Config,
    context: Context,
) -> io::Result<()> {
    output_buf.clear();
    let mut line_writer = Line {
        bytes: output_buf,
        limit: config.output_bytes,
    };
    if config.raw_output {
        match value.as_str() {
            Ok(Some(text)) => {
                line_writer.write_all(text.as_bytes()).map_err(|e| {
                    io::Error::new(e.kind(), format!("{context}serialization: {e}"))
                })?;
                output_buf.push(b'\n');
                return output.write_all(output_buf);
            }
            Ok(None) => {}
            Err(error) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{context}serialization: {error}"),
                ));
            }
        }
    }
    if config.pretty {
        compact.clear();
        value
            .write_compact(Line {
                bytes: compact,
                limit: config.output_bytes,
            })
            .map_err(|e| io::Error::new(e.kind(), format!("{context}serialization: {e}")))?;
        format_pretty(compact, &mut line_writer)
            .map_err(|e| io::Error::new(e.kind(), format!("{context}serialization: {e}")))?;
    } else {
        value
            .write_compact(line_writer)
            .map_err(|e| io::Error::new(e.kind(), format!("{context}serialization: {e}")))?;
    }
    output_buf.push(b'\n');
    output.write_all(output_buf)
}

pub fn evaluate_and_write(
    input: Option<&[u8]>,
    output: &mut impl Write,
    expression: &jx::Expression,
    buffers: &mut Buffers,
    config: &Config,
    context: Context,
) -> io::Result<()> {
    let values = expression
        .evaluate_with_workspace(input, eval_options(config.work), &mut buffers.workspace)
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{context}{:?}: {error}", error.phase),
            )
        })?;
    values
        .try_for_each(|value| {
            emit_value(
                &value,
                &mut buffers.compact,
                &mut buffers.output,
                output,
                config,
                context,
            )?;
            // Classify the written JSON, preserving raw strings such as "false".
            let false_or_null = matches!(buffers.output.as_slice(), b"false\n" | b"null\n")
                && !(config.raw_output && value.value_type() == jx::ValueType::String);
            buffers.last_status = Some(u8::from(false_or_null));
            Ok(())
        })
        .map_err(|error| match error {
            jx::ConsumeError::Consumer(error) => error,
            jx::ConsumeError::Evaluation(error) => io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{context}{:?}: {error}", error.phase),
            ),
        })
}

pub fn run(
    reader: impl Read,
    output: &mut impl Write,
    expression: &jx::Expression,
    buffers: &mut Buffers,
    config: &Config,
    source_name: &str,
) -> io::Result<()> {
    let records = Records::new(reader, config.record_bytes);
    run_records(records, output, expression, buffers, config, |error| {
        eprintln!("jx: {source_name}: {error}");
    })
}

pub fn run_records(
    mut records: Records<impl Read>,
    output: &mut impl Write,
    expression: &jx::Expression,
    buffers: &mut Buffers,
    config: &Config,
    mut report: impl FnMut(io::Error),
) -> io::Result<()> {
    while let Some((start_line, record)) = records.next_record()? {
        let result = evaluate_and_write(
            Some(record),
            output,
            expression,
            buffers,
            config,
            Context(Some(start_line)),
        );
        match result {
            Ok(()) => {}
            Err(error) if config.on_error == ErrorPolicy::Skip && !is_output_fatal(&error) => {
                report(error);
            }
            Err(error) => return Err(error),
        }
        if config.unbuffered {
            output.flush()?;
        }
    }
    Ok(())
}

pub fn slurp_reader(
    reader: impl Read,
    slurp_buf: &mut Vec<u8>,
    count: &mut usize,
    config: &Config,
    source_name: &str,
) -> io::Result<()> {
    let mut records = Records::new(reader, config.record_bytes);
    while let Some((start_line, record)) = records.next_record()? {
        if let Err(error) = jx::validate(record) {
            let err = io::Error::new(
                io::ErrorKind::InvalidData,
                format!("line {start_line}: {:?}: {error}", error.phase),
            );
            if config.on_error == ErrorPolicy::Skip {
                eprintln!("jx: {source_name}: {err}");
                continue;
            }
            return Err(err);
        }
        let extra = record.len() + usize::from(*count > 0) + 1;
        if extra > config.record_bytes.saturating_sub(slurp_buf.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("line {start_line}: record exceeds --max-record-bytes"),
            ));
        }
        if *count > 0 {
            slurp_buf.push(b',');
        }
        slurp_buf.extend_from_slice(record);
        *count += 1;
    }
    Ok(())
}

fn is_output_fatal(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::WriteZero
            | io::ErrorKind::Interrupted
            | io::ErrorKind::UnexpectedEof
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    fn default_config(record_bytes: usize, output_bytes: usize) -> Config {
        Config {
            record_bytes,
            output_bytes,
            work: None,
            raw_output: false,
            pretty: false,
            unbuffered: false,
            on_error: ErrorPolicy::Fail,
        }
    }

    #[test]
    fn framing_is_independent_of_buffer_boundaries() {
        let input = b"{\"a\":1}\r\n\n{\"a\":null}\n{\n  \"a\": [\n    2,\n    3\n  ]\n}";
        for capacity in 1..=input.len() {
            let reader = BufReader::with_capacity(capacity, Cursor::new(input));
            let mut output = Vec::new();
            run(
                reader,
                &mut output,
                &jx::compile("a").unwrap(),
                &mut Buffers::default(),
                &default_config(64, 1024),
                "-",
            )
            .unwrap();
            assert_eq!(output, b"1\nnull\n[2,3]\n");
        }
    }

    #[test]
    fn output_failure_stops_before_evaluating_the_next_record() {
        struct Fails(usize);
        impl Write for Fails {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                self.0 += 1;
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut output = Fails(0);
        let error = run(
            Cursor::new(b"1\n2\n3\n"),
            &mut output,
            &jx::compile("$").unwrap(),
            &mut Buffers::default(),
            &default_config(16, 1024),
            "-",
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(output.0, 1);
    }
}
