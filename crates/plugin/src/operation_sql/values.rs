//! SQLx value conversion for the PostgreSQL guest interface.

use std::{error::Error, fmt, num::IntErrorKind, str::FromStr};

use bytes::BytesMut;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use sqlx::types::BigDecimal;
use tokio_postgres::types::{FromSql, IsNull, Json, Kind, ToSql, Type};
use tokio_postgres::{Row, Statement};

use wamn_postgres::{SqlError, map_guest_error};

use super::SqlValue;

type ValueError = Box<dyn Error + Send + Sync>;

pub(super) fn columns_of(stmt: &Statement) -> Vec<String> {
    stmt.columns()
        .iter()
        .map(|column| column.name().to_owned())
        .collect()
}

struct RawValue<'a>(&'a [u8]);

impl<'a> FromSql<'a> for RawValue<'a> {
    fn accepts(_: &Type) -> bool {
        true
    }

    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, ValueError> {
        Ok(Self(raw))
    }
}

/// Decode a row. `search_path` names the schema whose types need no qualifier.
pub(super) fn decode_row(row: &Row, search_path: Option<&str>) -> Result<Vec<SqlValue>, SqlError> {
    row.columns()
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let raw = row
                .try_get::<_, Option<RawValue<'_>>>(index)
                .map_err(|error| map_guest_error(&error))?;
            let Some(RawValue(raw)) = raw else {
                return Ok(SqlValue::Null);
            };
            let type_ = column.type_();
            match decode_value(type_, raw) {
                Ok(Some(value)) => Ok(value),
                Ok(None) => Err(SqlError::QueryError((
                    "WAMN1".into(),
                    format!(
                        "unsupported column type {}",
                        postgres_type_name(type_, search_path)
                    ),
                ))),
                Err(source) => Err(SqlError::QueryError((
                    "XX000".into(),
                    sqlx::Error::ColumnDecode {
                        index: index.to_string(),
                        source,
                    }
                    .to_string(),
                ))),
            }
        })
        .collect()
}

/// The type name that SQLx reports: its upper-case name for a type in SQLx's
/// list, and PostgreSQL's `regtype` text for every other type.
fn postgres_type_name(type_: &Type, search_path: Option<&str>) -> String {
    match *type_ {
        Type::CHAR => "\"CHAR\"".into(),
        Type::BPCHAR => "CHAR".into(),
        _ => match type_.kind() {
            Kind::Array(element) => format!("{}[]", postgres_type_name(element, search_path)),
            _ if sqlx_names(type_) => type_.name().to_ascii_uppercase(),
            _ if type_.schema() == "pg_catalog" || Some(type_.schema()) == search_path => {
                quote_identifier(type_.name()).into_owned()
            }
            _ => format!(
                "{}.{}",
                quote_identifier(type_.schema()),
                quote_identifier(type_.name())
            ),
        },
    }
}

/// The types that SQLx 0.9 names itself (`PgType::display_name` in
/// sqlx-postgres `type_info.rs`). Their arrays are in that list too.
fn sqlx_names(type_: &Type) -> bool {
    matches!(
        *type_,
        Type::BOOL
            | Type::BYTEA
            | Type::NAME
            | Type::INT8
            | Type::INT2
            | Type::INT4
            | Type::TEXT
            | Type::OID
            | Type::JSON
            | Type::POINT
            | Type::LSEG
            | Type::PATH
            | Type::BOX
            | Type::POLYGON
            | Type::LINE
            | Type::CIDR
            | Type::FLOAT4
            | Type::FLOAT8
            | Type::UNKNOWN
            | Type::CIRCLE
            | Type::MACADDR8
            | Type::MACADDR
            | Type::INET
            | Type::VARCHAR
            | Type::DATE
            | Type::TIME
            | Type::TIMESTAMP
            | Type::TIMESTAMPTZ
            | Type::INTERVAL
            | Type::TIMETZ
            | Type::BIT
            | Type::VARBIT
            | Type::NUMERIC
            | Type::RECORD
            | Type::UUID
            | Type::JSONB
            | Type::INT4_RANGE
            | Type::NUM_RANGE
            | Type::TS_RANGE
            | Type::TSTZ_RANGE
            | Type::DATE_RANGE
            | Type::INT8_RANGE
            | Type::JSONPATH
            | Type::MONEY
            | Type::VOID
    )
}

