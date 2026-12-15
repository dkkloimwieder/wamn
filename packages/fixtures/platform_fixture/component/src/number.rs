use crate::data::generated::sequences::{gapless_label, label, pick_label};
use wamn_guest::postgres_statements::Transaction;

use crate::exports::platform_fixture::number::issue as contract;

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/platform_fixture/wit/number_issue_operation.rs"
    ));
}

async fn handle(
    transaction: &mut Transaction,
    request: contract::IssueRequest,
) -> Result<contract::IssueResult, contract::IssueError> {
    let key = pick_label::PickLabelKey {
        batch_id: request.batch_id,
    };
    let result = async {
        let records = crate::data::count_widgets(transaction).await?;
        let bare_before = match label::peek().await {
            Ok(number) => Some(number),
            Err(error) if error.sqlstate() == Some("P0002") => None,
            Err(error) => return Err(error),
        };
        Ok::<_, wamn_guest::postgres_statements::StatementError>(contract::IssueResult {
            records,
            bare_before,
            bare: label::next().await?,
            bare_peek: label::peek().await?,
            gapless: gapless_label::next().await?,
            gapless_peek: gapless_label::peek().await?,
            keyed: pick_label::next(key.clone()).await?,
            keyed_peek: pick_label::peek(key).await?,
        })
    }
    .await;
    result.map_err(|_| operation::map_error("internal_error", |_| None))
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    handle,
    operation
);
