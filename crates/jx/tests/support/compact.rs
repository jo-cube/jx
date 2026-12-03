pub fn check(input: &[u8]) {
    let Ok(raw) = jx::validate(input) else { return };
    let mut expected = Vec::new();
    let (mut quoted, mut escaped) = (false, false);
    for &byte in raw.as_bytes() {
        if quoted {
            expected.push(byte);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if !matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            expected.push(byte);
            quoted = byte == b'"';
        }
    }
    let mut actual = Vec::new();
    raw.write_compact(&mut actual).unwrap();
    assert_eq!(actual, expected, "{input:?}");
    let compact = jx::validate(&expected).unwrap();
    actual.clear();
    compact.write_compact(&mut actual).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(raw == compact, raw.as_bytes() == compact.as_bytes());
}