/// PostgreSQL's `quote_identifier`, which `regtype` output uses: it quotes a
/// name that is not plain lower case or that is a keyword other than an
/// unreserved one.
fn quote_identifier(name: &str) -> std::borrow::Cow<'_, str> {
    let plain = name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !QUOTED_KEYWORDS.split(' ').any(|keyword| keyword == name);
    if plain {
        name.into()
    } else {
        format!("\"{}\"", name.replace('"', "\"\"")).into()
    }
}

/// The PostgreSQL 18 keywords that are not unreserved (`kwlist.h`). The list
/// matches the server only while the server runs PostgreSQL 18.
const QUOTED_KEYWORDS: &str = "\
    all analyse analyze and any array as asc asymmetric authorization between bigint binary \
    bit boolean both case cast char character check coalesce collate collation column \
    concurrently constraint create cross current_catalog current_date current_role \
    current_schema current_time current_timestamp current_user dec decimal default deferrable \
    desc distinct do else end except exists extract false fetch float for foreign freeze from \
    full grant greatest group grouping having ilike in initially inner inout int integer \
    intersect interval into is isnull join json json_array json_arrayagg json_exists \
    json_object json_objectagg json_query json_scalar json_serialize json_table json_value \
    lateral leading least left like limit localtime localtimestamp merge_action national \
    natural nchar none normalize not notnull null nullif numeric offset on only or order out \
    outer overlaps overlay placing position precision primary real references returning right \
    row select session_user setof similar smallint some substring symmetric system_user table \
    tablesample then time timestamp to trailing treat trim true union unique user using values \
    varchar variadic verbose when where window with xmlattributes xmlconcat xmlelement \
    xmlexists xmlforest xmlnamespaces xmlparse xmlpi xmlroot xmlserialize xmltable";

/// SQLx's TIMESTAMPTZ decoder, with its range diagnostic for infinity and
/// for years beyond chrono's range.
fn timestamptz(raw: &[u8]) -> Result<DateTime<Utc>, ValueError> {
    let microseconds = i64::from_sql(&Type::INT8, raw)?;
    NaiveDate::from_ymd_opt(2000, 1, 1)
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .and_then(|epoch| epoch.checked_add_signed(TimeDelta::microseconds(microseconds)))
        .map(|time| time.and_utc())
        .ok_or_else(|| {
            format!(
                "Postgres TIMESTAMP out of range for NaiveDateTime: {microseconds} microseconds from 2000-01-01"
            )
            .into()
        })
}

fn decode_value(type_: &Type, raw: &[u8]) -> Result<Option<SqlValue>, ValueError> {
    Ok(Some(match *type_ {
        Type::BOOL => SqlValue::Boolean(bool::from_sql(type_, raw)?),
        Type::INT2 => SqlValue::Int32(i32::from(i16::from_sql(type_, raw)?)),
        Type::INT4 => SqlValue::Int32(i32::from_sql(type_, raw)?),
        Type::INT8 => SqlValue::Int64(i64::from_sql(type_, raw)?),
        Type::FLOAT4 => SqlValue::Float64(f64::from(f32::from_sql(type_, raw)?)),
        Type::FLOAT8 => SqlValue::Float64(f64::from_sql(type_, raw)?),
        Type::BYTEA => SqlValue::Bytes(raw.to_vec()),
        Type::NUMERIC => SqlValue::Numeric(decode_binary_numeric(raw)?),
        Type::TIMESTAMPTZ => {
            SqlValue::Timestamptz(wamn_scalar::format_timestamptz(timestamptz(raw)?))
        }
        Type::JSON | Type::JSONB => SqlValue::Json(
            Json::<&serde_json::value::RawValue>::from_sql(type_, raw)?
                .0
                .get()
                .to_owned(),
        ),
        Type::UUID => SqlValue::Uuid(uuid::Uuid::from_sql(type_, raw)?.to_string()),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            SqlValue::Text(std::str::from_utf8(raw)?.to_owned())
        }
        _ => return Ok(None),
    }))
}

pub(super) fn checkout_pg_error(_: wamn_postgres::CheckoutError) -> SqlError {
    SqlError::ConnectionUnavailable
}

