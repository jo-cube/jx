use std::{ffi::OsString, path::PathBuf};

pub const HELP: &str = r#"Usage: jx [OPTIONS] EXPRESSION [FILE ...]
       jx [OPTIONS] -f PROGRAM [FILE ...]

Evaluate a JSONata expression against each JSON value in FILEs or stdin
(NDJSON, pretty-printed or concatenated). '-' is stdin. Options may appear
anywhere; use -- before an expression or file that starts with '-'.

Input:
  -f, --from-file PATH       Read the expression from PATH
  -n, --null-input           Evaluate once with no input (absent, not null)
  -s, --slurp                Read all input values into one array
      --vars OBJECT|@PATH    JSON object bound as $vars

Output:
  -r, --raw-output           Write string results without quotes
      --pretty               Indent JSON with 2 spaces
      --unbuffered           Flush output after each input value
  -e, --exit-status          Status from the last result: 1 false/null, 4 none

Errors and limits:
      --on-error fail|skip   On a bad record: stop (default) or log and go on
      --max-record-bytes SIZE   Largest input value [default: 1MiB]
      --max-output-bytes SIZE   Largest single result [default: 16MiB]
      --max-work N           Bound evaluation work per record
      --threads N            Worker threads; output order is kept [default: auto]
      --check                Validate options and expression, then exit
  -h, --help                 Print help
  -V, --version              Print version

Results: missing writes nothing; a sequence writes one line per item.
Threads: auto uses available parallelism minus 2, at least 1; -n, -s and --check ignore it.
Exit: 0 ok, 1 record or I/O error, 2 usage or compile error.
      With -e: 1 last result false/null, 4 no result, 5 error.
"#;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorPolicy {
    Fail,
    Skip,
}

pub struct Args {
    pub expression: String,
    pub files: Vec<PathBuf>,
    pub vars: Option<OsString>,
    pub raw_output: bool,
    pub pretty: bool,
    pub unbuffered: bool,
    pub null_input: bool,
    pub slurp: bool,
    pub check: bool,
    pub exit_status: bool,
    pub on_error: ErrorPolicy,
    pub max_record_bytes: usize,
    pub max_output_bytes: usize,
    pub max_work: Option<usize>,
    pub threads: Option<usize>,
    pub version: bool,
}

impl Args {
    pub fn parse() -> Result<Option<Self>, String> {
        Self::parse_from(std::env::args_os().skip(1))
    }

