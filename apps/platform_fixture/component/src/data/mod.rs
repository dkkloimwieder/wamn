//! Typed platform fixture accessors over the frozen `wamn:postgres` host service.
//!
//! Runtime access uses the generated statement accessors of the fixture
//! package, and this crate authors no SQL. The generated operations are
//! generated whole, in [`generated`]. The custom operations are authored here.

mod scalar;
mod statements;
pub mod widget;
pub mod widget_maker;

/// Count the records present when a sequence-only command runs.
///
/// # Errors
///
/// Returns the statement's database refusal.
pub async fn count_widgets(
    transaction: &mut wamn_guest::postgres_statements::Transaction,
) -> Result<i64, wamn_guest::postgres_statements::StatementError> {
    statements::wamn::number_issue::count_widgets(transaction)
        .await
        .map(|row| row.records.expect("COUNT returns a non-null value"))
}

/// Keep the claim's transaction open for the hold statement's 4 seconds.
///
/// # Errors
///
/// Returns the statement's database refusal.
pub async fn hold(
    transaction: &mut wamn_guest::postgres_statements::Transaction,
) -> Result<i64, wamn_guest::postgres_statements::StatementError> {
    statements::wamn::widget_hold::hold(transaction)
        .await
        .map(|row| row.held.expect("COUNT returns a non-null value"))
}

/// The generated operations, one module for each model, and their refusal.
#[expect(
    dead_code,
    reason = "generated data includes accessors for every declared sequence"
)]
#[expect(
    unused_imports,
    reason = "generated data exposes row types for every declared operation"
)]
#[expect(
    clippy::option_option,
    reason = "generated updates distinguish an omitted field from an explicit null"
)]
#[expect(
    clippy::struct_field_names,
    reason = "generated row fields retain their authored projection names"
)]
pub mod generated {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/platform_fixture/data/mod.rs"
    ));
}

#[cfg(test)]
mod tests {
    use wamn_guest::postgres_statements::StatementErrorType;

    use crate::data::generated::error::{Constraints, Error};
    use crate::data::generated::widget::sql;

    // The exclusion diagnostics example supplies actual PostgreSQL diagnostics,
    // and generates the fixture again with the exclusion the diagnostics name.
    #[test]
    #[ignore = "requires: env:WAMN_EXCLUSION_DIAGNOSTICS"]
    fn generated_update_exclusion_from_postgres() {
        let path = std::env::var_os("WAMN_EXCLUSION_DIAGNOSTICS")
            .filter(|value| !value.is_empty())
            .expect("WAMN_EXCLUSION_DIAGNOSTICS must name the disposable PostgreSQL diagnostics");
        let diagnostics: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("read the diagnostics"))
                .expect("the diagnostics are JSON");
        let diagnostic = &diagnostics["fixture"];
        assert_eq!(diagnostic["sqlstate"], "23P01");
        let constraint = diagnostic["constraint"]
            .as_str()
            .expect("server constraint name");
        let update = Constraints {
            unique: sql::UPDATE_UNIQUE_CONSTRAINTS,
            foreign_key: sql::UPDATE_FOREIGN_KEY_CONSTRAINTS,
            check: sql::UPDATE_CHECK_CONSTRAINTS,
            exclusion: sql::UPDATE_EXCLUSION_CONSTRAINTS,
        };
        let error = Error::from_parts(
            StatementErrorType::ExclusionViolation,
            Some(constraint),
            &update,
            "widget.update",
        );
        assert_eq!(
            error,
            Error::ExclusionViolation {
                constraint: "widget_maker_id_excl".to_owned()
            }
        );
    }
}
