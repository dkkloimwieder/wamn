use crate::exports::edge_caller::{label::print, weight::read};
use crate::wamn::connection::http::{self, ConnectionError, Request};
use serde_json::{Value, json};

async fn post(
    device: String,
    path: &str,
    id: &str,
    value: Value,
) -> Result<http::Response, ConnectionError> {
    http::send(Request {
        requirement: device,
        method: "POST".into(),
        path_and_query: path.into(),
        headers: Vec::new(),
        body: Some(
            json!([{"request_id": id, "value": value}])
                .to_string()
                .into_bytes(),
        ),
        idempotency_key: None,
    })
    .await
}

// Each generated interface has its own error type.
macro_rules! connection_errors {
    ($operation:ident, $error:ident) => {
        impl From<ConnectionError> for $operation::$error {
            fn from(error: ConnectionError) -> Self {
                match error {
                    ConnectionError::Unbound => Self::Unbound,
                    ConnectionError::Incompatible => Self::Incompatible,
                    ConnectionError::AuthorityDenied => Self::AuthorityDenied,
                    ConnectionError::AttestationInvalid => Self::AttestationInvalid,
                    ConnectionError::CredentialUnavailable => Self::CredentialUnavailable,
                    ConnectionError::Timeout => Self::Timeout,
                    ConnectionError::Transport(body) => {
                        Self::Transport($operation::TransportDetail { body })
                    }
                    ConnectionError::Unauthorized => Self::Unauthorized,
                }
            }
        }
    };
}

connection_errors!(print, PrintError);
connection_errors!(read, ReadError);

mod label_print {
    use super::print as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/edge_caller/wit/label_print_operation.rs"
    ));
}

async fn print_label(
    (): &mut (),
    request: print::PrintRequest,
) -> Result<print::PrintResult, print::PrintError> {
    let response = post(
        request.device,
        "/label/print",
        &request.print_id,
        json!({"text": request.text}),
    )
    .await?;
    Ok(print::PrintResult {
        status: response.status.into(),
        body: String::from_utf8(response.body).map_err(|_| print::PrintError::InternalError)?,
    })
}

label_print::export_operation!(
    crate::Component,
    print,
    crate::wamn::node::types,
    (),
    print_label,
    label_print
);

mod weight_read {
    use super::read as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/edge_caller/wit/weight_read_operation.rs"
    ));
}

async fn read_weight(
    (): &mut (),
    request: read::ReadRequest,
) -> Result<read::ReadResult, read::ReadError> {
    let response = post(
        request.device,
        "/weight/read",
        &request.read_id,
        json!({"command": request.command}),
    )
    .await?;
    Ok(read::ReadResult {
        status: response.status.into(),
        body: String::from_utf8(response.body).map_err(|_| read::ReadError::InternalError)?,
    })
}

weight_read::export_operation!(
    crate::Component,
    read,
    crate::wamn::node::types,
    (),
    read_weight,
    weight_read
);
