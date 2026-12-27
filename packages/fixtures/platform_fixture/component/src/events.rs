use crate::exports::platform_fixture::events::{observe, receive, track};
use crate::wamn::event::event::EventInput;
use crate::wamn::node::types::{ErrorDetail, NodeError};
use wamn_guest::postgres_statements::{StatementError, operation_transaction};

mod sql {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/platform_fixture/wamn/events_track.rs"
    ));
}

#[expect(dead_code, reason = "the handler does not read the row ID")]
mod receive_sql {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/platform_fixture/wamn/events_receive.rs"
    ));
}

fn failure(_: StatementError) -> NodeError {
    NodeError::Terminal(ErrorDetail {
        message: "counter event write failed".into(),
        code: None,
    })
}

impl track::Guest for crate::Component {
    async fn run(input: EventInput) -> Result<(), NodeError> {
        let mut transaction = operation_transaction().await.map_err(failure)?;
        let row = sql::save(&mut transaction, input.message_id, input.body)
            .await
            .map_err(failure)?;
        if row.refuse == Some(true) {
            return Err(NodeError::Terminal(ErrorDetail {
                message: "counter event refused".into(),
                code: None,
            }));
        }
        Ok(())
    }
}

impl observe::Guest for crate::Component {
    fn run(_: EventInput) -> impl Future<Output = Result<(), NodeError>> {
        std::future::ready(Ok(()))
    }
}

impl receive::Guest for crate::Component {
    async fn run(input: EventInput) -> Result<(), NodeError> {
        let mut transaction = operation_transaction().await.map_err(failure)?;
        receive_sql::save(
            &mut transaction,
            input.message_id,
            input.app,
            input.device,
            input.topic,
            input.body,
        )
        .await
        .map_err(failure)?;
        Ok(())
    }
}