fn decode_binary_numeric(bytes: &[u8]) -> Result<String, ValueError> {
    let &[_, _, _, _, sign_hi, sign_lo, scale_hi, scale_lo, ..] = bytes else {
        return Err("incomplete PostgreSQL numeric header".into());
    };
    let special = match [sign_hi, sign_lo] {
        [0xc0, 0] => Some("NaN"),
        [0xd0, 0] => Some("Infinity"),
        [0xf0, 0] => Some("-Infinity"),
        _ => None,
    };
    if let Some(special) = special {
        return Ok(special.to_owned());
    }

    let scale = i64::from(u16::from_be_bytes([scale_hi, scale_lo]));
    let mut decimal = finite_decimal(bytes)?;
    if decimal.fractional_digit_count() != scale {
        decimal = decimal.with_scale(scale);
    }
    Ok(decimal.to_plain_string())
}

fn finite_decimal(bytes: &[u8]) -> Result<BigDecimal, ValueError> {
    use std::fmt::Write as _;
    let count = u16::from_be_bytes([bytes[0], bytes[1]]);
    let weight = i16::from_be_bytes([bytes[2], bytes[3]]);
    if count == 0 {
        return Ok(BigDecimal::from(0));
    }
    if bytes.len() != 8 + usize::from(count) * 2 {
        return Err("invalid PostgreSQL numeric digit count".into());
    }
    let mut digits = String::with_capacity(usize::from(count) * 4 + 12);
    if bytes[4] == 0x40 {
        digits.push('-');
    }
    for group in bytes[8..].as_chunks::<2>().0 {
        let value = u16::from_be_bytes(*group);
        write!(digits, "{value:04}").expect("writing to String cannot fail");
    }
    let exponent = (i32::from(weight) + 1 - i32::from(count)) * 4;
    write!(digits, "e{exponent}").expect("writing to String cannot fail");
    Ok(digits.parse()?)
}

type DecimalParseError = <BigDecimal as FromStr>::Err;

#[derive(Clone, Copy, Debug)]
enum NumericEncodeErrorType {
    InvalidDecimal,
    OutOfRange,
}

#[derive(Debug)]
struct NumericEncodeError {
    type_: NumericEncodeErrorType,
    source: Option<DecimalParseError>,
}

fn numeric_parse_error(source: DecimalParseError) -> NumericEncodeError {
    let type_ = match &source {
        // BigDecimal uses Other when a decimal exponent cannot fit its scale.
        DecimalParseError::Other(_) => NumericEncodeErrorType::OutOfRange,
        DecimalParseError::ParseInt(error)
            if matches!(error.kind(), IntErrorKind::PosOverflow | IntErrorKind::NegOverflow) =>
        {
            NumericEncodeErrorType::OutOfRange
        }
        _ => NumericEncodeErrorType::InvalidDecimal,
    };
    NumericEncodeError {
        type_,
        source: Some(source),
    }
}

impl fmt::Display for NumericEncodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self.type_ {
            NumericEncodeErrorType::InvalidDecimal => "invalid PostgreSQL numeric value",
            NumericEncodeErrorType::OutOfRange => "value is outside the PostgreSQL numeric range",
        })
    }
}

impl Error for NumericEncodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_ref().map(|source| source as &dyn Error)
    }
}

