//! Issue tracker application component.
#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]

mod ancestors;
mod blocker_summary;
mod dependency;
mod document_link;
mod documents;
mod edit;
mod file_link;
mod files;
mod list;
mod open;
mod reorder;
mod status_change;

mod generated {
    pub(super) mod data {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../target/wamn/wamn_issue_tracker/data/mod.rs"
        ));
    }
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/component/mod.rs"
    ));
}

wit_bindgen::generate!({
    world: "wamn-issue-tracker:component/wamn-issue-tracker@0.1.0",
    path: [
        "../../../../wit/wamn-node",
        "../../../../wit/wamn-log",
        "../../../../wit/wamn-postgres",
        "../../../target/wamn/wamn_issue_tracker/wit",
        "wit/authored.wit",
    ],
    generate_all,
    generate_unused_types: true,
    async: true,
});

use wamn_guest::data_access::error::Error;
use wamn_guest::postgres_statements::{StatementError, Transaction};

use exports::wamn_issue_tracker::{document, issue_comment};

struct Component;

const TITLE_MAX_BYTES: usize = 512;
const COMMENT_MAX_BYTES: usize = 16 * 1024;

fn check_issue_title(title: &str) -> Result<(), Error> {
    if title.trim_matches(' ').is_empty() {
        return Err(Error::invalid("title"));
    }
    check_title_size(title, "title")
}

fn check_title_size(title: &str, field: &str) -> Result<(), Error> {
    if title.len() > TITLE_MAX_BYTES {
        return Err(Error::invalid(field));
    }
    Ok(())
}

fn check_comment_body(body: &str, field: &str) -> Result<(), Error> {
    if body.len() > COMMENT_MAX_BYTES {
        return Err(Error::invalid(field));
    }
    Ok(())
}

