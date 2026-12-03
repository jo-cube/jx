use std::{
    io::{Read, Write},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn run(args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jx"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    output
}

fn compare(args: &[&str], input: &[u8]) {
    let mut args = args.to_vec();
    args.extend(["--threads", "1"]);
    let expected = run(&args, input);
    for threads in ["2", "3", "7"] {
        *args.last_mut().unwrap() = threads;
        let actual = run(&args, input);
        assert_eq!(actual.stdout, expected.stdout, "stdout: {args:?}");
        assert_eq!(actual.stderr, expected.stderr, "stderr: {args:?}");
        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "status: {args:?}"
        );
    }
}

#[test]
fn generated_streams_match_sequential_output_errors_and_status() {
    let records: Vec<String> = (0..40)
        .map(|i| {
            format!(
                "{{\"id\":{i},\"value\":{},\"text\":\"quote\\\"slash\\\\tail\",\"items\":[1,2,3]}}",
                if i % 3 == 0 {
                    "false"
                } else if i % 3 == 1 {
                    "null"
                } else {
                    "42"
                }
            )
        })
        .collect();
    let mut corpus = vec![
        records.join("\n"),
        records.join(""),
        records.join("\r\n\n"),
        records
            .iter()
            .map(|r| r.replace(",", ",\n  "))
            .collect::<Vec<_>>()
            .join("\n"),
        "0\nfalse\nnull\n\"text\"\n[]\n{}\n-1.2e3\ntrue".into(),
        "\n\n \r\t".into(),
        String::new(),
        format!("{}\n{{\"bad\":\n", records[0]),
    ];
    for position in [0, 20, 40] {
        let mut invalid = records.clone();
        invalid.insert(position, "[0,]".into());
        invalid.insert(position + 1, "{\"bad\":undefined}".into());
        corpus.push(invalid.join("\n"));
    }
    for input in &corpus {
        for skip in [false, true] {
            for status in [false, true] {
                for expression in ["$", "value", "items.($ > 1)", "($, $error('stop'))"] {
                    let mut args = vec![expression];
                    if skip {
                        args.extend(["--on-error", "skip"]);
                    }
                    if status {
                        args.push("-e");
                    }
                    compare(&args, input.as_bytes());
                }
            }
        }
    }
    for (limit, input) in [
        ("16", "1\n{\n\"long\":\"abcdefghijklmnopqrstuvwxyz\"}\n2\n"),
        ("4", "1\n     \n2\n"),
        ("4", "1\n\"abcdef"),
    ] {
        for skip in ["fail", "skip"] {
            compare(
                &["$", "-e", "--on-error", skip, "--max-record-bytes", limit],
                input.as_bytes(),
            );
        }
    }
    for args in [
        vec!["$", "--max-output-bytes", "4"],
        vec!["($, 'long result')", "--max-output-bytes", "4"],
        vec!["$sum(items)", "--max-work", "1"],
        vec!["$", "--pretty"],
        vec!["text", "-r"],
    ] {
        for skip in ["fail", "skip"] {
            let mut args = args.clone();
            args.extend(["--on-error", skip, "-e"]);
            compare(&args, records.join("\n").as_bytes());
        }
    }
    compare(&["$", "--on-error", "skip"], b"1\n\"\xff\"\n2\n");
}

#[test]
fn block_crossings_and_multiple_sources_keep_global_order() {
    let root = std::env::temp_dir().join(format!("jx-parallel-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let first = root.join("first.json");
    let empty = root.join("empty.json");
    let last = root.join("last.json");
    let input = (0..24000)
        .map(|i| format!("{{\"value\":{i},\"padding\":\"{}\"}}\n", "x".repeat(80)))
        .collect::<String>();
    std::fs::write(&first, &input).unwrap();
    std::fs::write(&empty, b"").unwrap();
    for suffix in ["false\n", "[0,]\n", "{}\n"] {
        std::fs::write(&last, suffix).unwrap();
        for skip in ["fail", "skip"] {
            compare(
                &[
                    "value",
                    "-e",
                    "--on-error",
                    skip,
                    first.to_str().unwrap(),
                    empty.to_str().unwrap(),
                    "-",
                    last.to_str().unwrap(),
                ],
                b"null\ntrue\n",
            );
        }
    }
    for position in [0, input.len() / 2, input.len()] {
        let position = input[..position].rfind('\n').map_or(0, |n| n + 1);
        let invalid = format!("{}[0,]\n{}", &input[..position], &input[position..]);
        for skip in ["fail", "skip"] {
            compare(&["value", "-e", "--on-error", skip], invalid.as_bytes());
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_paused_pipe_delivers_before_eof_and_a_closed_output_exits() {
    let modes: [&[&str]; 3] = [
        &["--threads=2"],
        &["--threads=auto"],
        &["--threads=1", "--unbuffered"],
    ];
    for (closed, mode) in modes.iter().flat_map(|mode| [(false, mode), (true, mode)]) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_jx"))
            .arg("$")
            .args(*mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        if closed {
            drop(output);
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                tx.send(child.wait()).unwrap();
            });
            // A process spawned concurrently by another test can briefly hold a
            // copy of the read end, so one write may still succeed. jx must exit
            // at a later write without waiting for stdin EOF.
            let mut status = None;
            for _ in 0..50 {
                let _ = input.write_all(b"1\n");
                if let Ok(exited) = rx.recv_timeout(Duration::from_millis(100)) {
                    status = Some(exited.unwrap());
                    break;
                }
            }
            assert!(
                status
                    .expect("closed stdout must not wait for stdin EOF")
                    .success()
            );
        } else {
            input.write_all(b"1\n").unwrap();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let mut bytes = [0; 2];
                tx.send(output.read_exact(&mut bytes).map(|()| bytes))
                    .unwrap();
            });
            let result = rx.recv_timeout(Duration::from_secs(5));
            if result.is_err() {
                child.kill().unwrap();
            }
            drop(input);
            assert!(child.wait().unwrap().success());
            assert_eq!(result.unwrap().unwrap(), *b"1\n");
        }
    }
}

#[test]
fn thread_values_and_sequential_modes() {
    for invalid in ["0", "-1", "2KiB", "", "18446744073709551616"] {
        assert_eq!(
            run(&["$", &format!("--threads={invalid}")], b"")
                .status
                .code(),
            Some(2)
        );
    }
    for args in [
        vec!["-n", "1"],
        vec!["-s", "$sum($)"],
        vec!["--check", "$", "missing.json"],
    ] {
        compare(&args, b"1\n2\n");
    }
}

#[test]
fn auto_preserves_small_input_bytes_diagnostics_and_status() {
    for input in [b"1\nfalse\n".as_slice(), b"1\n[0,]\nnull\n", b""] {
        for skip in ["fail", "skip"] {
            let expected = run(&["$", "--threads=1", "-e", "--on-error", skip], input);
            for args in [
                vec!["$", "-e", "--on-error", skip],
                vec!["$", "--threads=auto", "-e", "--on-error", skip],
            ] {
                let actual = run(&args, input);
                assert_eq!(actual.stdout, expected.stdout);
                assert_eq!(actual.stderr, expected.stderr);
                assert_eq!(actual.status.code(), expected.status.code());
            }
        }
    }
}