fn encode_numeric(text: &str, mut append: impl FnMut(&[u8])) -> Result<(), NumericEncodeError> {
    // PostgreSQL stores the scale in 14 bits, including for zero.
    const MAX_SCALE: u16 = 16_383;
    const MAX_WHOLE_DIGITS: i64 = 131_072;
    let special = match text {
        "NaN" => Some(0xc0),
        "Infinity" => Some(0xd0),
        "-Infinity" => Some(0xf0),
        _ => None,
    };
    if let Some(sign) = special {
        append(&[0, 0, 0, 0, sign, 0, 0, 0]);
        return Ok(());
    }

    let decimal: BigDecimal = text.parse().map_err(numeric_parse_error)?;
    let (coefficient, scale) = decimal.into_bigint_and_scale();
    let out_of_range = || NumericEncodeError {
        type_: NumericEncodeErrorType::OutOfRange,
        source: None,
    };

    let scale_on_wire = u16::try_from(scale.max(0))
        .ok()
        .filter(|&scale| scale <= MAX_SCALE)
        .ok_or_else(out_of_range)?;
    if coefficient.bits() == 0 {
        append(&[0; 6]);
        append(&scale_on_wire.to_be_bytes());
        return Ok(());
    }

    let digits = coefficient.magnitude().to_radix_be(10);
    let digit_count = i64::try_from(digits.len()).expect("decimal digits fit in memory");
    let whole_digits = digit_count.saturating_sub(scale);
    if whole_digits > MAX_WHOLE_DIGITS {
        return Err(out_of_range());
    }

    // Align the base-10000 groups to the decimal point. The weight locates the
    // first group and the scale preserves any trailing fractional zeroes.
    let weight =
        i16::try_from((whole_digits - 1).div_euclid(4)).expect("limited numeric weight fits i16");
    let first_width = usize::try_from((whole_digits - 1).rem_euclid(4) + 1)
        .expect("first group has one to four digits");
    let last_nonzero = digits
        .iter()
        .rposition(|&digit| digit != 0)
        .expect("nonzero coefficient");
    let digits = &digits[..=last_nonzero];
    let (first, rest) = digits.split_at(first_width.min(digits.len()));
    // The binary protocol uses an unsigned count, even though the weight is signed.
    let count = u16::try_from(1 + rest.len().div_ceil(4)).expect("limited group count fits u16");
    let sign: u16 = if coefficient < 0.into() { 0x4000 } else { 0 };
    for field in [
        count.to_be_bytes(),
        weight.to_be_bytes(),
        sign.to_be_bytes(),
        scale_on_wire.to_be_bytes(),
    ] {
        append(&field);
    }
    append(&numeric_group(first, first_width).to_be_bytes());
    for group in rest.chunks(4) {
        append(&numeric_group(group, 4).to_be_bytes());
    }
    Ok(())
}

fn numeric_group(digits: &[u8], width: usize) -> u16 {
    digits
        .iter()
        .copied()
        .chain(std::iter::repeat_n(0, width - digits.len()))
        .fold(0, |value, digit| value * 10 + u16::from(digit))
}

#[derive(Debug)]
pub(super) struct BindError {
    parameter: usize,
    source: ValueError,
}

impl fmt::Display for BindError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Encoding argument ${} failed: {}", self.parameter, self.source
        )
    }
}

impl Error for BindError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

impl From<BindError> for SqlError {
    fn from(error: BindError) -> Self {
        match error.source.downcast_ref::<NumericEncodeError>() {
            Some(numeric) => {
                let state = match numeric.type_ {
                    NumericEncodeErrorType::OutOfRange => "22003",
                    NumericEncodeErrorType::InvalidDecimal => "22P02",
                };
                Self::QueryError((state.into(), error.to_string()))
            }
            None => Self::QueryError((
                "XX000".into(),
                sqlx::Error::Encode(Box::new(error)).to_string(),
            )),
        }
    }
}

/// A guest value and its parameter number. The prepared type directs
/// narrowing; other values keep their native binary representation.
pub(super) struct GuestParam<'a> {
    value: &'a SqlValue,
    parameter: usize,
}

impl fmt::Debug for GuestParam<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestParam")
            .field("parameter", &self.parameter)
            .finish_non_exhaustive()
    }
}

/// The guest values in parameter order.
pub(super) fn guest_params(values: &[SqlValue]) -> impl ExactSizeIterator<Item = GuestParam<'_>> {
    values.iter().enumerate().map(|(index, value)| GuestParam {
        value,
        parameter: index + 1,
    })
}

/// Guest values that report the prepared parameter count to the driver.
///
/// tokio-postgres refuses a count that differs from the statement before it
/// sends anything. With fewer values, the Bind message carries the values that
/// exist and PostgreSQL refuses it, as it does for SQLx: its SQLSTATE and
/// message, an aborted transaction that the host rolls back, and the
/// connection kept. The caller refuses more values than the statement takes.
///
/// So `len` is larger than the number of values that the iterator yields. This
/// depends on tokio-postgres 0.7.18: `encode_bind` compares `len` with the
/// statement, and `frontend::bind` counts the values that it writes. When the
/// `log` level for `tokio_postgres` is Debug, `query_raw` first collects the
/// values into a `Vec`, and the driver refuses the true count itself. The log
/// bridge in `wamn-observability` drops `tokio_postgres`, so the host never
/// takes that path.
pub(super) struct PreparedCount<I> {
    params: I,
    prepared: usize,
}

impl<'a, I: ExactSizeIterator<Item = GuestParam<'a>>> PreparedCount<I> {
    pub(super) fn new(params: I, prepared: usize) -> Self {
        debug_assert!(params.len() <= prepared, "the caller refuses extra values");
        Self { params, prepared }
    }
}

