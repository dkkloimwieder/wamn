use std::fmt::Write as _;
use wamn_scalar::SqlValueType;
use wamn_schema::ir::{Column, Table};

use wamn_package::manifest::{
    ManifestError as GenerateError, ManifestErrorType as GenerateErrorType,
};
use wamn_package::record_history::history_table_name;

use crate::generate::validation::ValidatedModel;
use crate::key::{KeyType, key_type};

use wamn_package::manifest::{CursorDirection, OperationDeclaration};
use wamn_package::manifest::{DeleteMode, ModelDeclaration};
use wamn_package::schema::FilterMatch;

// SQL outcomes are shared with the generated result contracts.
pub(crate) const OUTCOME_NOT_FOUND: &str = "not_found";
pub(crate) const OUTCOME_CONCURRENCY_CONFLICT: &str = "concurrency_conflict";
pub(crate) const OUTCOME_UPDATED: &str = "updated";
pub(crate) const OUTCOME_DELETED: &str = "deleted";

/// The tombstone marker column.
///
/// It is set once by the tombstone delete and never cleared, so one predicate
/// hides the row from every read, every update, and a second delete.
const TOMBSTONE_MARKER: &str = "deleted_at";

/// The same predicate where the statement carries the `model` alias.
const LIVE_ROW: &str = "model.deleted_at IS NULL";

/// The tombstone marker, as the delete statement writes it.
///
/// The actor reads the same setting that `wamn_history.stamp_row` reads. That
/// trigger fires on this UPDATE and refuses an unbound actor first, so an
/// actorless tombstone never reaches the row.
const TOMBSTONE_ASSIGNMENT: &str = "        deleted_at = transaction_timestamp(),\n        deleted_by = (SELECT wamn_authority.current_principal_id())";

pub(crate) fn get(table: &Table, key: KeyType, tombstoned: bool) -> String {
    let key_cast = key_cast(key);
    let live = if tombstoned {
        format!("\n  AND {LIVE_ROW}")
    } else {
        String::new()
    };
    format!(
        "SELECT\n    {}\nFROM {} AS model\nWHERE model.id = $1::{key_cast}{live};\n",
        select_columns(table),
        table.name()
    )
}

/// Insert the row and return it, including any database-generated key.
///
/// A numbered field binds last, as the text guest numbering SQL returned, and the
/// SQL casts it to the column. An actor field reads the `app.user_id` identity,
/// never a parameter.
pub(crate) fn create(
    validated: &ValidatedModel<'_>,
    model: &ModelDeclaration,
    operation: &OperationDeclaration,
) -> Result<String, GenerateError> {
    let table = validated.table;
    let mut columns = std::iter::once("id")
        .filter(|_| !crate::key::database_generated(table))
        .chain(operation.writable_fields.iter().map(String::as_str))
        .collect::<Vec<_>>();
    let mut values = columns
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let ty = validated.column(field)?.column_type();
            Ok(format!("${}::{}", index + 1, postgres_type(ty)))
        })
        .collect::<Result<Vec<_>, GenerateError>>()?;
    if let Some((field, _)) = model.number_field() {
        let bind = format!("${}::text", values.len() + 1);
        values.push(match validated.column(field)?.column_type() {
            SqlValueType::Text => bind,
            ty => format!("{bind}::{}", postgres_type(ty)),
        });
        columns.push(field);
    }
    for field in model.actor_fields() {
        values.push(format!(
            "(SELECT wamn_authority.current_principal_id())::{}",
            postgres_type(validated.column(field)?.column_type())
        ));
        columns.push(field);
    }
    if columns.is_empty() {
        return Ok(format!(
            "INSERT INTO {} DEFAULT VALUES\nRETURNING\n    {};\n",
            table.name(),
            returning_columns(table)
        ));
    }
    Ok(format!(
        "INSERT INTO {} ({})\nVALUES ({})\nRETURNING\n    {};\n",
        table.name(),
        columns.join(", "),
        values.join(", "),
        returning_columns(table)
    ))
}

