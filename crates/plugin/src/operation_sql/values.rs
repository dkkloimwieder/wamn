//! SQLx value conversion for the PostgreSQL guest interface.

use std::{error::Error, fmt, num::IntErrorKind, str::FromStr};

use chrono::{DateTime, Utc};
use sqlx::postgres::{PgArgumentBuffer, PgRow, PgStatement, PgTypeInfo, PgValueFormat, PgValueRef};
use sqlx::query::Query;
use sqlx::types::{BigDecimal, Json};
use sqlx::{
    Column as _, Decode, Encode, Row as _, Statement as _, Type, TypeInfo as _, ValueRef as _,
};

use wamn_postgres::{SqlError, map_pg_error};

use super::SqlValue;

pub fn columns_of(stmt: &PgStatement) -> Vec<String> {
    stmt.columns()
        .iter()
        .map(|column| column.name().to_owned())
        .collect()
}

pub fn decode_row(row: &PgRow) -> Result<Vec<SqlValue>, SqlError> {
    (0..row.len())
        .map(|index| {
            let value = row
                .try_get_raw(index)
                .map_err(|error| map_pg_error(&error))?;
            if value.is_null() {
                return Ok(SqlValue::Null);
            }
            let decoded = match value.type_info().name() {
                "BOOL" => SqlValue::Boolean(row.try_get(index).map_err(|e| map_pg_error(&e))?),
                "INT2" => SqlValue::Int32(i32::from(
                    row.try_get::<i16, _>(index).map_err(|e| map_pg_error(&e))?,
                )),
                "INT4" => SqlValue::Int32(row.try_get(index).map_err(|e| map_pg_error(&e))?),
                "INT8" => SqlValue::Int64(row.try_get(index).map_err(|e| map_pg_error(&e))?),
                "FLOAT4" => SqlValue::Float64(f64::from(
                    row.try_get::<f32, _>(index).map_err(|e| map_pg_error(&e))?,
                )),
                "FLOAT8" => SqlValue::Float64(row.try_get(index).map_err(|e| map_pg_error(&e))?),
                "BYTEA" => SqlValue::Bytes(row.try_get(index).map_err(|e| map_pg_error(&e))?),
                "NUMERIC" => SqlValue::Numeric(
                    row.try_get::<Numeric, _>(index)
                        .map_err(|e| map_pg_error(&e))?
                        .0,
                ),
                "TIMESTAMPTZ" => SqlValue::Timestamptz(wamn_scalar::format_timestamptz(
                    row.try_get(index).map_err(|e| map_pg_error(&e))?,
                )),
                "JSON" | "JSONB" => SqlValue::Json(
                    row.try_get::<Json<Box<serde_json::value::RawValue>>, _>(index)
                        .map_err(|e| map_pg_error(&e))?
                        .0
                        .get()
                        .to_owned(),
                ),
                "UUID" => SqlValue::Uuid(
                    row.try_get::<uuid::Uuid, _>(index)
                        .map_err(|e| map_pg_error(&e))?
                        .to_string(),
                ),
                "TEXT" | "VARCHAR" | "CHAR" | "NAME" | "UNKNOWN" => {
                    SqlValue::Text(row.try_get(index).map_err(|e| map_pg_error(&e))?)
                }
                other => {
                    return Err(SqlError::QueryError((
                        "WAMN1".into(),
                        format!("unsupported column type {other}"),
                    )));
                }
            };
            Ok(decoded)
        })
        .collect()
}

pub(super) fn checkout_pg_error(_: wamn_postgres::CheckoutError) -> SqlError {
    SqlError::ConnectionUnavailable
}

/// SQLx decodes finite decimals. PostgreSQL also permits three non-finite values.
struct Numeric(String);

impl Type<sqlx::Postgres> for Numeric {
    fn type_info() -> PgTypeInfo {
        BigDecimal::type_info()
    }
}

impl<'r> Decode<'r, sqlx::Postgres> for Numeric {
    fn decode(value: PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        if value.format() == PgValueFormat::Text {
            return Ok(Self(value.as_str()?.to_owned()));
        }
        decode_binary_numeric(value.as_bytes()?, || BigDecimal::decode(value)).map(Self)
    }
}

