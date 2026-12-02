use crate::{Error, ErrorKind, RawJson, json::string};
use std::io::{self, Write};

/// An emitted value. Raw input and compiled string literals retain their own
/// borrowing lifetimes; computed scalars are unboxed. Constructed containers share
/// immutable member storage and retain borrowed leaves. Missing emits no value.
#[derive(Clone, Debug)]
pub enum Value<'expression, 'input> {
    Raw(RawJson<'input>),
    /// Borrowed input with query-sized navigation metadata. Input bytes and
    /// container identity are unchanged; metadata is shared across value moves.
    InputView(crate::execution::BorrowedInput<'input>),
    Constant(crate::ConstantValue<'expression>),
    Copied(std::rc::Rc<crate::CopiedValue<'expression, 'input>>),
    Function(std::rc::Rc<crate::Function<'expression, 'input>>),
    Number(f64),
    Boolean(bool),
    Null,
    /// Undefined retained inside a multi-item sequence; serializes as null.
    Undefined,
    StringLiteral(RawJson<'expression>),
    /// A computed string, with shared immutable JSON encoding.
    String(OwnedString),
    Array(std::rc::Rc<crate::container::Array<'expression, 'input>>),
    Object(std::rc::Rc<crate::container::Object<'expression, 'input>>),
}

impl<'i> Value<'_, 'i> {
    /// Recover an input slice independently of the compiled expression's lifetime.
    pub fn as_raw(&self) -> Option<RawJson<'i>> {
        match self {
            Self::Raw(value) => Some(*value),

            Self::InputView(view) => Some(view.raw()),
            _ => None,
        }
    }

    /// Preserve input tokens; encode computed binary64 values as compact JSON.
    /// Like JSONata's JSON serialization, non-finite results serialize as null.
    pub fn write_compact(&self, output: impl Write) -> io::Result<()> {
        self.check_nesting(0)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        self.write_compact_inner(output)
    }

    // The root check covers every descendant; recursive writers must not repeat it.
    pub(crate) fn write_compact_inner(&self, mut output: impl Write) -> io::Result<()> {
        match self {
            Self::Function(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "functions have no JSON encoding",
            )),
            Self::Constant(value) => value.data.write(&mut output),
            Self::Copied(value) => crate::transform::write(value, &mut output),
            Self::Array(array) => array.write_compact(&mut output),
            Self::Object(object) => object.write_compact(&mut output),
            Self::Raw(value) => value.write_compact(output),

            Self::InputView(view) => view.raw().write_compact(output),
            Self::StringLiteral(value) => output.write_all(value.as_bytes()),
            Self::String(value) => output.write_all(value.json.as_bytes()),
            Self::Number(value) if !value.is_finite() => output.write_all(b"null"),
            Self::Number(0.0) => output.write_all(b"0"),
            Self::Number(value) => write!(output, "{value}"),
            Self::Boolean(true) => output.write_all(b"true"),
            Self::Boolean(false) => output.write_all(b"false"),
            Self::Null | Self::Undefined => output.write_all(b"null"),
        }
    }

    pub(crate) fn atomic(&self) -> Self {
        if let Some(raw) = self.as_raw() {
            return match raw.as_bytes()[0] {
                b'n' => Self::Null,
                b't' => Self::Boolean(true),
                b'f' => Self::Boolean(false),
                b'-' | b'0'..=b'9' => Self::Number(raw.as_str().parse().expect("validated number")),
                _ => self.clone(),
            };
        }
        self.clone()
    }

    pub(crate) fn json(&self) -> Option<RawJson<'_>> {
        match self {
            Self::Raw(raw) => Some(*raw),

            Self::InputView(view) => Some(view.raw()),
            Self::StringLiteral(raw) => Some(*raw),
            Self::String(value) => Some(RawJson(true, &value.json)),
            _ => None,
        }
    }

    pub(crate) fn truth(&self, offset: usize) -> Result<bool, Error> {
        match self.atomic() {
            Self::Function(_) => Ok(false),
            Self::Boolean(value) => Ok(value),
            Self::Null | Self::Undefined => Ok(false),
            Self::Number(value) => {
                if value.is_infinite() {
                    return Err(range_error(offset));
                }
                Ok(value != 0.0 && !value.is_nan())
            }
            Self::Array(array) => {
                let mut truth = false;
                for item in &array.items {
                    truth |= item.truth(offset)?;
                }
                Ok(truth)
            }
            Self::Object(object) => Ok(!object.members.is_empty()),
            Self::Copied(value) => value.source.truth(offset),
            Self::Constant(value) => {
                if value.shape().is_some() {
                    let mut truth = false;
                    let mut index = 0;
                    while let Some(item) = value.element(index) {
                        truth |= item.truth(offset)?;
                        index += 1;
                    }
                    Ok(truth)
                } else {
                    Ok(value.member(0).is_some())
                }
            }
            value => {
                let raw = value.json().unwrap();
                match raw.as_bytes()[0] {
                    b'"' => Ok(string::units(&raw.as_str()[1..raw.as_str().len() - 1])
                        .next()
                        .is_some()),
                    b'{' => Ok(raw.members().next().is_some()),
                    b'[' => {
                        let mut truth = false;
                        // All items are semantically evaluated, including numeric errors
                        // after a truthy member. This is distinct from and/or short-circuiting.
                        for item in raw.elements() {
                            truth |= Value::Raw(item).truth(offset)?;
                        }
                        Ok(truth)
                    }
                    _ => unreachable!("atomic conversion handled other JSON types"),
                }
            }
        }
    }
}

pub(crate) fn type_error(offset: usize) -> Error {
    Error::new(ErrorKind::TypeError, offset, "invalid operand type")
}