impl<'a, I: Iterator<Item = GuestParam<'a>>> Iterator for PreparedCount<I> {
    type Item = GuestParam<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let param = self.params.next()?;
        self.prepared -= 1;
        Some(param)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.prepared, Some(self.prepared))
    }
}

impl<'a, I: Iterator<Item = GuestParam<'a>>> ExactSizeIterator for PreparedCount<I> {}

impl GuestParam<'_> {
    /// The type that SQLx gives a value beyond the prepared parameters.
    fn native_type(&self) -> &'static Type {
        match self.value {
            SqlValue::Null => &Type::UNKNOWN,
            SqlValue::Boolean(_) => &Type::BOOL,
            SqlValue::Int32(_) => &Type::INT4,
            SqlValue::Int64(_) => &Type::INT8,
            SqlValue::Float64(_) => &Type::FLOAT8,
            SqlValue::Bytes(_) => &Type::BYTEA,
            SqlValue::Text(_) => &Type::TEXT,
            SqlValue::Numeric(_) => &Type::NUMERIC,
            SqlValue::Timestamptz(_) => &Type::TIMESTAMPTZ,
            SqlValue::Json(_) => &Type::JSONB,
            SqlValue::Uuid(_) => &Type::UUID,
        }
    }

    fn encode(&self, type_: &Type, buffer: &mut BytesMut) -> Result<IsNull, ValueError> {
        match self.value {
            SqlValue::Null => Ok(IsNull::Yes),
            SqlValue::Boolean(value) => value.to_sql(&Type::BOOL, buffer),
            SqlValue::Int32(value) if *type_ == Type::INT2 => {
                i16::try_from(*value)?.to_sql(type_, buffer)
            }
            SqlValue::Int32(value) => value.to_sql(&Type::INT4, buffer),
            SqlValue::Int64(value) => value.to_sql(&Type::INT8, buffer),
            SqlValue::Float64(value) if *type_ == Type::FLOAT4 => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "PostgreSQL REAL rounds to f32 and rejects finite overflow"
                )]
                let narrowed = *value as f32;
                if value.is_finite() && !narrowed.is_finite() {
                    return Err("value is outside the PostgreSQL REAL range".into());
                }
                narrowed.to_sql(type_, buffer)
            }
            SqlValue::Float64(value) => value.to_sql(&Type::FLOAT8, buffer),
            SqlValue::Bytes(value) => value.as_slice().to_sql(&Type::BYTEA, buffer),
            SqlValue::Text(value) => value.as_str().to_sql(&Type::TEXT, buffer),
            SqlValue::Numeric(value) => {
                encode_numeric(value, |bytes| buffer.extend_from_slice(bytes))?;
                Ok(IsNull::No)
            }
            SqlValue::Timestamptz(value) => value
                .parse::<DateTime<Utc>>()?
                .to_sql(&Type::TIMESTAMPTZ, buffer),
            SqlValue::Json(value) => {
                let json = serde_json::from_str::<&serde_json::value::RawValue>(value)?;
                buffer.extend_from_slice(if *type_ == Type::JSON || *type_ == Type::JSON_ARRAY {
                    b" "
                } else {
                    &[1]
                });
                buffer.extend_from_slice(json.get().as_bytes());
                Ok(IsNull::No)
            }
            SqlValue::Uuid(value) => value.parse::<uuid::Uuid>()?.to_sql(&Type::UUID, buffer),
        }
    }
}

impl ToSql for GuestParam<'_> {
    fn accepts(_: &Type) -> bool {
        true
    }

    /// A failure carries the parameter number, which the driver keeps private.
    fn to_sql(&self, type_: &Type, buffer: &mut BytesMut) -> Result<IsNull, ValueError> {
        self.encode(type_, buffer).map_err(|source| {
            Box::new(BindError {
                parameter: self.parameter,
                source,
            }) as ValueError
        })
    }

    tokio_postgres::types::to_sql_checked!();
}

/// Map a value that [`GuestParam`] could not encode.
fn bind_failure(source: ValueError) -> SqlError {
    match source.downcast::<BindError>() {
        Ok(error) => (*error).into(),
        Err(source) => SqlError::QueryError(("XX000".into(), source.to_string())),
    }
}