fn decode_binary_numeric(
    bytes: &[u8],
    decode_decimal: impl FnOnce() -> Result<BigDecimal, sqlx::error::BoxDynError>,
) -> Result<String, sqlx::error::BoxDynError> {
    // The header contains ndigits, weight, sign, and dscale in network byte order.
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

    // SQLx derives the scale from the stored groups of four digits.
    let scale = i64::from(u16::from_be_bytes([scale_hi, scale_lo]));
    let mut decimal = decode_decimal()?;
    if decimal.fractional_digit_count() != scale {
        decimal = decimal.with_scale(scale);
    }
    Ok(decimal.to_plain_string())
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

fn encode_numeric(
    text: &str,
    buffer: &mut PgArgumentBuffer,
) -> Result<sqlx::encode::IsNull, NumericEncodeError> {
    let special = match text {
        "NaN" => Some(0xc0),
        "Infinity" => Some(0xd0),
        "-Infinity" => Some(0xf0),
        _ => None,
    };
    if let Some(sign) = special {
        buffer.extend_from_slice(&[0, 0, 0, 0, sign, 0, 0, 0]);
        return Ok(sqlx::encode::IsNull::No);
    }

    let decimal: BigDecimal = text.parse().map_err(numeric_parse_error)?;
    let (coefficient, scale) = decimal.into_bigint_and_scale();
    let out_of_range = || NumericEncodeError {
        type_: NumericEncodeErrorType::OutOfRange,
        source: None,
    };

    // PostgreSQL stores the scale in 14 bits, including for zero.
    const MAX_SCALE: u16 = 16_383;
    const MAX_WHOLE_DIGITS: i64 = 131_072;
    let scale_on_wire = u16::try_from(scale.max(0))
        .ok()
        .filter(|&scale| scale <= MAX_SCALE)
        .ok_or_else(out_of_range)?;
    if coefficient.bits() == 0 {
        buffer.extend_from_slice(&[0; 6]);
        buffer.extend_from_slice(&scale_on_wire.to_be_bytes());
        return Ok(sqlx::encode::IsNull::No);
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
        buffer.extend_from_slice(&field);
    }
    buffer.extend_from_slice(&numeric_group(first, first_width).to_be_bytes());
    for group in rest.chunks(4) {
        buffer.extend_from_slice(&numeric_group(group, 4).to_be_bytes());
    }
    Ok(sqlx::encode::IsNull::No)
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
    source: sqlx::error::BoxDynError,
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
            None => map_pg_error(&sqlx::Error::Encode(Box::new(error))),
        }
    }
}

/// A guest value binds with its native PostgreSQL type.
#[derive(Debug)]
pub struct PgParam<'a>(pub &'a SqlValue, pub Option<&'a PgTypeInfo>);

impl<'a> PgParam<'a> {
    pub fn prepared(value: &'a SqlValue, statement: &'a PgStatement, index: usize) -> Self {
        let ty = match statement.parameters() {
            Some(sqlx::Either::Left(parameters)) => parameters.get(index),
            _ => None,
        };
        Self(value, ty)
    }

    pub(super) fn bind_to(
        self,
        query: &mut Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
        index: usize,
    ) -> Result<(), BindError> {
        query.try_bind(self).map_err(|source| BindError {
            parameter: index + 1,
            source,
        })
    }
}

impl Type<sqlx::Postgres> for PgParam<'_> {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(sqlx::postgres::types::Oid(0))
    }
    fn compatible(_: &PgTypeInfo) -> bool {
        true
    }
}

impl Encode<'_, sqlx::Postgres> for PgParam<'_> {
    fn produces(&self) -> Option<PgTypeInfo> {
        if let Some(ty) = self.1 {
            return Some(ty.clone());
        }
        Some(match self.0 {
            SqlValue::Null => Self::type_info(),
            SqlValue::Boolean(_) => <bool as Type<sqlx::Postgres>>::type_info(),
            SqlValue::Int32(_) => <i32 as Type<sqlx::Postgres>>::type_info(),
            SqlValue::Int64(_) => <i64 as Type<sqlx::Postgres>>::type_info(),
            SqlValue::Float64(_) => <f64 as Type<sqlx::Postgres>>::type_info(),
            SqlValue::Bytes(_) => <Vec<u8> as Type<sqlx::Postgres>>::type_info(),
            SqlValue::Text(_) => <String as Type<sqlx::Postgres>>::type_info(),
            SqlValue::Numeric(_) => BigDecimal::type_info(),
            SqlValue::Timestamptz(_) => <DateTime<Utc> as Type<sqlx::Postgres>>::type_info(),
            SqlValue::Json(_) => <Json<serde_json::Value> as Type<sqlx::Postgres>>::type_info(),
            SqlValue::Uuid(_) => <uuid::Uuid as Type<sqlx::Postgres>>::type_info(),
        })
    }

