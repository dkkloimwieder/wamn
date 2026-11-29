//! The `widget_maker.list` projection.

use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::Connection;

use crate::data::statements::wamn::widget_maker_list;

#[doc(inline)]
pub use crate::data::statements::wamn::widget_maker_list::ListRow;

/// List every widget maker in name order.
///
/// # Errors
///
/// Returns the refusal that the operation contract declares.
pub async fn list(connection: &mut Connection) -> Result<Vec<ListRow>, Error> {
    widget_maker_list::list(connection)
        .await
        .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "widget_maker.list"))
}
