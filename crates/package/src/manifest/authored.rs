//! Author-provided declarations before WIT and PostgreSQL supply types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{
    AuthoredManifest, CommandIdempotence, CommandTransaction, ContractFieldDeclaration,
    CountLimitDeclaration, CustomOperationDeclaration, CustomOperationInputDeclaration,
    CustomOperationResultDeclaration, FieldReference, ListDeclaration,
    OperationErrorDetailDeclaration, OperationVisibility, PackageManifest, SourceName,
    StaticSqlFetch, StaticSqlStatementDeclaration, deserialize_custom_operation_type,
};
use crate::{OperationType, SignedFileRead, local_operation::LocalOperation};

impl AuthoredManifest {
    /// Complete the manifest after the caller describes each SQL statement.
    pub fn into_described<D, E>(
        mut self,
        mut describe: impl FnMut(
            &LocalOperation,
            &SourceName,
            AuthoredStatement,
            &[ContractFieldDeclaration],
        ) -> Result<StaticSqlStatementDeclaration, E>,
    ) -> Result<PackageManifest<D>, E> {
        let mut custom_operations = BTreeMap::new();
        for (name, mut operation) in std::mem::take(&mut self.custom_operations) {
            let statements = std::mem::take(&mut operation.statements)
                .into_iter()
                .map(|(statement_name, statement)| {
                    describe(&name, &statement_name, statement, &operation.input.fields)
                        .map(|statement| (statement_name, statement))
                })
                .collect::<Result<_, _>>()?;
            custom_operations.insert(name, operation.into_described(statements));
        }
        Ok(self.with_described_operations(custom_operations))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthoredOperation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topics: Option<Vec<crate::event_topic::EventTopic>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<wamn_role::RoleName>,
    pub changes: Option<bool>,
    pub sync: Option<bool>,
    #[serde(
        rename = "type",
        deserialize_with = "deserialize_custom_operation_type"
    )]
    pub type_: OperationType,
    pub visibility: OperationVisibility,
    pub permission: Option<LocalOperation>,
    pub component: Option<SourceName>,
    pub connection: Option<SourceName>,
    pub input: AuthoredInput,
    pub result: Option<AuthoredResult>,
    #[serde(default)]
    pub error_text: BTreeMap<SourceName, String>,
    #[serde(default)]
    pub constraint_errors: BTreeMap<SourceName, SourceName>,
    #[serde(default)]
    pub statements: BTreeMap<SourceName, AuthoredStatement>,
    pub transaction: Option<CommandTransaction>,
    pub automatic_retry: Option<bool>,
    pub idempotent_by: Option<CommandIdempotence>,
    pub label: Option<String>,
    pub description: Option<String>,
    pub lists: Option<ListDeclaration>,
    #[serde(skip_deserializing)]
    pub wit_result: Option<CustomOperationResultDeclaration>,
    #[serde(skip_deserializing)]
    pub errors: Vec<SourceName>,
    #[serde(skip_deserializing)]
    pub error_details: BTreeMap<SourceName, OperationErrorDetailDeclaration>,
}

impl AuthoredOperation {
    fn into_described(
        self,
        statements: BTreeMap<SourceName, StaticSqlStatementDeclaration>,
    ) -> CustomOperationDeclaration {
        CustomOperationDeclaration {
            topics: self.topics,
            role: self.role,
            changes: self.changes,
            changes_source: None,
            sync: self.sync,
            type_: self.type_,
            visibility: self.visibility,
            permission: self.permission,
            component: self.component,
            connection: self.connection,
            input: CustomOperationInputDeclaration {
                raw_body_maximum: self.input.raw_body_maximum,
                envelope: self.input.envelope,
                line: self.input.line,
                fields: self.input.fields,
            },
            result: self.wit_result,
            errors: (!self.errors.is_empty()).then_some(self.errors),
            error_details: self.error_details,
            constraint_errors: self.constraint_errors,
            relations: Vec::new(),
            statements,
            transaction: self.transaction,
            automatic_retry: self.automatic_retry,
            idempotent_by: self.idempotent_by,
            label: self.label,
            description: self.description,
            lists: self.lists,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthoredInput {
    pub raw_body_maximum: Option<u32>,
    pub envelope: Option<CountLimitDeclaration>,
    pub line: Option<CountLimitDeclaration>,
    pub key: Option<String>,
    pub request_id: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, FieldLabel>,
    #[serde(default)]
    pub revision_guards: BTreeMap<String, String>,
    #[serde(skip_deserializing)]
    pub fields: Vec<ContractFieldDeclaration>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthoredResult {
    #[serde(default)]
    pub signed_reads: BTreeMap<String, SignedFileRead>,
    #[serde(default)]
    pub labels: BTreeMap<String, FieldLabel>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FieldLabel {
    pub label: Option<String>,
    pub description: Option<String>,
    pub references: Option<FieldReference>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthoredStatement {
    pub fetch: StaticSqlFetch,
    pub binds: Vec<SourceName>,
    #[serde(skip_deserializing)]
    pub path: String,
}
