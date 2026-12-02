mod scan;

pub(crate) use scan::{capture_schema, capture_schema_validated, schema_each};
pub(crate) mod string;

pub use scan::MAX_DEPTH;
pub(crate) use scan::{Elements, Members, Selection, select};

/// A validated JSON value borrowing its original UTF-8 encoding.
/// Arrays here are JSON values, not JSONata result sequences.
// Compactness is certified; packing keeps runtime values from growing.
#[derive(Clone, Copy, Debug, Eq)]
#[repr(C, packed)]
pub struct RawJson<'a>(pub(crate) bool, pub(crate) &'a str);

impl PartialEq for RawJson<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl<'a> RawJson<'a> {
    pub fn as_bytes(self) -> &'a [u8] {
        self.1.as_bytes()
    }

    pub fn as_str(self) -> &'a str {
        self.1
    }

    /// Remove only whitespace outside strings; preserve number and escape spelling.
    pub fn write_compact(self, mut output: impl std::io::Write) -> std::io::Result<()> {
        scan::write_compact(self, &mut output)
    }
}

/// Validate one complete UTF-8 JSON text without allocating a JSON tree.
pub fn validate(input: &[u8]) -> Result<RawJson<'_>, crate::Error> {
    match select(input, &[])? {
        Selection::Value(value) => Ok(value),
        _ => unreachable!("identity selects the validated root"),
    }
}

pub(crate) use scan::{ranges_each, schema_ranges_each};