/// PostgreSQL's refusal of more values than the statement takes.
///
/// SQLx encodes every value before PostgreSQL counts them, so an encoding
/// error is returned first. tokio-postgres cannot send this Bind message, so
/// the host returns the refusal with PostgreSQL's SQLSTATE and text. The
/// statement name is the driver's, for example `s0` where SQLx sent `sqlx_s_1`.
pub(super) fn refuse_extra_values(
    values: &[SqlValue],
    statement: &Statement,
) -> Result<SqlError, SqlError> {
    let prepared = statement.params();
    let mut buffer = BytesMut::new();
    for param in guest_params(values) {
        let type_ = prepared
            .get(param.parameter - 1)
            .unwrap_or_else(|| param.native_type());
        buffer.clear();
        param
            .to_sql_checked(type_, &mut buffer)
            .map_err(bind_failure)?;
    }
    Ok(SqlError::QueryError((
        "08P01".into(),
        format!(
            "bind message supplies {} parameters, but prepared statement \"{}\" requires {}",
            values.len(),
            statement_name(statement),
            prepared.len()
        ),
    )))
}

/// The protocol name of a statement. tokio-postgres 0.7.18 shows it only in
/// the statement's `Debug` text, which starts with the name.
fn statement_name(statement: &Statement) -> String {
    format!("{statement:?}")
        .strip_prefix("Statement { name: \"")
        .and_then(|rest| rest.split_once('"'))
        .map_or_else(String::new, |(name, _)| name.to_owned())
}

