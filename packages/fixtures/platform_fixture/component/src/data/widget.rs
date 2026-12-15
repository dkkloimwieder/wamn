//! The three custom `widget` operations.

use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Connection, Transaction};

use crate::data::scalar;
use crate::data::statements::wamn::{
    widget_archive, widget_list, widget_record_batch as batch_sql,
};

#[doc(inline)]
pub use crate::data::statements::wamn::widget_archive::ArchiveRow;
#[doc(inline)]
pub use crate::data::statements::wamn::widget_list::ListRow;
#[doc(inline)]
pub use crate::data::statements::wamn::widget_record_batch::FindWidgetRow;

/// One `widget.record_batch` line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Line {
    pub widget_id: String,
    pub amount: String,
}

/// The `widget.record_batch` command value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Batch {
    pub note: Option<String>,
    pub maker_id: Option<String>,
    pub line: Vec<Line>,
}

/// Lock one widget and confirm the revision the caller last read.
///
/// # Errors
///
/// Returns the refusal that the operation contract declares.
pub async fn archive(
    transaction: &mut Transaction,
    id: &str,
    expected_edit_version: i32,
) -> Result<ArchiveRow, Error> {
    let id = scalar::uuid("id", id)?;
    let row = widget_archive::archive(transaction, id)
        .await
        .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "widget.archive"))?;
    if row.edit_version != expected_edit_version {
        return Err(Error::conflict(
            i64::from(expected_edit_version),
            i64::from(row.edit_version),
        ));
    }
    Ok(row)
}

/// List every widget in id order.
///
/// # Errors
///
/// Returns the refusal that the operation contract declares.
pub async fn list(connection: &mut Connection) -> Result<Vec<ListRow>, Error> {
    widget_list::list(connection)
        .await
        .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "widget.list"))
}

/// Record one batch of lines in the transaction the host began for the
/// operation, and answer the widget of its first line in `widget_id` order.
///
/// # Errors
///
/// Returns the refusal that the operation contract declares.
pub async fn record_batch(
    transaction: &mut Transaction,
    batch: &Batch,
) -> Result<FindWidgetRow, Error> {
    let mut lines = batch
        .line
        .iter()
        .map(|line| {
            Ok((
                scalar::uuid("value.line[].widget_id", &line.widget_id)?.0,
                scalar::positive_numeric("value.line[].amount", &line.amount)?.0,
            ))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    lines.sort();
    if lines.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(Error::invalid("value.line[].widget_id"));
    }
    if let Some(maker_id) = batch.maker_id.as_deref() {
        scalar::uuid("value.maker_id", maker_id)?;
    }
    let (widget_id, _) = lines.swap_remove(0);
    batch_sql::find_widget(
        transaction,
        wamn_guest::postgres_statements::Uuid(widget_id),
    )
    .await
    .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "widget.record_batch"))
}