// crates/registry/src/env_app.rs owns the AppName grammar.
fn valid_app(app: &str) -> bool {
    app.len() <= 40
        && app.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn issue_constraint_field(
    error: &StatementError,
    scheduled_start_only: bool,
    actual_start_only: bool,
) -> Option<(&'static str, &'static str)> {
    let field = match error.constraint()? {
        "issue_type_id_fkey" => return Some(("invalid_reference", "type")),
        "issue_priority_id_fkey" => return Some(("invalid_reference", "priority")),
        "issue_assignee_id_fkey" => return Some(("invalid_reference", "assignee")),
        "issue_parent_id_fkey" => return Some(("invalid_reference", "parent")),
        "issue_description_check" => "description",
        "issue_acceptance_criteria_check" => "acceptance_criteria",
        "issue_app_check" => "app",
        "issue_scheduled_start_at_scheduled_end_at_check" if scheduled_start_only => {
            "scheduled_start_at"
        }
        "issue_scheduled_start_at_scheduled_end_at_check" => "scheduled_end_at",
        "issue_actual_start_at_actual_end_at_check" if actual_start_only => "actual_start_at",
        "issue_actual_start_at_actual_end_at_check" => "actual_end_at",
        _ => return None,
    };
    Some(("invalid_input", field))
}

fn relationship_constraint_refusal(
    error: &StatementError,
) -> Option<(&'static str, Option<&'static str>)> {
    let field = match error.constraint()? {
        "issue_dependency_blocker_id_blocked_id_key"
        | "issue_document_issue_id_document_id_key"
        | "issue_file_issue_id_file_id_key" => return Some(("duplicate", None)),
        "issue_document_document_id_fkey" => "document",
        "issue_file_file_id_fkey" => "file",
        _ => return None,
    };
    Some(("invalid_reference", Some(field)))
}

impl generated::issue::get::Action for Component {}
impl generated::issue_type::get::Action for Component {}
impl generated::issue_type::query::Action for Component {}
impl generated::issue_status::get::Action for Component {}
impl generated::issue_status::query::Action for Component {}
impl generated::issue_priority::get::Action for Component {}
impl generated::issue_priority::query::Action for Component {}
impl generated::document::get::Action for Component {}
impl generated::document::query::Action for Component {}
impl generated::issue_comment::get::Action for Component {}
impl generated::issue_comment::query::Action for Component {}

fn prepare_document_create(request: &mut document::create::CreateRequest) -> Result<(), Error> {
    if !uuid::Uuid::parse_str(&request.id).is_ok_and(|id| {
        id.get_variant() == uuid::Variant::RFC4122
            && id.get_version() == Some(uuid::Version::SortRand)
    }) {
        return Err(Error::invalid("id"));
    }
    if let Some(Some(title)) = &request.title {
        check_title_size(title, "title")?;
    }
    request.body.get_or_insert_with(|| Some(String::new()));
    Ok(())
}

impl generated::document::create::Action for Component {
    async fn run(
        transaction: &mut Transaction,
        mut request: document::create::CreateRequest,
    ) -> Result<document::create::CreateResult, document::create::CreateError> {
        prepare_document_create(&mut request).map_err(|error| {
            generated::document::create::operation::map_error(error.literal(), |key| {
                error.detail(key)
            })
        })?;
        generated::document::create::default_handle(transaction, request).await
    }
}

impl generated::document::update::Action for Component {
    async fn run(
        transaction: &mut Transaction,
        request: document::update::UpdateRequest,
    ) -> Result<document::update::UpdateResult, document::update::UpdateError> {
        if let Some(Some(title)) = &request.change.title {
            check_title_size(title, "change.title").map_err(|error| {
                generated::document::update::operation::map_error(error.literal(), |key| {
                    error.detail(key)
                })
            })?;
        }
        generated::document::update::default_handle(transaction, request).await
    }
}

impl generated::issue_comment::create::Action for Component {
    async fn run(
        transaction: &mut Transaction,
        request: issue_comment::create::CreateRequest,
    ) -> Result<issue_comment::create::CreateResult, issue_comment::create::CreateError> {
        if let Some(Some(body)) = &request.body {
            check_comment_body(body, "body").map_err(|error| {
                generated::issue_comment::create::operation::map_error(error.literal(), |key| {
                    error.detail(key)
                })
            })?;
        }
        generated::issue_comment::create::default_handle(transaction, request).await
    }
}

impl generated::issue_comment::update::Action for Component {
    async fn run(
        transaction: &mut Transaction,
        request: issue_comment::update::UpdateRequest,
    ) -> Result<issue_comment::update::UpdateResult, issue_comment::update::UpdateError> {
        if let Some(Some(body)) = &request.change.body {
            check_comment_body(body, "change.body").map_err(|error| {
                generated::issue_comment::update::operation::map_error(error.literal(), |key| {
                    error.detail(key)
                })
            })?;
        }
        generated::issue_comment::update::default_handle(transaction, request).await
    }
}

#[cfg(target_arch = "wasm32")]
export!(Component);

#[cfg(test)]
mod tests {
    use super::{
        check_comment_body, check_issue_title, check_title_size, document, generated,
        prepare_document_create, valid_app,
    };
    use wamn_guest::data_access::error::Error;

    #[test]
    fn app_name_obeys_length_and_hyphen_rules() {
        let at_limit = format!("{}-a1", "a".repeat(37));
        assert!(valid_app(&at_limit));
        assert!(!valid_app(&format!("{at_limit}a")));
        for invalid in ["a--b", "-ab", "ab-", "aB"] {
            assert!(!valid_app(invalid), "accepted {invalid}");
        }
    }

    #[test]
    fn issue_title_is_bounded_in_utf8_bytes() {
        let at_limit = "é".repeat(256);
        assert_eq!(check_issue_title(&at_limit), Ok(()));
        assert!(matches!(
            check_issue_title(&format!("{at_limit}a")),
            Err(Error::InvalidInput { field, .. }) if field == "title"
        ));
        assert_eq!(check_issue_title("\u{2003}"), Ok(()));
    }

    #[test]
    fn document_title_is_bounded_in_utf8_bytes() {
        let at_limit = "é".repeat(256);
        let too_long = format!("{at_limit}a");
        for field in ["title", "change.title"] {
            assert_eq!(check_title_size(&at_limit, field), Ok(()));
            assert!(matches!(
                check_title_size(&too_long, field),
                Err(Error::InvalidInput { field: reported, .. }) if reported == field
            ));
        }
    }

    #[test]
    fn comment_body_is_bounded_in_utf8_bytes() {
        let at_limit = "é".repeat(8_192);
        let too_long = format!("{at_limit}a");
        for field in ["body", "change.body"] {
            assert_eq!(check_comment_body(&at_limit, field), Ok(()));
            assert!(matches!(
                check_comment_body(&too_long, field),
                Err(Error::InvalidInput { field: reported, .. }) if reported == field
            ));
        }
    }

    #[test]
    fn document_create_defaults_omitted_body_and_refuses_null() {
        let mut request = document::create::CreateRequest {
            id: "01934be8-588e-70b5-875d-1d53378a0c38".to_owned(),
            idempotency_key: "document-1".to_owned(),
            title: Some(Some("Document".to_owned())),
            body: None,
        };
        assert!(generated::document::create::operation::normalize(&mut request).is_ok());
        assert_eq!(prepare_document_create(&mut request), Ok(()));
        assert_eq!(request.body, Some(Some(String::new())));

        request.body = Some(None);
        assert_eq!(prepare_document_create(&mut request), Ok(()));
        let refusal = generated::document::create::operation::normalize(&mut request)
            .expect_err("an explicit null body must be refused");
        assert_eq!(refusal.field, "body");
    }
}
