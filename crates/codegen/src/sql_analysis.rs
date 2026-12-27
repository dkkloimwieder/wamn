//! PostgreSQL syntax facts used by the package compiler.

use pg_query::protobuf::FuncCall;
use pg_query::{NodeEnum, NodeRef};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use wamn_package::manifest::{ManifestError, ManifestErrorType};
use wamn_package::schema::FilterMatch;

pub(crate) fn parse(sql: &[u8]) -> Result<pg_query::ParseResult, &'static str> {
    pg_query::parse(
        std::str::from_utf8(sql).map_err(|_| "SQL is not UTF-8")?,
        pg_query::ParserOptions::DEFAULT,
    )
    .map_err(|_| "invalid PostgreSQL statement")
}

fn strings(nodes: &[pg_query::protobuf::Node]) -> Vec<&str> {
    nodes
        .iter()
        .filter_map(|node| match node.node.as_ref()? {
            NodeEnum::String(value) => Some(value.sval.as_str()),
            _ => None,
        })
        .collect()
}

// Typed expressions for the CHECK and filter readers.
pub(crate) fn nodes(parsed: &pg_query::ParseResult) -> Vec<NodeRef<'_>> {
    fn append<'a>(out: &mut Vec<NodeRef<'a>>, node: &'a pg_query::protobuf::Node) {
        if let Some(node) = &node.node {
            out.extend(node.nodes().into_iter().map(|(node, _, _, _)| node));
        }
    }
    let mut result = parsed
        .protobuf
        .nodes()
        .into_iter()
        .map(|(node, _, _, _)| node)
        .collect::<Vec<_>>();
    let mut index = 0;
    while index < result.len() {
        match result[index] {
            NodeRef::SelectStmt(statement) => {
                for node in &statement.values_lists {
                    append(&mut result, node);
                }
                for node in statement
                    .limit_count
                    .iter()
                    .chain(statement.limit_offset.iter())
                {
                    append(&mut result, node);
                }
                for node in &statement.window_clause {
                    append(&mut result, node);
                }
            }
            NodeRef::InsertStmt(statement) => {
                if let Some(clause) = &statement.returning_clause {
                    for node in &clause.exprs {
                        append(&mut result, node);
                    }
                }
            }
            NodeRef::UpdateStmt(statement) => {
                if let Some(clause) = &statement.returning_clause {
                    for node in &clause.exprs {
                        append(&mut result, node);
                    }
                }
            }
            NodeRef::DeleteStmt(statement) => {
                if let Some(clause) = &statement.returning_clause {
                    for node in &clause.exprs {
                        append(&mut result, node);
                    }
                }
            }
            NodeRef::OnConflictClause(clause) => {
                if let Some(infer) = &clause.infer {
                    result.push(NodeRef::InferClause(infer));
                }
            }
            NodeRef::FuncCall(call) => {
                if let Some(filter) = &call.agg_filter {
                    append(&mut result, filter);
                }
                for node in &call.agg_order {
                    append(&mut result, node);
                }
                if let Some(window) = &call.over {
                    result.push(NodeRef::WindowDef(window));
                }
            }
            NodeRef::WindowDef(window) => {
                for node in window.partition_clause.iter().chain(&window.order_clause) {
                    append(&mut result, node);
                }
                for node in window.start_offset.iter().chain(window.end_offset.iter()) {
                    append(&mut result, node);
                }
            }
            NodeRef::CallStmt(statement) => {
                if let Some(call) = &statement.funccall {
                    result.push(NodeRef::FuncCall(call));
                }
            }
            NodeRef::AArrayExpr(array) => {
                for node in &array.elements {
                    append(&mut result, node);
                }
            }
            NodeRef::AIndirection(expression) => {
                if let Some(arg) = &expression.arg {
                    append(&mut result, arg);
                }
                for node in &expression.indirection {
                    append(&mut result, node);
                }
            }
            NodeRef::AIndices(indices) => {
                for node in indices.lidx.iter().chain(indices.uidx.iter()) {
                    append(&mut result, node);
                }
            }
            NodeRef::NamedArgExpr(expression) => {
                if let Some(arg) = &expression.arg {
                    append(&mut result, arg);
                }
            }
            NodeRef::CollateClause(expression) => {
                if let Some(arg) = &expression.arg {
                    append(&mut result, arg);
                }
            }
            NodeRef::GroupingFunc(expression) => {
                for node in &expression.args {
                    append(&mut result, node);
                }
            }
            NodeRef::CaseExpr(expression) => {
                if let Some(arg) = &expression.arg {
                    append(&mut result, arg);
                }
            }
            NodeRef::SubLink(link) => {
                if let Some(expression) = &link.testexpr {
                    append(&mut result, expression);
                }
            }
            _ => {}
        }
        index += 1;
    }
    result
}