pub(crate) fn range_error(offset: usize) -> Error {
    Error::new(
        ErrorKind::NumericRange,
        offset,
        "numeric operand exceeds binary64 range",
    )
}

/// Immutable storage for a computed JSON string, including escaped surrogate units.
#[derive(Clone, Debug)]
pub struct OwnedString {
    json: std::rc::Rc<str>,
}
impl OwnedString {
    pub(crate) fn body_pointer(&self) -> *const u8 {
        self.json.as_ptr()
    }
    pub(crate) fn units(units: impl IntoIterator<Item = u16>) -> Self {
        use std::fmt::Write;
        let units = units.into_iter();
        let minimum = units.size_hint().0;
        let mut json = if minimum == 0 {
            String::from("\"")
        } else {
            let mut json = String::with_capacity(minimum.saturating_add(2));
            json.push('"');
            json
        };
        for ch in char::decode_utf16(units) {
            match ch {
                Ok('"') => json.push_str("\\\""),
                Ok('\\') => json.push_str("\\\\"),
                Ok(ch) if ch < ' ' => write!(json, "\\u{:04x}", ch as u32).unwrap(),
                Ok(ch) => json.push(ch),
                Err(ch) => write!(json, "\\u{:04x}", ch.unpaired_surrogate()).unwrap(),
            }
        }
        json.push('"');
        Self { json: json.into() }
    }
    // Bodies are valid JSON string encodings. Joining them preserves UTF-16
    // units, including a surrogate pair spanning the operand boundary.
    pub(crate) fn concat<'a>(bodies: impl Iterator<Item = &'a str> + Clone) -> Self {
        let size = bodies.clone().map(str::len).sum::<usize>();
        let mut json = String::with_capacity(size + 2);
        json.push('"');
        for body in bodies {
            json.push_str(body);
        }
        json.push('"');
        Self { json: json.into() }
    }
    // Called after $join's string-member validation. Escape-free JSON bodies
    // contain complete Unicode scalars, so copying them preserves output bytes.
    pub(crate) fn join_unescaped(value: &Value<'_, '_>, separator: &str) -> Option<Self> {
        if separator.as_bytes().contains(&b'\\') {
            return None;
        }
        let unescaped = if let Some(raw) = value.json() {
            if raw.as_bytes().contains(&b'\\') {
                return None;
            }
            true
        } else {
            false
        };
        let mut size = 2usize;
        let mut count = 0usize;
        let mut measure = |item: &Value<'_, '_>| {
            let body = item.string_body().unwrap();
            if !unescaped && body.as_bytes().contains(&b'\\') {
                return false;
            }
            let Some(total) = size.checked_add(body.len()) else {
                return false;
            };
            size = total;
            count += 1;
            true
        };
        let eligible = match value {
            Value::Array(array) => array.as_slice().iter().all(measure),
            _ if value.is_array() => value.elements().all(|item| measure(&item)),
            _ => measure(value),
        };
        if !eligible {
            return None;
        }
        let only_separator = size == 2;
        let size = size.checked_add(count.saturating_sub(1).checked_mul(separator.len())?)?;
        let mut json = String::with_capacity(size);
        json.push('"');
        if only_separator {
            for _ in 1..count {
                json.push_str(separator);
            }
        } else {
            let mut first = true;
            let mut append = |item: &Value<'_, '_>| {
                if !first {
                    json.push_str(separator);
                }
                first = false;
                json.push_str(item.string_body().unwrap());
            };
            match value {
                Value::Array(array) => array.as_slice().iter().for_each(append),
                _ if value.is_array() => value.elements().for_each(|item| append(&item)),
                _ => append(value),
            }
        }
        json.push('"');
        Some(Self { json: json.into() })
    }
    pub(crate) fn text(mut text: String) -> Self {
        use std::fmt::Write;
        if !text.bytes().any(|b| b < b' ' || b == b'"' || b == b'\\') {
            text.insert(0, '"');
            text.push('"');
            return Self { json: text.into() };
        }
        let mut json = String::with_capacity(text.len().saturating_add(2));
        json.push('"');
        for ch in text.chars() {
            match ch {
                '"' => json.push_str("\\\""),
                '\\' => json.push_str("\\\\"),
                ch if ch < ' ' => write!(json, "\\u{:04x}", ch as u32).unwrap(),
                ch => json.push(ch),
            }
        }
        json.push('"');
        Self { json: json.into() }
    }
    // This body is already JSON-escaped; use text for newly computed UTF-8 text.
    pub(crate) fn body(body: &str) -> Self {
        let mut json = String::with_capacity(body.len().saturating_add(2));
        json.push('"');
        json.push_str(body);
        json.push('"');
        Self { json: json.into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utf8_text_preserves_control_escaping_and_surrogate_encoding() {
        for text in ["", "123.5", "é中😀", "\"\\\n\t\r\0\u{1f}", r"\ud800"] {
            let value = OwnedString::text(text.to_owned());
            crate::validate(value.json.as_bytes()).unwrap();
            assert_eq!(serde_json::from_str::<String>(&value.json).unwrap(), text);
            assert_eq!(value.json, OwnedString::units(text.encode_utf16()).json);
        }
    }

    #[test]
    fn concatenation_preserves_encoding_and_shared_identity() {
        for len in [0, 1, 20, 60, 61, 62, 63, 64, 128] {
            for tail in ["abc", "é😀", r"\ud800\udc00", r"\n\\"] {
                let left = "x".repeat(len);
                let value = OwnedString::concat([left.as_str(), tail].into_iter());
                let expected = format!("\"{left}{tail}\"");
                assert_eq!(value.json.as_ref(), expected);
                crate::validate(value.json.as_bytes()).unwrap();
                assert_eq!(value.body_pointer(), value.clone().body_pointer());
            }
        }
    }
}
