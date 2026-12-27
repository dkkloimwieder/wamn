//! Physical tables reached by declared SQL, including views.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use wamn_package::{OperationDescription, changes::ChangesTable, manifest::ModelDeclaration};
use wamn_schema::ir::CatalogIr;

use crate::{generate::SqlCorpus, sql_analysis};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadCatalog {
    external_coercions: bool,
    external_names: BTreeSet<String>,
    opaque: BTreeSet<(String, String)>,
}

impl ReadCatalog {
    pub(crate) async fn load(url: &str) -> anyhow::Result<Self> {
        let mut db = wamn_postgres::connect(url).await?;
        // Coercions can call functions that do not appear in the statement.
        let external_coercions = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (
                SELECT FROM pg_catalog.pg_cast c
                JOIN pg_catalog.pg_proc p ON p.oid = c.castfunc
                WHERE p.pronamespace <> 'pg_catalog'::regnamespace
                UNION ALL
                SELECT FROM pg_catalog.pg_constraint c
                JOIN pg_catalog.pg_depend d ON d.classid = 'pg_constraint'::regclass AND d.objid = c.oid
                LEFT JOIN pg_catalog.pg_proc p ON d.refclassid = 'pg_proc'::regclass AND d.refobjid = p.oid
                LEFT JOIN pg_catalog.pg_operator o ON d.refclassid = 'pg_operator'::regclass AND d.refobjid = o.oid
                WHERE c.contypid <> 0 AND c.contype = 'c'
                  AND (p.pronamespace <> 'pg_catalog'::regnamespace OR o.oprnamespace <> 'pg_catalog'::regnamespace)
            )",
        )
        .fetch_one(&mut db)
        .await?;
        let external_names = sqlx::query_scalar::<_, String>(
            "SELECT proname::text FROM pg_catalog.pg_proc WHERE pronamespace <> 'pg_catalog'::regnamespace
             UNION SELECT oprname::text FROM pg_catalog.pg_operator WHERE oprnamespace <> 'pg_catalog'::regnamespace",
        ).fetch_all(&mut db).await?.into_iter().collect();
        let opaque = sqlx::query_as::<_, (String, String)>(
            "SELECT n.nspname::text, c.relname::text FROM pg_catalog.pg_policy p
             JOIN pg_catalog.pg_class c ON c.oid = p.polrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace",
        )
        .fetch_all(&mut db)
        .await?
        .into_iter()
        .collect();
        let mut reads = Self {
            external_coercions,
            external_names,
            opaque,
        };
        // Follow nested views too. PostgreSQL omits dependencies on built-in functions.
        let views = sqlx::query_as::<_, (String, String, String, bool)>(
            "WITH RECURSIVE views(root, member) AS (
                 SELECT c.oid, c.oid FROM pg_catalog.pg_class c
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                 WHERE c.relkind = 'v' AND n.nspname NOT IN ('pg_catalog', 'information_schema')
                 UNION
                 SELECT v.root, d.refobjid FROM views v
                 JOIN pg_catalog.pg_rewrite r ON r.ev_class = v.member AND r.rulename = '_RETURN'
                 JOIN pg_catalog.pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid
                 JOIN pg_catalog.pg_class c ON d.refclassid = 'pg_class'::regclass AND c.oid = d.refobjid
                 WHERE c.relkind = 'v'
             )
             SELECT n.nspname::text, c.relname::text, pg_catalog.pg_get_viewdef(v.member),
                 EXISTS (SELECT FROM pg_catalog.pg_rewrite r
                         JOIN pg_catalog.pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid
                         JOIN pg_catalog.pg_proc p ON d.refclassid = 'pg_proc'::regclass AND p.oid = d.refobjid
                         WHERE r.ev_class = v.member AND p.pronamespace <> 'pg_catalog'::regnamespace)
             FROM views v JOIN pg_catalog.pg_class c ON c.oid = v.root
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace",
        ).fetch_all(&mut db).await?;
        for (schema, view, sql, external) in views {
            if external || !reads.known_calls(sql.as_bytes()) {
                reads.opaque.insert((schema, view));
            }
        }
        Ok(reads)
    }

    fn known_calls(&self, sql: &[u8]) -> bool {
        let Some(facts) = sql_analysis::parse(sql)
            .ok()
            .and_then(|parsed| sql_analysis::analyze_parsed(&parsed).ok())
        else {
            return false;
        };
        facts.calls.iter().all(|parts| {
            let name = match parts.as_slice() {
                [name] => name,
                [schema, name] if schema == "pg_catalog" => name,
                _ => return false,
            };
            !name.is_empty()
                && !self.external_names.contains(name)
                && !name.contains("_to_xml")
                && !name.starts_with("pg_stat_get_")
                && !matches!(
                    name.as_str(),
                    "currtid"
                        | "ts_stat"
                        | "ts_rewrite"
                        | "pg_relation_size"
                        | "pg_total_relation_size"
                        | "pg_table_size"
                        | "pg_indexes_size"
                        | "pg_relation_filepath"
                        | "pg_relation_filenode"
                        | "pg_sequence_last_value"
                        | "pg_database_size"
                        | "pg_tablespace_size"
                        | "pg_read_file"
                        | "pg_read_binary_file"
                )
        })
    }

    pub(crate) fn tables(
        &self,
        catalog: &CatalogIr,
        corpus: &SqlCorpus<'_>,
        description: &OperationDescription,
        model: Option<&ModelDeclaration>,
    ) -> Option<Vec<ChangesTable>> {
        // The changes part also reads uncaptured history.
        if self.external_coercions || description.input.changes.is_some() {
            return None;
        }
        let operation = &description.operation;
        for statement in &operation.statements {
            if !self.known_calls(corpus.statements.get(&statement.path)?) {
                return None;
            }
        }
        let mut tables = BTreeSet::new();
        for relation in &operation.relations {
            let schema = relation.schema.as_str();
            let name = relation.table.as_str();
            if let Some(view) = catalog.view(schema, name) {
                if self.opaque.contains(&(schema.to_owned(), name.to_owned())) {
                    return None;
                }
                tables.extend(
                    view.base_tables()
                        .iter()
                        .map(|base| (base.schema(), base.name())),
                );
            } else {
                tables.insert((schema, name));
            }
        }
        if let Some(model) = model {
            tables.insert((model.schema.as_str(), model.table.as_str()));
        }
        tables
            .into_iter()
            .map(|(schema, table)| {
                let pair = (schema.to_owned(), table.to_owned());
                (!self.opaque.contains(&pair)).then_some(ChangesTable {
                    schema: pair.0,
                    table: pair.1,
                })
            })
            .collect()
    }
}