/// Map execution errors, including the original SQLSTATE for invalid numeric input.
pub(super) fn map_query_error(error: tokio_postgres::Error) -> SqlError {
    if error.as_db_error().is_some()
        || !Error::source(&error).is_some_and(<dyn Error>::is::<BindError>)
    {
        return map_guest_error(&error);
    }
    let Some(source) = error.into_source() else {
        unreachable!("the error has a value source");
    };
    bind_failure(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_bind_encodes_postgres_values() {
        let cases = [
            (
                "normal",
                "-12345.6700".into(),
                vec![3, 1, 0x4000, 4, 1, 2345, 6700],
            ),
            ("0.00", "0.00".into(), vec![0, 0, 0, 2]),
            ("1E+5", "1E+5".into(), vec![1, 1, 0, 0, 10]),
            ("1.5e-3", "1.5e-3".into(), vec![1, 0xffff, 0, 4, 15]),
            ("NaN", "NaN".into(), vec![0, 0, 0xc000, 0]),
            ("Infinity", "Infinity".into(), vec![0, 0, 0xd000, 0]),
            ("-Infinity", "-Infinity".into(), vec![0, 0, 0xf000, 0]),
            (
                "131068 integer digits",
                "9".repeat(131_068),
                [vec![32767, 32766, 0, 0], vec![9999; 32767]].concat(),
            ),
            (
                "131069 integer digits",
                "9".repeat(131_069),
                [vec![32768, 32767, 0, 0, 9], vec![9999; 32767]].concat(),
            ),
            (
                "131072 integer digits",
                "9".repeat(131_072),
                [vec![32768, 32767, 0, 0], vec![9999; 32768]].concat(),
            ),
            ("1e131071", "1e131071".into(), vec![1, 32767, 0, 0, 1000]),
            ("1e-16382", "1e-16382".into(), vec![1, 0xf000, 0, 16382, 100]),
            ("1e-16383", "1e-16383".into(), vec![1, 0xf000, 0, 16383, 10]),
            (
                "131072 integer and 16383 fractional digits",
                format!("{}.{}", "9".repeat(131_072), "9".repeat(16_383)),
                [vec![36864, 32767, 0, 16383], vec![9999; 36863], vec![9990]].concat(),
            ),
        ];
        let mut errors = Vec::new();
        for (name, text, expected) in cases {
            let mut buffer = BytesMut::new();
            let values = [SqlValue::Numeric(text)];
            let param = guest_params(&values).next().expect("one value");
            match param.to_sql(&Type::NUMERIC, &mut buffer) {
                Ok(IsNull::No) => {
                    let expected: Vec<u8> = expected.into_iter().flat_map(u16::to_be_bytes).collect();
                    if *buffer != expected {
                        errors.push(format!("{name}: incorrect numeric bytes"));
                    }
                }
                Ok(IsNull::Yes) => errors.push(format!("{name}: encoded as NULL")),
                Err(error) => errors.push(format!("{name}: {error}")),
            }
        }
        assert!(errors.is_empty(), "{}", errors.join("\n"));
    }

    #[test]
    fn numeric_bind_refuses_input_with_postgres_sqlstate() {
        for (text, expected) in [
            ("1e131072", "22003"),
            ("1e-16384", "22003"),
            ("1e-32768", "22003"),
            ("0e-16384", "22003"),
            ("1e9223372036854775809", "22003"),
            ("1e170141183460469231731687303715884105728", "22003"),
            ("+inf", "22P02"),
            ("0x10", "22P02"),
            ("1e1_0", "22P02"),
        ] {
            // The driver encodes each value with its prepared type and stops at the first failure.
            let values = [SqlValue::Int32(1), SqlValue::Numeric(text.into())];
            let prepared = [Type::INT4, Type::NUMERIC];
            let source = guest_params(&values)
                .zip(&prepared)
                .find_map(|(param, type_)| param.to_sql_checked(type_, &mut BytesMut::new()).err())
                .expect("invalid numeric parameter must fail before execution");
            let parameter = source
                .downcast_ref::<BindError>()
                .map(|error| error.parameter);
            assert_eq!(parameter, Some(2), "{text} must name its parameter");
            let error = bind_failure(source);
            let SqlError::QueryError((state, _)) = error else {
                panic!("{text}: {error}");
            };
            assert_eq!(state, expected, "{text} must return an input error");
        }
    }

    #[test]
    fn binary_numeric_preserves_postgres_text() {
        // Each fixture contains the four header fields and any base-10000 digits.
        let cases: &[(&[u16], &str)] = &[
            (&[2, 0, 0, 3, 1, 1250], "1.125"),
            (&[2, 0, 0, 4, 1, 1250], "1.1250"),
            (&[0, 0, 0, 0], "0"),
            (&[0, 0, 0, 2], "0.00"),
            (&[0, 0, 0xc000, 0], "NaN"),
            (&[0, 0, 0xd000, 0], "Infinity"),
            (&[0, 0, 0xf000, 0], "-Infinity"),
            (
                &[9, 7, 0x4000, 5, 12, 3456, 7890, 1234, 5678, 9012, 3456, 7890, 1200],
                "-123456789012345678901234567890.12000",
            ),
        ];
        for &(fields, expected) in cases {
            let bytes: Vec<u8> = fields.iter().flat_map(|field| field.to_be_bytes()).collect();
            let text = decode_binary_numeric(&bytes).expect("decode binary numeric");
            assert_eq!(text, expected);
        }
    }

    /// WAMN1 names an app type as PostgreSQL's `regtype` text, as SQLx did.
    #[test]
    fn unsupported_app_types_keep_their_public_names() {
        let mood = Type::new(
            "mood".into(),
            90_001,
            Kind::Enum(vec!["calm".into()]),
            "receiving".into(),
        );
        let moods = Type::new(
            "_mood".into(),
            90_002,
            Kind::Array(mood),
            "receiving".into(),
        );
        assert_eq!(postgres_type_name(&moods, Some("receiving")), "mood[]");
        assert_eq!(
            postgres_type_name(&moods, Some("shipping")),
            "receiving.mood[]"
        );
        assert_eq!(postgres_type_name(&Type::INT4_ARRAY, None), "INT4[]");
    }

    /// A type outside SQLx's list keeps the `regtype` text, and a keyword is quoted.
    #[test]
    fn other_types_keep_their_regtype_names() {
        assert_eq!(postgres_type_name(&Type::PG_LSN_ARRAY, None), "pg_lsn[]");
        let order = Type::new(
            "order".into(),
            90_003,
            Kind::Enum(vec!["open".into()]),
            "receiving".into(),
        );
        assert_eq!(postgres_type_name(&order, Some("receiving")), "\"order\"");
    }

    /// An infinite TIMESTAMPTZ keeps SQLx's range diagnostic.
    #[test]
    fn infinite_timestamptz_reports_its_range() {
        let error = decode_value(&Type::TIMESTAMPTZ, &i64::MAX.to_be_bytes())
            .expect_err("infinity does not fit a timestamp");
        assert_eq!(
            error.to_string(),
            format!(
                "Postgres TIMESTAMP out of range for NaiveDateTime: {} microseconds from 2000-01-01",
                i64::MAX
            )
        );
    }
}
