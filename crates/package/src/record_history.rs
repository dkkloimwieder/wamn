//! Names and retention values for record history.

/// The suffix of every history table name. Naming reserves it.
pub const HISTORY_TABLE_SUFFIX: &str = "_history";

/// The trigger that stamps the selected columns of a relation.
pub const STAMP_TRIGGER: &str = "wamn_record_history_stamp";

/// The trigger that writes one history entry for each changed row of a logged relation.
pub const LOG_TRIGGER: &str = "wamn_record_history_log";

/// The retention of a relation that keeps no log.
pub(crate) const NO_LOG_RETENTION: &str = "none";

/// The identity column that orders the entries of one row.
const POSITION_COLUMN: &str = "position";

/// The column that names one entry. PostgreSQL generates a random UUID for it.
const ENTRY_ID_COLUMN: &str = "id";

/// The history table columns in creation order, each with its schema column type.
///
/// The history table of a package relation has no `project_id` column. Every
/// column is `NOT NULL`. PostgreSQL generates `position` and `id`.
/// The log trigger writes the other columns.
pub const HISTORY_COLUMNS: [(&str, &str); 10] = [
    (POSITION_COLUMN, "int64"),
    (ENTRY_ID_COLUMN, "uuid"),
    ("row_key", "json"),
    ("type", "text"),
    ("operation", "text"),
    ("changed_by", "uuid"),
    ("changed_at", "timestamptz"),
    ("transaction_id", "int64"),
    ("before", "json"),
    ("after", "json"),
];

/// PostgreSQL truncates an object name of 64 bytes or more.
const NAME_BYTE_LIMIT: usize = 64;

/// The history table name of a relation.
pub fn history_table_name(relation: &str) -> String {
    format!("{relation}{HISTORY_TABLE_SUFFIX}")
}

/// Whether a relation name ends with the reserved history suffix.
pub fn is_history_table_name(name: &str) -> bool {
    name.ends_with(HISTORY_TABLE_SUFFIX)
}

/// Whether every object name that the history table of `relation` derives fits in a PostgreSQL name.
///
/// The names are the NOT NULL constraint of each column, the primary key, the
/// CHECK constraints of `type` and `operation`, and the identity sequence.
pub(crate) fn history_object_names_fit(relation: &str) -> bool {
    let history = history_table_name(relation);
    HISTORY_COLUMNS
        .iter()
        .map(|(column, _)| format!("{history}_{column}_not_null"))
        .chain([
            format!("{history}_pkey"),
            format!("{history}_type_check"),
            format!("{history}_operation_check"),
            format!("{history}_{POSITION_COLUMN}_seq"),
        ])
        .all(|name| name.len() < NAME_BYTE_LIMIT)
}

/// Whether `value` is the retention of a relation that keeps a log.
///
/// The value is `unlimited` or `P<n>D`, where n is a positive whole number of
/// days with no leading zero.
pub(crate) fn is_log_retention(value: &str) -> bool {
    if value == "unlimited" {
        return true;
    }
    value
        .strip_prefix('P')
        .and_then(|rest| rest.strip_suffix('D'))
        .is_some_and(|days| {
            days.bytes().next().is_some_and(|first| first != b'0')
                && days.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::{history_object_names_fit, is_log_retention};

    #[test]
    fn log_retention_accepts_unlimited_and_whole_days_only() {
        for accepted in ["unlimited", "P1D", "P30D", "P90D", "P365D", "P1000D"] {
            assert!(is_log_retention(accepted), "{accepted}");
        }
        for refused in [
            "none",
            "",
            "P",
            "PD",
            "P0D",
            "P01D",
            "P-1D",
            "P+1D",
            "P1.5D",
            "P1W",
            "P1M",
            "P1Y",
            "PT1H",
            "P1DT1H",
            "p30d",
            "P30d",
            " P30D",
            "P30D ",
            "UNLIMITED",
        ] {
            assert!(!is_log_retention(refused), "{refused}");
        }
    }

    #[test]
    fn a_relation_name_of_32_bytes_overflows_its_history_names() {
        assert!(history_object_names_fit(&"r".repeat(31)));
        assert!(!history_object_names_fit(&"r".repeat(32)));
    }
}
