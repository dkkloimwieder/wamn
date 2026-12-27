//! Physical tables reached by declared SQL, including views and record history.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use wamn_package::{OperationContract, changes::ChangesTable, manifest::ModelDeclaration};
use wamn_schema::ir::CatalogIr;

use crate::{generate::SqlCorpus, sql_analysis};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct ReadCatalog {
    opaque_statements: BTreeSet<String>,
    opaque_views: BTreeSet<(String, String)>,
}

impl ReadCatalog {
    pub(crate) async fn load(url: &str, corpus: &SqlCorpus<'_>) -> anyhow::Result<Self> {
        let mut db = wamn_postgres::connect(url).await?;
        let external = sqlx::query_scalar::<_, String>(
            "SELECT proname::text FROM pg_catalog.pg_proc WHERE pronamespace <> 'pg_catalog'::regnamespace
             UNION SELECT oprname::text FROM pg_catalog.pg_operator WHERE oprnamespace <> 'pg_catalog'::regnamespace",
        ).fetch_all(&mut db).await?.into_iter().collect::<BTreeSet<_>>();
        let opaque_statements = corpus
            .statements
            .iter()
            .filter(|(_, sql)| !known_calls(sql, &external))
            .map(|(path, _)| path.clone())
            .collect();
        // Follow dependencies from external calls to every view that uses them.
        let opaque_views = sqlx::query_as::<_, (String, String)>(
            "WITH RECURSIVE dependencies AS (
                 SELECT r.ev_class AS view_id, d.refclassid, d.refobjid
                 FROM pg_catalog.pg_rewrite r
                 JOIN pg_catalog.pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid
                 WHERE r.rulename = '_RETURN'
             ), opaque(id) AS (
                 SELECT d.view_id FROM dependencies d
                 LEFT JOIN pg_catalog.pg_proc p ON d.refclassid = 'pg_proc'::regclass AND p.oid = d.refobjid
                 LEFT JOIN pg_catalog.pg_operator o ON d.refclassid = 'pg_operator'::regclass AND o.oid = d.refobjid
                 WHERE p.pronamespace <> 'pg_catalog'::regnamespace OR o.oprnamespace <> 'pg_catalog'::regnamespace
                 UNION
                 SELECT d.view_id FROM dependencies d
                 JOIN opaque ON d.refclassid = 'pg_class'::regclass AND d.refobjid = opaque.id
             )
             SELECT n.nspname::text, c.relname::text FROM opaque
             JOIN pg_catalog.pg_class c ON c.oid = opaque.id
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind = 'v' AND n.nspname NOT IN ('pg_catalog', 'information_schema')",
        ).fetch_all(&mut db).await?.into_iter().collect();
        Ok(Self {
            opaque_statements,
            opaque_views,
        })
    }

    pub(crate) fn tables(
        &self,
        catalog: &CatalogIr,
        operation: &OperationContract,
        model: Option<&ModelDeclaration>,
    ) -> Option<Vec<ChangesTable>> {
        if operation
            .statements
            .iter()
            .any(|s| self.opaque_statements.contains(&s.path))
        {
            return None;
        }
        // Changes use the model or the same view bases for history and joins.
        let mut tables = Vec::new();
        for relation in &operation.relations {
            let schema = relation.schema.as_str();
            let name = relation.table.as_str();
            if let Some(view) = catalog.view(schema, name) {
                if self
                    .opaque_views
                    .iter()
                    .any(|(s, v)| s == schema && v == name)
                {
                    return None;
                }
                tables.extend(
                    view.base_tables()
                        .iter()
                        .map(|base| (base.schema(), base.name())),
                );
            } else {
                tables.push((schema, name));
            }
        }
        if let Some(model) = model {
            tables.push((model.schema.as_str(), model.table.as_str()));
        }
        tables.sort_unstable();
        tables.dedup();
        Some(
            tables
                .into_iter()
                .map(|(schema, table)| ChangesTable {
                    schema: schema.to_owned(),
                    table: table.to_owned(),
                })
                .collect(),
        )
    }
}

fn known_calls(sql: &[u8], external: &BTreeSet<String>) -> bool {
    sql_analysis::parse(sql)
        .ok()
        .and_then(|parsed| sql_analysis::analyze_parsed(&parsed).ok())
        .is_some_and(|facts| {
            facts.calls.iter().all(|parts| match parts.as_slice() {
                [name] => !name.is_empty() && !external.contains(name),
                [schema, name] => schema == "pg_catalog" && !name.is_empty(),
                _ => false,
            })
        })
}