    fn encode_by_ref(
        &self,
        buffer: &mut PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        match self.0 {
            SqlValue::Null => Ok(sqlx::encode::IsNull::Yes),
            SqlValue::Boolean(value) => {
                <bool as Encode<sqlx::Postgres>>::encode_by_ref(value, buffer)
            }
            SqlValue::Int32(value) if self.1.is_some_and(|ty| ty.name() == "INT2") => {
                <i16 as Encode<sqlx::Postgres>>::encode_by_ref(&i16::try_from(*value)?, buffer)
            }
            SqlValue::Int32(value) => <i32 as Encode<sqlx::Postgres>>::encode_by_ref(value, buffer),
            SqlValue::Int64(value) => <i64 as Encode<sqlx::Postgres>>::encode_by_ref(value, buffer),
            SqlValue::Float64(value) if self.1.is_some_and(|ty| ty.name() == "FLOAT4") => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "PostgreSQL REAL requires f32 rounding; finite overflow is rejected below"
                )]
                let narrowed = *value as f32;
                if value.is_finite() && !narrowed.is_finite() {
                    return Err("value is outside the PostgreSQL REAL range".into());
                }
                <f32 as Encode<sqlx::Postgres>>::encode_by_ref(&narrowed, buffer)
            }
            SqlValue::Float64(value) => {
                <f64 as Encode<sqlx::Postgres>>::encode_by_ref(value, buffer)
            }
            SqlValue::Bytes(value) => {
                <Vec<u8> as Encode<sqlx::Postgres>>::encode_by_ref(value, buffer)
            }
            SqlValue::Text(value) => {
                <String as Encode<sqlx::Postgres>>::encode_by_ref(value, buffer)
            }
            SqlValue::Numeric(value) => Ok(encode_numeric(value, buffer)?),
            SqlValue::Timestamptz(value) => {
                <DateTime<Utc> as Encode<sqlx::Postgres>>::encode_by_ref(
                    &value.parse::<DateTime<Utc>>()?,
                    buffer,
                )
            }
            SqlValue::Json(value) => {
                <Json<Box<serde_json::value::RawValue>> as Encode<sqlx::Postgres>>::encode_by_ref(
                    &Json(serde_json::from_str::<Box<serde_json::value::RawValue>>(
                        value,
                    )?),
                    buffer,
                )
            }
            SqlValue::Uuid(value) => <uuid::Uuid as Encode<sqlx::Postgres>>::encode_by_ref(
                &value.parse::<uuid::Uuid>()?,
                buffer,
            ),
        }
    }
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
            let mut buffer = PgArgumentBuffer::default();
            match PgParam(&SqlValue::Numeric(text), None).encode_by_ref(&mut buffer) {
                Ok(sqlx::encode::IsNull::No) => {
                    let expected: Vec<u8> = expected.into_iter().flat_map(u16::to_be_bytes).collect();
                    if *buffer != expected {
                        errors.push(format!("{name}: incorrect numeric bytes"));
                    }
                }
                Ok(sqlx::encode::IsNull::Yes) => errors.push(format!("{name}: encoded as NULL")),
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
            let mut query = sqlx::query("SELECT $1::int4, $2::numeric").bind(1_i32);
            let value = SqlValue::Numeric(text.into());
            let error = PgParam(&value, None)
                .bind_to(&mut query, 1)
                .map_err(SqlError::from)
                .expect_err("invalid numeric parameter must fail before execution");
            let SqlError::QueryError((state, _)) = error else {
                panic!("{text}: {error}");
            };
            assert_eq!(state, expected, "{text} must return an input error");
        }
    }

    #[test]
    fn binary_numeric_preserves_postgres_text() {
        // Each fixture contains the four header fields and any base-10000 digits.
        let cases: &[(&[u16], Option<&str>, &str)] = &[
            (&[2, 0, 0, 3, 1, 1250], Some("1.1250"), "1.125"),
            (&[2, 0, 0, 4, 1, 1250], Some("1.1250"), "1.1250"),
            (&[0, 0, 0, 0], Some("0"), "0"),
            (&[0, 0, 0, 2], Some("0"), "0.00"),
            (&[0, 0, 0xc000, 0], None, "NaN"),
            (&[0, 0, 0xd000, 0], None, "Infinity"),
            (&[0, 0, 0xf000, 0], None, "-Infinity"),
            (
                &[9, 7, 0x4000, 5, 12, 3456, 7890, 1234, 5678, 9012, 3456, 7890, 1200],
                Some("-123456789012345678901234567890.1200"),
                "-123456789012345678901234567890.12000",
            ),
        ];
        for &(fields, decimal, expected) in cases {
            let bytes: Vec<u8> = fields.iter().flat_map(|field| field.to_be_bytes()).collect();
            // SQLx keeps PgValueRef construction private. Supply its finite decode result.
            let text = decode_binary_numeric(&bytes, || {
                Ok(decimal.expect("expected a finite numeric").parse()?)
            })
            .expect("decode binary numeric");
            assert_eq!(text, expected);
        }
    }
}