    pub fn parse_from(mut args: impl Iterator<Item = OsString>) -> Result<Option<Self>, String> {
        let mut parsed = Self {
            expression: String::new(),
            files: Vec::new(),
            vars: None,
            raw_output: false,
            pretty: false,
            unbuffered: false,
            null_input: false,
            slurp: false,
            check: false,
            exit_status: false,
            on_error: ErrorPolicy::Fail,
            max_record_bytes: 1024 * 1024,
            max_output_bytes: 16 * 1024 * 1024,
            max_work: None,
            threads: None,
            version: false,
        };
        let mut expression_file: Option<PathBuf> = None;
        let mut positionals = Vec::new();
        let mut options = true;
        while let Some(arg) = args.next() {
            let bytes = arg.as_encoded_bytes();
            if options && arg == "--" {
                options = false;
                continue;
            }
            if !options || !bytes.starts_with(b"-") || arg == "-" {
                positionals.push(arg);
                continue;
            }
            let long = bytes.starts_with(b"--");
            let mut short = 1;
            loop {
                let (flag, attached) = if long {
                    let end = bytes.iter().position(|&b| b == b'=').unwrap_or(bytes.len());
                    (
                        std::str::from_utf8(&bytes[..end]).unwrap_or(""),
                        (end < bytes.len()).then(|| option_tail(&arg, end + 1)),
                    )
                } else {
                    let start = short;
                    short += 1;
                    let flag = std::str::from_utf8(&bytes[start..short]).unwrap_or("");
                    let attached =
                        (flag == "f" && short < bytes.len()).then(|| option_tail(&arg, short));
                    (flag, attached)
                };
                let valued = matches!(
                    flag,
                    "f" | "--from-file"
                        | "--vars"
                        | "--on-error"
                        | "--max-record-bytes"
                        | "--max-output-bytes"
                        | "--max-work"
                        | "--threads"
                );
                if attached.is_some() && !valued {
                    return Err(format!("{flag} does not take a value"));
                }
                let value = || {
                    attached.or_else(|| args.next()).ok_or_else(|| {
                        format!("{}{flag} requires a value", if long { "" } else { "-" })
                    })
                };
                match flag {
                    "h" | "--help" => return Ok(None),
                    "V" | "--version" => {
                        parsed.version = true;
                        return Ok(Some(parsed));
                    }
                    "r" | "--raw-output" => parsed.raw_output = true,
                    "--pretty" => parsed.pretty = true,
                    "--unbuffered" => parsed.unbuffered = true,
                    "n" | "--null-input" => parsed.null_input = true,
                    "s" | "--slurp" => parsed.slurp = true,
                    "--check" => parsed.check = true,
                    "e" | "--exit-status" => parsed.exit_status = true,
                    "f" | "--from-file" => {
                        if expression_file.is_some() {
                            return Err("--from-file may only be specified once".to_owned());
                        }
                        expression_file = Some(PathBuf::from(value()?));
                    }
                    "--vars" => {
                        if parsed.vars.is_some() {
                            return Err("--vars may only be specified once".to_owned());
                        }
                        parsed.vars = Some(value()?);
                    }
                    "--on-error" => {
                        parsed.on_error = match value()?.to_str() {
                            Some("fail") => ErrorPolicy::Fail,
                            Some("skip") => ErrorPolicy::Skip,
                            other => {
                                return Err(format!(
                                    "unknown --on-error policy: {} (expected 'fail' or 'skip')",
                                    other.unwrap_or("<non-UTF-8>")
                                ));
                            }
                        };
                    }
                    "--max-record-bytes" => {
                        parsed.max_record_bytes = parse_positive_usize(Some(value()?), flag)?
                    }
                    "--max-output-bytes" => {
                        parsed.max_output_bytes = parse_positive_usize(Some(value()?), flag)?
                    }
                    "--max-work" => {
                        parsed.max_work = Some(parse_positive_usize(Some(value()?), flag)?)
                    }
                    "--threads" => {
                        let value = value()?;
                        parsed.threads = if value == "auto" {
                            None
                        } else {
                            Some(parse_positive_usize(Some(value), flag)?)
                        };
                    }
                    _ => return Err(format!("unknown option: {}", arg.to_string_lossy())),
                }
                if long || short == bytes.len() || valued {
                    break;
                }
            }
        }
        let mut positionals = positionals.into_iter();
        parsed.expression = if let Some(path) = expression_file {
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?
        } else {
            positionals
                .next()
                .ok_or(HELP)?
                .into_string()
                .map_err(|_| "expression must be UTF-8")?
        };
        parsed.files = positionals.map(PathBuf::from).collect();
        if parsed.null_input && parsed.slurp {
            return Err("--null-input and --slurp cannot be combined".to_owned());
        }
        if parsed.null_input && !parsed.files.is_empty() {
            return Err("--null-input cannot be combined with input files".to_owned());
        }
        Ok(Some(parsed))
    }
}

fn parse_positive_usize(value: Option<OsString>, flag: &str) -> Result<usize, String> {
    let source = value.and_then(|n| n.into_string().ok()).unwrap_or_default();
    let (digits, multiplier) = if matches!(flag, "--max-work" | "--threads") {
        (source.as_str(), 1)
    } else {
        [
            ("KiB", 1024usize),
            ("MiB", 1024 * 1024),
            ("GiB", 1024 * 1024 * 1024),
        ]
        .into_iter()
        .find_map(|(suffix, multiplier)| {
            source
                .strip_suffix(suffix)
                .map(|digits| (digits, multiplier))
        })
        .unwrap_or((source.as_str(), 1))
    };
    digits
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .filter(|&n| n > 0)
        .ok_or_else(|| {
            format!(
                "{flag} requires a positive {}",
                if matches!(flag, "--max-work" | "--threads") {
                    "integer"
                } else {
                    "byte count (bytes, KiB, MiB or GiB)"
                }
            )
        })
}

// Option prefixes are ASCII, so their byte offsets are also Windows wide offsets.
pub fn option_tail(arg: &OsString, start: usize) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        OsString::from_vec(arg.as_os_str().as_bytes()[start..].to_vec())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        OsString::from_wide(&arg.encode_wide().skip(start).collect::<Vec<_>>())
    }
}
