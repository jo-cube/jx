use super::*;
use std::io::Cursor;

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
