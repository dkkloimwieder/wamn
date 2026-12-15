//! Take or read document numbers in the operation transaction.

use super::{SqlValue, StatementError, Transaction, decode_one, wire};
use std::collections::BTreeMap;

/// Take a number in this transaction. Unkeyed counters need `gapless` to return a value on rollback.
pub async fn next_number(
    transaction: &mut Transaction,
    name: &str,
    keys: &[(&str, Option<String>)],
) -> Result<String, StatementError> {
    number(
        transaction,
        "SELECT platform.next_number($1, $2::text::json) AS number",
        name,
        keys,
    )
    .await?
    .ok_or_else(|| StatementError::invalid_result("number sequence", "missing allocated number"))
}

/// Read the last issued number without advancing its counters.
pub async fn peek_number(
    transaction: &mut Transaction,
    name: &str,
    keys: &[(&str, Option<String>)],
) -> Result<String, StatementError> {
    number(
        transaction,
        "SELECT platform.peek_number($1, $2::text::json) AS number",
        name,
        keys,
    )
    .await?
    .ok_or_else(|| number_error("P0002", "counter has issued no number"))
}

/// Encode named text or null values for the PostgreSQL numbering functions.
pub fn number_keys(keys: &[(&str, Option<String>)]) -> Result<String, StatementError> {
    let mut fields = BTreeMap::new();
    for (field, value) in keys {
        if fields.insert(*field, value.as_deref()).is_some() {
            return Err(number_error("22023", "number key is given twice"));
        }
    }
    serde_json::to_string(&fields)
        .map_err(|_| StatementError::invalid_result("number sequence", "invalid keys"))
}

fn number_error(code: &str, message: &str) -> StatementError {
    StatementError::from_postgres(wire::PgError::QueryError((
        code.to_owned(),
        message.to_owned(),
    )))
}

async fn number(
    transaction: &mut Transaction,
    sql: &'static str,
    name: &str,
    keys: &[(&str, Option<String>)],
) -> Result<Option<String>, StatementError> {
    let rows = transaction
        .query(
            sql,
            vec![
                SqlValue::Text(name.to_owned()),
                SqlValue::Text(number_keys(keys)?),
            ],
        )
        .await?;
    decode_one("number sequence", rows, |row| row.decode("number"))
}
