//! Integration settings and a log of delivered items.
#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits equal length and capacity"
)]
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]
wit_bindgen::generate!({
    world: "wamn-integration:component/wamn-integration@0.1.0",
    path: [
        "../../../../wit/wamn-node",
        "../../../../wit/wamn-log",
        "../../../../wit/wamn-postgres",
        "../../../target/wamn/wamn_integration/wit",
        "wit/authored.wit",
    ],
    generate_all,
    async: true,
});

struct Component;
#[cfg(target_arch = "wasm32")]
export!(Component);

use wamn::node::types::{ErrorDetail, NodeError};

fn invalid(message: &str) -> NodeError {
    NodeError::InvalidInput(ErrorDetail {
        message: message.to_owned(),
        code: Some("invalid_input".into()),
    })
}

fn statement_error(error: &wamn_guest::postgres_statements::StatementError) -> NodeError {
    use wamn_guest::postgres_statements::StatementErrorType;
    let code = match error.type_() {
        StatementErrorType::SerializationFailure | StatementErrorType::ConnectionUnavailable => {
            "retry"
        }
        StatementErrorType::StatementTimeout => "timeout",
        _ => "internal_error",
    };
    let detail = ErrorDetail {
        message: error.to_string(),
        code: Some(code.into()),
    };
    if code == "internal_error" {
        NodeError::Terminal(detail)
    } else {
        NodeError::Retryable(detail)
    }
}

// Keep operation validation and typed outcomes, but return SQL failures through
// the existing NodeError boundary, whose message can carry the cause.
macro_rules! export_operation {
    ($contract:ident, $operation:ident, $item:ident, $outcome:ident, $error:ident, $state:expr, $handler:path $(,)?) => {
        impl $contract::Guest for super::Component {
            async fn run(
                _context: super::wamn::node::types::NodeContext,
                input: Vec<$contract::$item>,
            ) -> Result<Vec<$contract::$outcome>, super::NodeError> {
                $operation::validate(&input).map_err(|error| super::invalid(error.context()))?;
                let mut state = ($state, None);
                let rows = $operation::run(input, &mut state, async |state, request| {
                    if state.1.is_some() {
                        return Err($contract::$error::InternalError);
                    }
                    $handler(&mut state.0, request).await.map_err(|error| {
                        state.1 = Some(error);
                        $contract::$error::InternalError
                    })
                })
                .await;
                match state.1 {
                    Some(error) => Err(error),
                    None => Ok(rows),
                }
            }
        }
    };
}

mod log;
mod setting;
