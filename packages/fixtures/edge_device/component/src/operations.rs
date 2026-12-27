use crate::exports::edge_device::{
    counter::ask, label::print, reading::publish, reading::send, weight::read,
};
use crate::wamn::connection::http::{self, Header, Request};
use crate::wamn::device::bytes::{self, DeviceError};
use crate::wamn::node::types::{ErrorDetail, NodeContext, NodeError};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use wamn_guest::topic;

mod reading_send {
    use super::send as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/edge_device/wit/reading_send_operation.rs"
    ));
}

impl send::Guest for crate::Component {
    async fn run(
        _: NodeContext,
        input: reading_send::Input,
    ) -> Result<reading_send::Output, NodeError> {
        reading_send::validate(&input).map_err(|error| {
            NodeError::InvalidInput(ErrorDetail {
                message: error.context().into(),
                code: Some("invalid_input".into()),
            })
        })?;
        let mut answers = Vec::with_capacity(input.len());
        for item in input {
            let request_id = item.request_id;
            let outcome = wamn_guest::data_access::operation::call(
                item.input,
                &mut (),
                reading_send::normalize,
                send::SendError::InvalidInput,
                async |(), request| post(&request_id, request.frame.trim()).await,
            )
            .await;
            answers.push(send::SendOutcome {
                request_id,
                outcome,
            });
        }
        Ok(answers)
    }
}

async fn post(request_id: &str, frame: &str) -> Result<send::SendResult, send::SendError> {
    if frame.is_empty() {
        return Err(send::SendError::InvalidInput(send::InvalidInputDetail {
            field: "value.frame".into(),
        }));
    }
    let body = json!([{"request_id": request_id, "idempotency_key": request_id, "label": frame}]);
    let response = http::send(Request {
        requirement: "readings".into(),
        method: "POST".into(),
        path_and_query: "/counter/create".into(),
        headers: vec![Header {
            name: "content-type".into(),
            value: b"application/json".to_vec(),
        }],
        body: Some(body.to_string().into_bytes()),
        idempotency_key: None,
    })
    .await
    .map_err(|_| send::SendError::InternalError)?;
    if response.status != 202 {
        return Err(send::SendError::InternalError);
    }
    Ok(send::SendResult {
        status: response.status.into(),
    })
}

mod reading_publish {
    use super::publish as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/edge_device/wit/reading_publish_operation.rs"
    ));
}

async fn publish_reading(
    (): &mut (),
    request: publish::PublishRequest,
) -> Result<publish::PublishResult, publish::PublishError> {
    let frame = request.frame.trim();
    if frame.is_empty() {
        return Err(publish::PublishError::InvalidInput(
            publish::InvalidInputDetail {
                field: "value.frame".into(),
            },
        ));
    }
    let body = json!({"frame": frame, "captured_at": request.captured_at}).to_string();
    topic::publish("edge_device.reading.captured", body)
        .await
        .map_err(|error| match error {
            topic::PublishError::Unavailable => publish::PublishError::Unavailable,
            topic::PublishError::InvalidTopic(_)
            | topic::PublishError::TooLarge
            | topic::PublishError::ReadOperation => publish::PublishError::InternalError,
        })?;
    Ok(publish::PublishResult { published: true })
}

reading_publish::export_operation!(
    crate::Component,
    publish,
    crate::wamn::node::types,
    (),
    publish_reading,
    reading_publish
);

mod counter_ask {
    use super::ask as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/edge_device/wit/counter_ask_operation.rs"
    ));
}

async fn get((): &mut (), request: ask::AskRequest) -> Result<ask::AskResult, ask::AskError> {
    let id = Value::String(request.id).to_string();
    let query = utf8_percent_encode(&id, NON_ALPHANUMERIC);
    let response = http::send(Request {
        requirement: "platform".into(),
        method: "GET".into(),
        path_and_query: format!("/counter/get?id={query}"),
        headers: Vec::new(),
        body: None,
        idempotency_key: None,
    })
    .await
    .map_err(|_| ask::AskError::InternalError)?;
    if !(200..300).contains(&response.status) {
        return Err(ask::AskError::InternalError);
    }
    let answer: Value =
        serde_json::from_slice(&response.body).map_err(|_| ask::AskError::InternalError)?;
    let label = answer[0]["value"]["label"]
        .as_str()
        .ok_or(ask::AskError::InternalError)?;
    Ok(ask::AskResult {
        label: label.into(),
    })
}

counter_ask::export_operation!(
    crate::Component,
    ask,
    crate::wamn::node::types,
    (),
    get,
    counter_ask
);

mod label_print {
    use super::print as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/edge_device/wit/label_print_operation.rs"
    ));
}

async fn print_label(
    (): &mut (),
    request: print::PrintRequest,
) -> Result<print::PrintResult, print::PrintError> {
    bytes::write("printer".into(), request.text.into_bytes())
        .await
        .map_err(|_| print::PrintError::InternalError)?;
    Ok(print::PrintResult { sent: true })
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
        "/../../../target/wamn/edge_device/wit/weight_read_operation.rs"
    ));
}

async fn read_weight(
    (): &mut (),
    request: read::ReadRequest,
) -> Result<read::ReadResult, read::ReadError> {
    let answer = bytes::ask("scale-command".into(), request.command.into_bytes())
        .await
        .map_err(|error| match error {
            DeviceError::Timeout => read::ReadError::Timeout,
            DeviceError::TooLarge => read::ReadError::TooLarge,
            DeviceError::Unbound | DeviceError::Transport(_) => read::ReadError::InternalError,
        })?;
    let line = String::from_utf8(answer).map_err(|_| read::ReadError::InternalError)?;
    Ok(read::ReadResult { line })
}

weight_read::export_operation!(
    crate::Component,
    read,
    crate::wamn::node::types,
    (),
    read_weight,
    weight_read
);
