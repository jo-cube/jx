use super::*;
use std::io::Cursor;

#[test]
fn a_full_delivery_channel_blocks_and_disconnect_cancels_writes() {
    let (tx, rx) = mpsc::sync_channel(1);
    let (done_tx, done_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut output = io::BufWriter::with_capacity(CHUNK_BYTES, Chunks(tx));
        let result = output.write_all(&vec![b'x'; CHUNK_BYTES * 4]);
        done_tx.send(result).unwrap();
    });
    let Delivery::Output(bytes) = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap()
    else {
        panic!("expected output chunk");
    };
    assert_eq!(bytes.len(), CHUNK_BYTES);
    assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    drop(rx);
    assert_eq!(
        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap_err()
            .kind(),
        io::ErrorKind::BrokenPipe
    );
    worker.join().unwrap();
}

#[test]
fn expanding_blocks_deliver_bounded_chunks() {
    struct BoundedOutput(usize);
    impl Write for BoundedOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            assert!(bytes.len() <= 64 * 1024, "unbounded output delivery");
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let config = Config {
        record_bytes: BLOCK_BYTES,
        output_bytes: BLOCK_BYTES,
        work: None,
        raw_output: false,
        pretty: false,
        on_error: crate::args::ErrorPolicy::Fail,
    };
    // Exercise both expansion across many records and a single oversized write.
    for (expression, count) in [("[1..200]", 4000), ("[1..20000]", 2)] {
        let expression = jx::compile(expression).unwrap();
        let input = b"{}\n".repeat(count);
        let mut expected = Vec::new();
        stream::run(
            Cursor::new(&input),
            &mut expected,
            &expression,
            &mut Buffers::default(),
            &config,
            "-",
        )
        .unwrap();
        let mut output = BoundedOutput(0);
        run(
            Cursor::new(input),
            &mut output,
            &expression,
            &mut Buffers::default(),
            &config,
            "-",
            Some(2),
        )
        .unwrap();
        assert_eq!(output.0, expected.len());
        assert!(output.0 > 64 * 1024);
    }
}

#[test]
fn auto_keeps_an_input_fitting_one_block_on_the_calling_thread() {
    struct LocalReader(Cursor<Vec<u8>>, thread::ThreadId);
    impl Read for LocalReader {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            assert_eq!(self.1, thread::current().id(), "small input started a pool");
            self.0.read(bytes)
        }
    }
    let config = Config {
        record_bytes: BLOCK_BYTES,
        output_bytes: 1024,
        work: None,
        raw_output: false,
        pretty: false,
        on_error: crate::args::ErrorPolicy::Fail,
    };
    for size in [0, 16, BLOCK_BYTES] {
        let mut input = b"1\n".repeat(size / 2);
        input.truncate(size);
        let mut output = Vec::new();
        run(
            LocalReader(Cursor::new(input.clone()), thread::current().id()),
            &mut output,
            &jx::compile("$").unwrap(),
            &mut Buffers::default(),
            &config,
            "-",
            None,
        )
        .unwrap();
        assert_eq!(output, input);
    }
}
