//! The wire scalars the fixture operations parse, spelled once.
//!
//! Parse and re-spell, not merely validate. A command hashes the re-spelled
//! text, so two spellings of one value make one command.

use wamn_guest::data_access::error::Error;
use wamn_guest::postgres_statements::{Numeric, Uuid};

pub(crate) fn uuid(field: &str, value: &str) -> Result<Uuid, Error> {
    wamn_guest::data_access::scalar::uuid(value).map_err(|_| Error::invalid(field))
}

/// Parse a positive numeric into PostgreSQL decimal text.
///
/// The result keeps the input scale and normalizes the decimal spelling.
/// For example, `01.0` becomes `1.0`, `1.` becomes `1`, and `.1` becomes `0.1`.
/// Reject exponents because PostgreSQL derives their scale.
pub(crate) fn positive_numeric(field: &str, value: &str) -> Result<Numeric, Error> {
    let positive = value
        .bytes()
        .any(|byte| byte.is_ascii_digit() && byte != b'0');
    wamn_guest::data_access::scalar::numeric(value)
        .ok()
        .filter(|parsed| positive && !parsed.0.starts_with('-'))
        .ok_or_else(|| Error::invalid(field))
}