pub fn contains_schema_qualified_reference(sql: &[u8], schema: &str) -> bool {
    parse(sql).is_ok_and(|parsed| {
        nodes(&parsed).iter().any(|node| match node {
            NodeRef::RangeVar(relation) => relation.schemaname == schema,
            NodeRef::FuncCall(call) => {
                let names = strings(&call.funcname);
                names.len() > 1 && names[0] == schema
            }
            NodeRef::ColumnRef(column) => {
                let names = strings(&column.fields);
                names.len() > 2 && names[0] == schema
            }
            _ => false,
        })
    })
}

#[derive(Debug, Default)]
pub(crate) struct RelationAccess {
    pub insert: bool,
    pub constraints: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub(crate) struct StatementAnalysis {
    pub relations: BTreeMap<String, RelationAccess>,
    pub calls: BTreeSet<Vec<String>>,
    qualified_relation: bool,
    pub selects: usize,
    pub grouped: bool,
    pub window: bool,
}

// pg_query's typed iterator skips some expression children. Walk the serialized
// tree so that every clause, including RETURNING, has the same coverage.
pub(crate) fn walk<'a, E>(
    node: &'a Value,
    in_returning: bool,
    ctes: &mut Vec<&'a str>,
    visit: &mut impl FnMut(&Value, bool, &[&str]) -> Result<(), E>,
) -> Result<(), E> {
    match node {
        Value::Object(fields) => {
            visit(node, in_returning, ctes)?;
            let outer = ctes.len();
            if let Some(items) = node.pointer("/with_clause/ctes").and_then(Value::as_array) {
                let recursive = node["with_clause"]["recursive"] == true;
                let name = |cte: &'a Value| cte["node"]["CommonTableExpr"]["ctename"].as_str();
                // A recursive WITH exposes all names to each definition.
                // Otherwise only earlier definitions are visible.
                if recursive {
                    ctes.extend(items.iter().filter_map(name));
                }
                for item in items {
                    walk(item, in_returning, ctes, visit)?;
                    if !recursive {
                        ctes.extend(name(item));
                    }
                }
            }
            for (key, child) in fields {
                // FOR UPDATE OF names range aliases, not additional tables.
                if key != "with_clause" && key != "locked_rels" {
                    walk(
                        child,
                        in_returning || key == "returning_clause",
                        ctes,
                        visit,
                    )?;
                }
            }
            ctes.truncate(outer);
        }
        Value::Array(items) => {
            for child in items {
                walk(child, in_returning, ctes, visit)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn analyze(sql: &[u8]) -> Result<StatementAnalysis, ManifestError> {
    let parsed = parse(sql)
        .map_err(|detail| ManifestError::new(ManifestErrorType::InvalidOperation, detail))?;
    let facts = analyze_parsed(&parsed)?;
    // PostgreSQL can qualify tables in printed view definitions. Authored SQL
    // must resolve them through the host search path.
    if facts.qualified_relation {
        return Err(ManifestError::new(
            ManifestErrorType::SchemaQualifiedSql,
            "authored tables must inherit the host search path",
        ));
    }
    Ok(facts)
}

pub(crate) fn analyze_parsed(
    parsed: &pg_query::ParseResult,
) -> Result<StatementAnalysis, ManifestError> {
    let invalid = |detail| ManifestError::new(ManifestErrorType::InvalidOperation, detail);
    let tree = serde_json::to_value(&parsed.protobuf)
        .map_err(|_| invalid("cannot read PostgreSQL parse tree"))?;
    let mut facts = StatementAnalysis::default();
    walk(&tree, false, &mut Vec::new(), &mut |node, _, ctes| {
        for names in [
            &node["funcname"],
            &node["AExpr"]["name"],
            &node["use_op"],
            &node["oper_name"],
        ] {
            if let Some(parts) = names.as_array().filter(|parts| !parts.is_empty()) {
                facts.calls.insert(
                    parts
                        .iter()
                        .map(|part| {
                            part["node"]["String"]["sval"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned()
                        })
                        .collect(),
                );
            }
        }
        if node.get("MergeStmt").is_some() {
            return Err(invalid("MERGE effects are not supported"));
        }
        if node.get("from_clause").is_some() && node.get("group_clause").is_some() {
            facts.selects += 1;
            facts.grouped |= node["group_clause"]
                .as_array()
                .is_some_and(|list| !list.is_empty());
        }
        facts.window |= node["window_clause"]
            .as_array()
            .is_some_and(|list| !list.is_empty())
            || !node["over"].is_null();
        if let Some(insert) = node.get("InsertStmt") {
            let table = insert["relation"]["relname"]
                .as_str()
                .ok_or_else(|| invalid("INSERT has no target"))?;
            let access = facts.relations.entry(table.to_owned()).or_default();
            access.insert = true;
            if let Some(name) = insert
                .pointer("/on_conflict_clause/infer/conname")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
            {
                access.constraints.insert(name.to_owned());
            }
        }
        for key in ["RangeVar", "relation"] {
            let relation = &node[key];
            if let Some(table) = relation["relname"].as_str()
                && !(key == "RangeVar" && relation["schemaname"] == "" && ctes.contains(&table))
            {
                facts.qualified_relation |= relation["schemaname"] != "";
                facts.relations.entry(table.to_owned()).or_default();
            }
        }
        Ok(())
    })?;
    Ok(facts)
}

fn function_mode(call: &FuncCall) -> Option<FilterMatch> {
    match strings(&call.funcname).last().copied() {
        Some("strpos") => Some(FilterMatch::Contains),
        Some("starts_with") => Some(FilterMatch::Prefix),
        _ => None,
    }
}

pub fn filter_predicate(sql: &[u8], parameter: u32) -> Option<(Option<FilterMatch>, usize)> {
    fn uses(node: &NodeEnum, parameter: u32, aliases: &BTreeSet<&str>) -> bool {
        node.nodes().iter().any(|(node, _, _, _)| match node {
            NodeRef::ParamRef(value) => u32::try_from(value.number).ok() == Some(parameter),
            NodeRef::ColumnRef(column) => strings(&column.fields)
                .first()
                .is_some_and(|name| aliases.contains(name)),
            _ => false,
        })
    }
    let parsed = parse(sql).ok()?;
    let nodes = nodes(&parsed);
    let location = nodes
        .iter()
        .filter_map(|node| match node {
            NodeRef::ParamRef(value) if u32::try_from(value.number).ok() == Some(parameter) => {
                usize::try_from(value.location).ok()
            }
            _ => None,
        })
        .min()?;
    let line = sql[..location].split(|byte| *byte == b'\n').count();
    // Each range alias belongs to its SELECT. Generated filters reuse the
    // alias in sibling EXISTS predicates, so aliases cannot be global.
    for node in &nodes {
        let NodeRef::SelectStmt(select) = node else {
            continue;
        };
        let aliases = select
            .from_clause
            .iter()
            .filter_map(|node| node.node.as_ref())
            .flat_map(NodeEnum::nodes)
            .filter_map(|(node, _, _, _)| match node {
                NodeRef::RangeFunction(range)
                    if range
                        .functions
                        .iter()
                        .filter_map(|node| node.node.as_ref())
                        .any(|node| uses(node, parameter, &BTreeSet::new())) =>
                {
                    range.alias.as_ref().map(|alias| alias.aliasname.as_str())
                }
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        if aliases.is_empty() {
            continue;
        }
        let Some(predicate) = select
            .where_clause
            .as_ref()
            .and_then(|node| node.node.as_ref())
        else {
            continue;
        };
        let predicate_nodes = predicate.nodes();
        let nested = predicate_nodes
            .iter()
            .filter_map(|(node, _, _, _)| match node {
                NodeRef::SelectStmt(select) => Some(select),
                _ => None,
            })
            .collect::<Vec<_>>();
        for (node, _, _, _) in &predicate_nodes {
            let NodeRef::FuncCall(call) = node else {
                continue;
            };
            if nested.iter().any(|select| {
                select.target_list.iter().chain(&select.from_clause).chain(&select.group_clause).chain(&select.sort_clause)
                    .chain(select.where_clause.as_deref()).chain(select.having_clause.as_deref())
                    .chain(select.with_clause.iter().flat_map(|with| &with.ctes))
                    .filter_map(|node| node.node.as_ref()).flat_map(NodeEnum::nodes)
                    .any(|(node, _, _, _)| matches!(node, NodeRef::FuncCall(inner) if std::ptr::eq(inner, *call)))
            }) { continue; }
            if call
                .args
                .iter()
                .filter_map(|node| node.node.as_ref())
                .any(|node| uses(node, parameter, &aliases))
                && let Some(mode) = function_mode(call)
            {
                return Some((Some(mode), line));
            }
        }
    }
    let aliases = BTreeSet::new();
    let mut mode = None;
    for node in &nodes {
        match node {
            NodeRef::FuncCall(call)
                if call
                    .args
                    .iter()
                    .filter_map(|node| node.node.as_ref())
                    .any(|node| uses(node, parameter, &aliases)) =>
            {
                if let Some(mode) = function_mode(call) {
                    return Some((Some(mode), line));
                }
            }
            NodeRef::TypeCast(cast)
                if cast
                    .arg
                    .as_ref()
                    .and_then(|node| node.node.as_ref())
                    .is_some_and(|node| uses(node, parameter, &aliases)) =>
            {
                if cast
                    .type_name
                    .as_ref()
                    .and_then(|ty| strings(&ty.names).last().copied())
                    == Some("bool")
                {
                    mode = Some(FilterMatch::IsNull);
                }
            }
            NodeRef::AExpr(expression) => {
                let right = expression
                    .rexpr
                    .as_ref()
                    .and_then(|node| node.node.as_ref());
                let left = expression
                    .lexpr
                    .as_ref()
                    .and_then(|node| node.node.as_ref());
                if expression.kind == pg_query::protobuf::AExprKind::AexprIn as i32
                    && right.is_some_and(|node| uses(node, parameter, &aliases))
                {
                    mode = Some(FilterMatch::Exact);
                }
                // A JSONB value is a range only when SQL extracts an actual bound.
                if strings(&expression.name).as_slice() == ["->>"]
                    && left.is_some_and(|node| uses(node, parameter, &aliases))
                    && matches!(right, Some(NodeEnum::AConst(value)) if matches!(&value.val, Some(pg_query::protobuf::a_const::Val::Sval(value)) if matches!(value.sval.as_str(), "min" | "max")))
                {
                    mode = Some(FilterMatch::Range);
                }
            }
            NodeRef::SubLink(subquery)
                if subquery.sub_link_type == pg_query::protobuf::SubLinkType::AnySublink as i32
                    && subquery
                        .subselect
                        .as_ref()
                        .and_then(|node| node.node.as_ref())
                        .is_some_and(|node| uses(node, parameter, &aliases)) =>
            {
                mode = Some(FilterMatch::Exact);
            }
            _ => {}
        }
    }
    Some((mode, line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_follow_range_function_values_and_extract_real_bounds() {
        for (sql, expected) in [
            (
                "SELECT id FROM item WHERE EXISTS (SELECT FROM jsonb_array_elements_text($2::jsonb) AS filter(value) WHERE strpos(part_code, filter.value) > 0)",
                Some(FilterMatch::Contains),
            ),
            (
                "SELECT id FROM item WHERE EXISTS (SELECT FROM jsonb_array_elements_text($2::jsonb) AS filter(value) WHERE starts_with(part_code, filter.value))",
                Some(FilterMatch::Prefix),
            ),
            (
                "SELECT id FROM item WHERE EXISTS (SELECT FROM jsonb_array_elements_text($1::jsonb) AS filter(value) WHERE starts_with(part_code, filter.value)) AND EXISTS (SELECT FROM jsonb_array_elements_text($2::jsonb) AS filter(value) WHERE strpos(part_code, filter.value) > 0)",
                Some(FilterMatch::Contains),
            ),
            ("SELECT $2::jsonb", None),
            (
                "SELECT id FROM item WHERE weight >= ($2::jsonb->>'min')::numeric",
                Some(FilterMatch::Range),
            ),
        ] {
            assert_eq!(filter_predicate(sql.as_bytes(), 2).unwrap().0, expected);
        }
    }

    #[test]
    fn relations_follow_query_scope_and_nested_expressions() {
        for (sql, expected) in [
            (
                "SELECT (SELECT q.label FROM LATERAL (SELECT x.label) q, b x LIMIT 1) FROM a x",
                &["a", "b"][..],
            ),
            (
                "WITH q AS (SELECT x.label FROM a x) SELECT x.id FROM b x",
                &["a", "b"],
            ),
            (
                "UPDATE item SET label = 'x' RETURNING (WITH q AS (SELECT b.label FROM b) SELECT label FROM q)",
                &["b", "item"],
            ),
            ("SELECT b.label FROM b TABLESAMPLE SYSTEM (1)", &["b"]),
            (
                "SELECT 1 AS old FROM a old UNION ALL SELECT 2 ORDER BY old",
                &["a"],
            ),
            (
                "UPDATE item SET label = 'x' RETURNING (SELECT b.label FROM b)",
                &["b", "item"],
            ),
            (
                "UPDATE item SET label = 'x' FROM a r RETURNING (SELECT r.label FROM b r)",
                &["a", "b", "item"],
            ),
            ("WITH a AS (SELECT * FROM a) SELECT * FROM a", &["a"]),
            ("SELECT * FROM a x FOR UPDATE OF x", &["a"]),
            ("VALUES ((SELECT id FROM a))", &["a"]),
            (
                "SELECT count(*) FILTER (WHERE EXISTS (SELECT FROM b)) OVER (ORDER BY (SELECT id FROM a)) LIMIT (SELECT id FROM item)",
                &["a", "b", "item"],
            ),
        ] {
            let facts = analyze(sql.as_bytes()).unwrap();
            assert!(
                facts
                    .relations
                    .keys()
                    .map(String::as_str)
                    .eq(expected.iter().copied()),
                "{sql}"
            );
        }
    }

    #[test]
    fn qualified_tables_cannot_become_local_dependencies() {
        let error = analyze(b"SELECT id FROM platform.file").unwrap_err();
        assert_eq!(error.error_type(), ManifestErrorType::SchemaQualifiedSql);
    }

    #[test]
    fn a_nested_insert_owns_its_conflict_constraint() {
        let facts = analyze(b"WITH added AS (INSERT INTO a SELECT * FROM b ON CONFLICT ON CONSTRAINT a_key DO NOTHING RETURNING id) SELECT * FROM added").unwrap();
        assert!(facts.relations["a"].insert);
        assert!(facts.relations["a"].constraints.contains("a_key"));
        assert!(!facts.relations["b"].insert);
    }

    #[test]
    fn merge_refuses_until_every_branch_has_effect_facts() {
        assert!(
            analyze(
                b"MERGE INTO item USING source ON item.id = source.id WHEN MATCHED THEN DELETE"
            )
            .is_err()
        );
    }
}
