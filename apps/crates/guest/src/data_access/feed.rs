//! The change feed of a list read: its cursor and one page of changes
//! (`docs/plan/wamn-sync.md`, "Query feed (host)").
//!
//! The cursor is opaque to the client: the URL-safe base64 of
//! `<model>:<transaction>` or `<model>:<transaction>:<id>`. `transaction` is
//! the snapshot xmin the read started from. A cut page below xmin also carries
//! the transaction and the id of its last row. A page with visible rows at or
//! above xmin completes the pass and keeps its next cursor at xmin.

pub mod id;

use crate::data_access::{Invalid, cursor::id::Id, error::Error};

/// Decode the starting position for a change read.
///
/// # Errors
///
/// Returns invalid input if the cursor does not belong to this feed.
pub fn position<I: Id>(
    model: &str,
    cursor: Option<&str>,
) -> Result<(Option<i64>, Option<I>), Error> {
    let cursor = cursor
        .map(|encoded| id::decode(encoded, model))
        .transpose()
        .map_err(|Invalid| Error::invalid("cursor"))?;
    Ok(cursor.map_or((None, None), |cursor| {
        (Some(cursor.transaction), cursor.after)
    }))
}

/// Read a snapshot page and its starting cursor.
///
/// # Errors
///
/// Returns an internal error if the statement omitted a required value.
pub fn page<Raw, Row, I: Id>(
    model: &str,
    rows: Vec<Raw>,
    transaction: impl Fn(&Raw) -> Option<i64>,
    mut live_row: impl FnMut(Raw, i64) -> Result<Option<Row>, Error>,
) -> Result<(String, Vec<Row>), Error> {
    let mut end = None;
    let mut page = Vec::with_capacity(rows.len());
    for row in rows {
        let version = transaction(&row).ok_or_else(Error::internal)?;
        end = Some(version);
        if let Some(data) = live_row(row, version)? {
            page.push(data);
        }
    }
    let cursor = id::encode::<I>(
        model,
        &id::Cursor {
            transaction: end.ok_or_else(Error::internal)?,
            after: None,
        },
    )
    .map_err(|Invalid| Error::internal())?;
    Ok((cursor, page))
}

/// The metadata columns of a change statement.
#[derive(Debug)]
pub struct ChangeColumns<I> {
    pub end: Option<i64>,
    pub expired: Option<bool>,
    pub id: Option<I>,
    pub transaction: Option<i64>,
    pub present: Option<bool>,
}

/// Read a page of changes from one snapshot.
///
/// # Errors
///
/// Returns a cursor-expired error if pruning removed part of the feed.
/// Returns an internal error if the statement omitted a required value.
pub fn changes<Raw, Row, I: Id + Clone>(
    model: &str,
    cursor: Option<&str>,
    limit: i64,
    rows: Vec<Raw>,
    mut columns: impl FnMut(&mut Raw) -> ChangeColumns<I>,
    mut live_row: impl FnMut(Raw, i64) -> Result<Option<Row>, Error>,
) -> Result<id::Changes<Row, I>, Error> {
    let mut end = None;
    let mut changed = Vec::with_capacity(rows.len());
    for mut row in rows {
        let columns = columns(&mut row);
        if columns.expired == Some(true) {
            return Err(Error::cursor_expired());
        }
        let version = columns.end.ok_or_else(Error::internal)?;
        end = Some(version);
        if let (Some(id), Some(transaction)) = (columns.id, columns.transaction) {
            let data = live_row(row, version)?.filter(|_| columns.present == Some(true));
            changed.push(id::Changed {
                transaction,
                change: id::Change {
                    id,
                    row_version: version,
                    data,
                },
            });
        }
    }
    id::Changes::new(
        model,
        cursor,
        end.ok_or_else(Error::internal)?,
        changed,
        limit,
    )
    .map_err(|Invalid| Error::internal())
}