/// Update the present fields when the revision matches.
///
/// A change also fills the model's `updated_by` actor field from the
/// `app.user_id` identity; a true no-op leaves it, as it leaves the revision.
pub(crate) fn update(
    validated: &ValidatedModel<'_>,
    key: KeyType,
    revision: &Column,
    model: &ModelDeclaration,
    operation: &OperationDeclaration,
    tombstoned: bool,
) -> Result<String, GenerateError> {
    let table = validated.table;
    let key_cast = key_cast(key);
    let revision_cast = postgres_type(revision.column_type());
    let revision = revision.name();
    // A tombstoned row has no target, so an update of one reads as not_found.
    let live = if tombstoned {
        format!("\n      AND {TOMBSTONE_MARKER} IS NULL")
    } else {
        String::new()
    };
    // Each writable field binds a presence flag, then its value.
    let binds = operation
        .writable_fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let value_bind = 4 + index * 2;
            Ok((
                field,
                value_bind - 1,
                format!(
                    "${value_bind}::{}",
                    postgres_type(validated.column(field)?.column_type())
                ),
            ))
        })
        .collect::<Result<Vec<_>, GenerateError>>()?;
    // A true no-op keeps its revision, so the stamp trigger sees no change.
    // The comparison uses text, so a numeric scale-only change is a change.
    let changed = binds
        .iter()
        .map(|(field, present, value)| {
            format!("(${present}::boolean AND {value}::text IS DISTINCT FROM model.{field}::text)")
        })
        .collect::<Vec<_>>()
        .join("\n            OR ");
    let actor = model.update_actor_field().map(|field| {
        let cast = postgres_type(validated.column(field)?.column_type());
        Ok::<_, GenerateError>(format!(
            "        {field} = CASE\n            WHEN {changed}\n            THEN (SELECT wamn_authority.current_principal_id())::{cast}\n            ELSE model.{field}\n        END"
        ))
    }).transpose()?;
    let assignments = binds
        .iter()
        .map(|(field, present, value)| {
            format!("        {field} = CASE WHEN ${present}::boolean THEN {value} ELSE model.{field} END")
        })
        .chain(actor)
        .chain(std::iter::once(format!(
            "        {revision} = CASE\n            WHEN {changed}\n            THEN model.{revision} + 1\n            ELSE model.{revision}\n        END"
        )))
        .collect::<Vec<_>>()
        .join(",\n");
    let returning = select_columns(table);
    let returned = table
        .columns()
        .iter()
        .map(|column| format!("updated.{}", column.name()))
        .collect::<Vec<_>>()
        .join(",\n    ");
    Ok(format!(
        "WITH target AS MATERIALIZED (\n    SELECT id, {revision}\n    FROM {}\n    WHERE id = $1::{key_cast}{live}\n    FOR UPDATE\n),\nupdated AS (\n    UPDATE {} AS model\n    SET\n{assignments}\n    FROM target\n    WHERE model.id = target.id\n      AND target.{revision} = $2::{revision_cast}\n    RETURNING\n    {returning}\n)\nSELECT\n    CASE\n        WHEN NOT EXISTS (SELECT 1 FROM target) THEN '{OUTCOME_NOT_FOUND}'\n        WHEN NOT EXISTS (SELECT 1 FROM updated) THEN '{OUTCOME_CONCURRENCY_CONFLICT}'\n        ELSE '{OUTCOME_UPDATED}'\n    END AS outcome,\n    (SELECT target.{revision} FROM target) AS observed_{revision},\n    {returned}\nFROM (SELECT 1) AS singleton\nLEFT JOIN updated ON TRUE;\n",
        table.name(),
        table.name()
    ))
}

/// The delete statement of the declared mode.
///
/// A hard delete removes the row, and an inbound foreign key can refuse it. A
/// tombstone sets the marker instead, so it removes nothing and violates
/// nothing. Both report the same three outcomes, and the revision the row
/// carried, as update does, so a conflict reports it without a second read.
pub(crate) fn delete(table: &Table, key: KeyType, revision: &Column, mode: DeleteMode) -> String {
    let key_cast = key_cast(key);
    let revision_cast = postgres_type(revision.column_type());
    let revision = revision.name();
    let (live, removal) = match mode {
        DeleteMode::Hard => (
            String::new(),
            format!(
                "    DELETE FROM {} AS model\n    USING target",
                table.name()
            ),
        ),
        DeleteMode::Tombstone => (
            format!("\n      AND {TOMBSTONE_MARKER} IS NULL"),
            format!(
                "    UPDATE {} AS model\n    SET\n{TOMBSTONE_ASSIGNMENT}\n    FROM target",
                table.name()
            ),
        ),
    };
    format!(
        "WITH target AS MATERIALIZED (\n    SELECT id, {revision}\n    FROM {}\n    WHERE id = $1::{key_cast}{live}\n    FOR UPDATE\n),\ndeleted AS (\n{removal}\n    WHERE model.id = target.id\n      AND target.{revision} = $2::{revision_cast}\n    RETURNING model.id\n)\nSELECT CASE\n    WHEN NOT EXISTS (SELECT 1 FROM target) THEN '{OUTCOME_NOT_FOUND}'\n    WHEN NOT EXISTS (SELECT 1 FROM deleted) THEN '{OUTCOME_CONCURRENCY_CONFLICT}'\n    ELSE '{OUTCOME_DELETED}'\nEND AS outcome,\n    (SELECT target.{revision} FROM target) AS observed_{revision};\n",
        table.name()
    )
}

pub(crate) fn query(
    validated: &ValidatedModel<'_>,
    key: KeyType,
    operation: &OperationDeclaration,
    sort_column: &Column,
    direction: CursorDirection,
    tombstoned: bool,
    feed: bool,
) -> Result<String, GenerateError> {
    let table = validated.table;
    let key_cast = key_cast(key);
    let (mut predicates, next_bind) = filter_predicates(validated, operation, tombstoned)?;
    let cursor_value_bind = next_bind;
    let cursor_id_bind = cursor_value_bind + 1;
    let limit_bind = cursor_id_bind + 1;
    let sort_type = postgres_type(sort_column.column_type());
    let sort_field = sort_column.name();
    let comparison = match direction {
        CursorDirection::Ascending => ">",
        CursorDirection::Descending => "<",
    };
    predicates.push(format!(
        "    (${cursor_value_bind}::{sort_type} IS NULL OR (model.{sort_field}, model.id) {comparison} (${cursor_value_bind}::{sort_type}, ${cursor_id_bind}::{key_cast}))"
    ));
    let page = format!(
        "{}\nORDER BY model.{sort_field} {direction}, model.id {direction}\nLIMIT ${limit_bind}::int8",
        query_select(table, &predicates),
        direction = sql_direction(direction),
    );
    if !feed {
        return Ok(format!("{page};\n"));
    }
    // The page of a list read with a change feed also returns the cursor the
    // feed starts from: the snapshot xmin of this one statement. The outer row
    // carries it when the page has no rows
    // (docs/architecture/execution.md#change-feed).
    Ok(format!(
        "SELECT\n    bound.feed_cursor,\n    {}\nFROM (SELECT {SNAPSHOT_XMIN} AS feed_cursor) AS bound\nLEFT JOIN LATERAL (\n{}\n) AS page ON true\nORDER BY page.{sort_field} {direction}, page.id {direction};\n",
        aliased_columns(table, "page"),
        indent(&page),
        direction = sql_direction(direction),
    ))
}

/// The snapshot xmin of the statement: every transaction below it has ended.
const SNAPSHOT_XMIN: &str = "pg_snapshot_xmin(pg_current_snapshot())::text::int8";

/// The change feed of a list read (docs/architecture/execution.md#change-feed).
///
/// The statement reads the history entries of the transactions from the
/// cursor transaction, including visible transactions at or above xmin and
/// below xmax, from one snapshot. It collapses entries to one row per id in
/// transaction and id order. Each row carries the live row when it is still
/// in the target of the list's filters. Otherwise it is a deletion, and it
/// carries no data. The outer row carries the snapshot xmin and whether
/// pruning removed a transaction at or above the
/// cursor xmin, even when no entry remains.
///
/// The binds are the list's filters and search, then the cursor transaction,
/// the cursor id and the limit.
pub(crate) fn changes(
    validated: &ValidatedModel<'_>,
    key: KeyType,
    operation: &OperationDeclaration,
    tombstoned: bool,
) -> Result<String, GenerateError> {
    let table = validated.table;
    let (mut predicates, transaction) = filter_predicates(validated, operation, tombstoned)?;
    let history = history_table_name(table.name());
    let affected = affected_root_keys(table, key, &[], &[], transaction)?;
    predicates.push("    model.id = ANY(ARRAY(SELECT change_id FROM affected))".to_owned());
    let restricted = indent(&indent(&query_select(table, &predicates)));
    let expired = format!(
        "EXISTS (SELECT FROM wamn_history.pruning_watermark AS watermark WHERE watermark.history_table = '{history}'::regclass AND ${transaction}::int8 <= watermark.transaction_id)"
    );
    Ok(feed_changes_sql(
        &affected,
        &restricted,
        "id",
        key,
        &table.columns().iter().map(Column::name),
        &expired,
        transaction,
    ))
}

fn feed_changes_sql<'a>(
    affected_keys: &str,
    restricted: &str,
    key_field: &str,
    key: KeyType,
    fields: &(impl Iterator<Item = &'a str> + Clone),
    expired: &str,
    transaction: usize,
) -> String {
    let key_cast = key_cast(key);
    let after = transaction + 1;
    let limit = after + 1;
    let columns = |alias: &str, padding: &str| {
        fields
            .clone()
            .map(|field| format!("{alias}.{field}"))
            .collect::<Vec<_>>()
            .join(&format!(",\n{padding}"))
    };
    format!(
        "SELECT
    bound.feed_end,
    bound.expired,
    page.change_id,
    page.change_transaction,
    page.present,
    {columns}
FROM (
    SELECT
        pg_snapshot_xmin(snapshot)::text::int8 AS feed_end,
        pg_snapshot_xmax(snapshot)::text::int8 AS feed_max,
        snapshot,
        {expired} AS expired
    FROM (SELECT pg_current_snapshot() AS snapshot OFFSET 0) AS current
) AS bound
LEFT JOIN LATERAL (
    WITH affected AS MATERIALIZED (
        SELECT changed.change_id, changed.change_transaction
        FROM (
{affected_keys}
        ) AS changed
        WHERE ${after}::{key_cast} IS NULL
           OR (changed.change_transaction, changed.change_id) > (${transaction}::int8, ${after}::{key_cast})
        ORDER BY changed.change_transaction, changed.change_id
        LIMIT ${limit}::int8
    ), result AS (
{restricted}
    )
    SELECT
        affected.change_id,
        affected.change_transaction,
        result.{key_field} IS NOT NULL AS present,
        {result_columns}
    FROM affected
    LEFT JOIN result ON result.{key_field} = affected.change_id
) AS page ON true
ORDER BY page.change_transaction, page.change_id;
",
        columns = columns("page", "    "),
        result_columns = columns("result", "        "),
    )
}

/// Map history entries in the cursor window to root keys before paging.
/// Each join path entry names a table and its linking column.
fn affected_root_keys(
    root: &Table,
    key: KeyType,
    read_set: &[&Table],
    join_path: &[wamn_package::feed::FeedLink],
    transaction: usize,
) -> Result<String, GenerateError> {
    if !join_path.is_empty() {
        return joined_root_keys(root, key, read_set, join_path, transaction);
    }
    let key_cast = key_cast(key);
    let history = history_table_name(root.name());
    Ok(format!(
        "        SELECT
            (entry.row_key->>'id')::{key_cast} AS change_id,
            max(entry.transaction_id) AS change_transaction
        FROM {history} AS entry
        WHERE entry.transaction_id >= ${transaction}::int8
          AND (entry.transaction_id < bound.feed_end
               OR (entry.transaction_id < bound.feed_max
                   AND pg_visible_in_snapshot(entry.transaction_id::text::xid8, bound.snapshot)))
        GROUP BY (entry.row_key->>'id')::{key_cast}"
    ))
}

fn history_window(transaction: usize) -> String {
    format!(
        "entry.transaction_id >= ${transaction}::int8
          AND (entry.transaction_id < bound.feed_end
               OR (entry.transaction_id < bound.feed_max
                   AND pg_visible_in_snapshot(entry.transaction_id::text::xid8, bound.snapshot)))"
    )
}

fn root_paths(
    table: &Table,
    root: &Table,
    links: &[wamn_package::feed::FeedLink],
    tables: &[&Table],
    seen: &mut Vec<usize>,
) -> Result<Vec<Vec<usize>>, GenerateError> {
    if table == root {
        return Ok(vec![Vec::new()]);
    }
    let mut found = Vec::new();
    for (i, link) in links.iter().enumerate() {
        if seen.contains(&i)
            || link.table.schema != table.schema()
            || link.table.table != table.name()
        {
            continue;
        }
        let parent = if link.direction == wamn_package::feed::FeedDirection::ReferencesRoot {
            root
        } else {
            tables
                .iter()
                .copied()
                .find(|candidate| {
                    candidate.schema() == link.foreign_key_table.schema
                        && candidate.name() == link.foreign_key_table.table
                })
                .ok_or_else(|| missing_feed_table(&link.foreign_key_table))?
        };
        seen.push(i);
        for mut path in root_paths(parent, root, links, tables, seen)? {
            path.insert(0, i);
            found.push(path);
        }
        seen.pop();
    }
    Ok(found)
}

fn joined_root_keys(
    root: &Table,
    root_key: KeyType,
    read_set: &[&Table],
    join_path: &[wamn_package::feed::FeedLink],
    transaction: usize,
) -> Result<String, GenerateError> {
    use wamn_package::feed::FeedDirection;

    let index = |table: &wamn_package::feed::FeedTable| {
        read_set
            .iter()
            .position(|candidate| {
                candidate.schema() == table.schema && candidate.name() == table.table
            })
            .ok_or_else(|| missing_feed_table(table))
    };
    let casts = read_set
        .iter()
        .map(|&table| {
            if table == root {
                Ok(key_cast(root_key))
            } else {
                key_type(table).map(key_cast)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let histories = read_set.iter().enumerate().map(|(i, table)| {
        format!("history_{i} AS MATERIALIZED (SELECT entry.transaction_id, entry.row_key, entry.before FROM {} AS entry WHERE {})", history_table_name(table.name()), history_window(transaction))
    }).collect::<Vec<_>>();
    // Each edge includes the old foreign key. This also keeps a deleted join
    // reachable when the current view no longer returns its root.
    let edges = join_path.iter().enumerate().map(|(i, link)| {
        let from = index(&link.foreign_key_table)?;
        let pair = &link.foreign_key_columns[0];
        let table = read_set[from];
        let from_cast = casts[from];
        let to_cast = if link.direction == FeedDirection::ReferencesRoot {
            key_cast(root_key)
        } else {
            casts[index(&link.table)?]
        };
        let column = pair.column();
        Ok(format!("edge_{i} AS (SELECT id AS from_id, {column}::{to_cast} AS to_id FROM {} UNION ALL SELECT (row_key->>'id')::{from_cast}, (before->>'{column}')::{to_cast} FROM history_{from} WHERE before IS NOT NULL)", table.name()))
    }).collect::<Result<Vec<_>, GenerateError>>()?;
    let mut mapped = Vec::new();
    for (i, table) in read_set.iter().enumerate() {
        for path in root_paths(table, root, join_path, read_set, &mut Vec::new())? {
            let mut id = format!("(entry.row_key->>'id')::{}", casts[i]);
            let mut joins = String::new();
            for edge in path {
                let direct = join_path[edge].direction == FeedDirection::ReferencesRoot;
                let (matched, next) = if direct {
                    ("from_id", "to_id")
                } else {
                    ("to_id", "from_id")
                };
                write!(
                    joins,
                    " JOIN edge_{edge} AS link_{edge} ON link_{edge}.{matched} = {id}"
                )
                .expect("writing to a String cannot fail");
                id = format!("link_{edge}.{next}");
            }
            mapped.push(format!("SELECT {id} AS change_id, entry.transaction_id AS change_transaction FROM history_{i} AS entry{joins}"));
        }
    }
    Ok(format!(
        "        WITH {}\n        SELECT change_id, max(change_transaction) AS change_transaction FROM ({}) AS mapped WHERE change_id IS NOT NULL GROUP BY change_id",
        histories
            .into_iter()
            .chain(edges)
            .collect::<Vec<_>>()
            .join(",\n        "),
        mapped.join(" UNION ALL ")
    ))
}

/// Wrap the authored read in the same snapshot carrier as a generated page.
pub(crate) fn authored_page(statement: &str, fields: &[String]) -> String {
    format!(
        "SELECT bound.feed_cursor, {} FROM (SELECT {SNAPSHOT_XMIN} AS feed_cursor) AS bound LEFT JOIN LATERAL (\n{}\n) AS page ({}) ON true;\n",
        fields
            .iter()
            .map(|field| format!("page.{field}"))
            .collect::<Vec<_>>()
            .join(", "),
        statement.trim().trim_end_matches(';'),
        fields.join(", "),
    )
}

/// Find root keys, restrict the authored read, and emit deletions in one snapshot.
pub(crate) fn authored_changes(
    catalog: &wamn_schema::ir::CatalogIr,
    source: &wamn_package::feed::FeedSource,
    statement: &str,
    key: &str,
    fields: &[String],
    transaction: usize,
) -> Result<String, GenerateError> {
    let read_set = source
        .read_set
        .iter()
        .map(|table| {
            catalog
                .tables()
                .iter()
                .find(|candidate| {
                    candidate.schema() == table.schema && candidate.name() == table.table
                })
                .ok_or_else(|| missing_feed_table(table))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let root = read_set
        .iter()
        .copied()
        .find(|table| table.schema() == source.root.schema && table.name() == source.root.table)
        .ok_or_else(|| missing_feed_table(&source.root))?;
    let root_key = key_type(root)?;
    let affected = affected_root_keys(root, root_key, &read_set, &source.join_path, transaction)?;
    let expired = source
        .read_set
        .iter()
        .map(|table| {
            format!(
                "'{}.{}'::regclass",
                table.schema,
                history_table_name(&table.table)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let expired = format!(
        "EXISTS (SELECT FROM wamn_history.pruning_watermark AS watermark WHERE watermark.history_table IN ({expired}) AND ${transaction}::int8 <= watermark.transaction_id)"
    );
    let names = fields.join(", ");
    let statement = statement.trim().trim_end_matches(';');
    let restricted = format!(
        "        SELECT * FROM (\n{statement}\n        ) AS result ({names}) WHERE result.{key} = ANY(ARRAY(SELECT change_id FROM affected))"
    );
    Ok(feed_changes_sql(
        &affected,
        &restricted,
        key,
        root_key,
        &fields.iter().map(String::as_str),
        &expired,
        transaction,
    ))
}

fn missing_feed_table(table: &wamn_package::feed::FeedTable) -> GenerateError {
    GenerateError::new(
        GenerateErrorType::UnknownRelation,
        format!("feed references unknown {}.{}", table.schema, table.table),
    )
}

/// The query body shared by a list page and its restricted feed run.
fn query_select(table: &Table, predicates: &[String]) -> String {
    format!(
        "SELECT\n    {}\nFROM {} AS model\nWHERE\n{}",
        select_columns(table),
        table.name(),
        predicates.join("\n    AND\n"),
    )
}

/// The predicates of a list read's filters and search, in bind order from
/// `$1`, and the next free bind.
fn filter_predicates(
    validated: &ValidatedModel<'_>,
    operation: &OperationDeclaration,
    tombstoned: bool,
) -> Result<(Vec<String>, usize), GenerateError> {
    let mut predicates = Vec::new();
    if tombstoned {
        predicates.push(format!("    {LIVE_ROW}"));
    }
    for (index, filter) in operation.filters.iter().enumerate() {
        let field = &filter.field;
        let bind = index + 1;
        predicates.push(match filter.match_mode {
            FilterMatch::Exact => format!(
                "    (${bind}::jsonb IS NULL OR model.{field} IN (\n        SELECT filter.value::{}\n        FROM jsonb_array_elements_text(${bind}::jsonb) AS filter(value)\n    ))",
                postgres_type(validated.column(field)?.column_type()),
            ),
            // strpos reads the value as text, so a % or _ in it matches itself.
            FilterMatch::Contains => format!(
                "    (${bind}::jsonb IS NULL OR EXISTS (\n        SELECT 1\n        FROM jsonb_array_elements_text(${bind}::jsonb) AS filter(value)\n        WHERE strpos(model.{field}, filter.value) > 0\n    ))"
            ),
            // starts_with reads the value as text too.
            FilterMatch::Prefix => format!(
                "    (${bind}::jsonb IS NULL OR EXISTS (\n        SELECT 1\n        FROM jsonb_array_elements_text(${bind}::jsonb) AS filter(value)\n        WHERE starts_with(model.{field}, filter.value)\n    ))"
            ),
            FilterMatch::Range => {
                let bounds = range_bounds(bind, field, postgres_type(validated.column(field)?.column_type()));
                match filter.default {
                    // A read without the band reads the default one, as of
                    // the statement.
                    Some(default) => format!(
                        "    (CASE WHEN ${bind}::jsonb IS NULL\n        THEN model.{field} >= now() - make_interval(days => {})\n        ELSE {bounds}\n    END)",
                        default.last_days
                    ),
                    None => format!("    (${bind}::jsonb IS NULL OR {bounds})"),
                }
            }
            FilterMatch::IsNull => format!(
                "    (${bind}::jsonb IS NULL OR (model.{field} IS NULL) = (${bind}::jsonb)::boolean)"
            ),
        });
    }
    // The search, when declared, binds after the filters and before the cursor.
    let mut next_bind = operation.filters.len() + 1;
    if let Some(search) = &operation.search {
        let bind = next_bind;
        next_bind += 1;
        predicates.push(format!(
            "    (${bind}::text IS NULL OR {})",
            search
                .fields
                .iter()
                .map(|field| format!("strpos(lower(model.{field}), lower(${bind}::text)) > 0"))
                .collect::<Vec<_>>()
                .join("\n        OR ")
        ));
    }
    Ok((predicates, next_bind))
}

/// Each statement line indented by four more spaces.
fn indent(text: &str) -> String {
    text.lines()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The bounds of one range filter: each bound the value states, inclusive.
fn range_bounds(bind: usize, field: &str, ty: &str) -> String {
    format!(
        "(\n        (${bind}::jsonb->>'min' IS NULL OR model.{field} >= (${bind}::jsonb->>'min')::{ty})\n        AND (${bind}::jsonb->>'max' IS NULL OR model.{field} <= (${bind}::jsonb->>'max')::{ty})\n    )"
    )
}

pub(crate) const fn direction_name(direction: CursorDirection) -> &'static str {
    match direction {
        CursorDirection::Ascending => "ascending",
        CursorDirection::Descending => "descending",
    }
}

pub(crate) fn postgres_type(ty: SqlValueType) -> &'static str {
    ty.postgres_name()
}

fn key_cast(key: KeyType) -> &'static str {
    postgres_type(key.column_type())
}

/// The model columns as an outer statement reads them from `alias`.
fn aliased_columns(table: &Table, alias: &str) -> String {
    table
        .columns()
        .iter()
        .map(|column| format!("{alias}.{}", column.name()))
        .collect::<Vec<_>>()
        .join(",\n    ")
}

fn select_columns(table: &Table) -> String {
    table
        .columns()
        .iter()
        .map(|column| format!("model.{}", column.name()))
        .collect::<Vec<_>>()
        .join(",\n    ")
}

fn returning_columns(table: &Table) -> String {
    table
        .columns()
        .iter()
        .map(Column::name)
        .collect::<Vec<_>>()
        .join(",\n    ")
}

const fn sql_direction(direction: CursorDirection) -> &'static str {
    match direction {
        CursorDirection::Ascending => "ASC",
        CursorDirection::Descending => "DESC",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wamn_schema::ir::{ColumnGeneration, IdentityMode};

    use super::*;

    #[test]
    fn create_with_no_insertable_columns_uses_default_values() {
        let table = Table::new(
            "public",
            "key_row",
            vec![
                Column::new(
                    "id",
                    SqlValueType::Int32,
                    false,
                    None,
                    Some(ColumnGeneration::Identity {
                        mode: IdentityMode::Always,
                    }),
                ),
                Column::new("label", SqlValueType::Text, true, None, None),
            ],
            Vec::new(),
            Vec::new(),
        );
        let model = serde_json::from_value(json!({
            "schema": "public", "table": "key_row", "owner": "fixture", "operations": {},
            "default_sort": {"field": "id", "direction": "ascending"}
        }))
        .unwrap();
        let operation = serde_json::from_value(json!({
            "permission": "key_row.create", "result": "one", "writable_fields": []
        }))
        .unwrap();
        let name = "key_row".parse().unwrap();
        let validated = ValidatedModel {
            name: &name,
            table: &table,
            key: Some(KeyType::Int32),
            revision: None,
            tombstoned: false,
            operations: std::collections::BTreeMap::new(),
        };
        assert_eq!(
            create(&validated, &model, &operation).unwrap(),
            include_str!("../tests/support/insert_default.sql"),
        );
    }
}
