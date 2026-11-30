//! Projects declared field presence, null values and nested shapes.

use serde::Deserialize;
use wamn_scalar::SqlValueType;

use wamn_package::manifest::{
    ContractFieldDeclaration, CountLimitDeclaration, CustomOperationInputDeclaration, FieldText,
    FilterDeclaration,
};
use wamn_package::operation_contract::{
    ExplicitNull, FilterBinding, Omitted, ScalarInput, WritableInput,
};

fn field(path: String, ty: FieldType, required: bool, nullable: bool) -> FieldIr {
    FieldIr {
        path,
        ty,
        required,
        nullable,
        values: Vec::new(),
        children: Vec::new(),
        minimum: None,
        maximum: None,
        label: None,
        description: None,
    }
}

fn values(values: &[String]) -> Vec<String> {
    let mut values = values.to_vec();
    values.sort();
    values.dedup();
    values
}

fn insert(tree: &mut Vec<FieldIr>, leaf: FieldIr, segments: &[&str], prefix: &str) {
    let Some((segment, rest)) = segments.split_first() else {
        return;
    };
    if rest.is_empty() {
        // A leaf path ending in `[]` declares repeated scalars: an array
        // whose one child is the element, at the same path.
        let leaf = if segment.ends_with("[]") {
            let mut array = field(leaf.path.clone(), FieldType::Array, leaf.required, false);
            array.children.push(leaf);
            array
        } else {
            leaf
        };
        tree.push(leaf);
        tree.sort_by(|a, b| a.path.cmp(&b.path));
        tree.dedup();
        return;
    }
    let path = if prefix.is_empty() {
        (*segment).to_owned()
    } else {
        format!("{prefix}.{segment}")
    };
    let index = tree
        .iter()
        .position(|item| item.path == path)
        .unwrap_or_else(|| {
            tree.push(field(
                path.clone(),
                if segment.ends_with("[]") {
                    FieldType::Array
                } else {
                    FieldType::Object
                },
                true,
                false,
            ));
            tree.len() - 1
        });
    insert(&mut tree[index].children, leaf, rest, &path);
    tree.sort_by(|a, b| a.path.cmp(&b.path));
}

pub(super) fn fields_of(fields: &[ContractFieldDeclaration]) -> Vec<FieldIr> {
    let mut tree = Vec::new();
    for declared in fields {
        let path = &declared.path;
        let mut leaf = field(
            path.clone(),
            FieldType::Scalar(declared.ty),
            true,
            declared.nullable,
        );
        leaf.values = values(&declared.values);
        leaf.label.clone_from(&declared.label);
        leaf.description.clone_from(&declared.description);
        insert(&mut tree, leaf, &path.split('.').collect::<Vec<_>>(), "");
    }
    tree
}

pub(super) fn authored_input_fields(declaration: &CustomOperationInputDeclaration) -> Vec<FieldIr> {
    custom_fields(&declaration.fields, declaration.line.as_ref())
}

fn custom_fields(
    fields: &[ContractFieldDeclaration],
    bounds: Option<&CountLimitDeclaration>,
) -> Vec<FieldIr> {
    let mut tree = fields_of(fields);
    // The line bound owns the repeated group and its text.
    if let Some(bounds) = bounds
        && let Some(value) = tree.iter_mut().find(|field| field.path == "value")
        && let Some(line) = value
            .children
            .iter_mut()
            .find(|field| field.path == "value.line[]")
    {
        line.minimum = Some(u64::from(bounds.minimum));
        line.maximum = Some(u64::from(bounds.maximum));
        line.label.clone_from(&bounds.label);
        line.description.clone_from(&bounds.description);
    }
    tree
}

pub(super) fn scalar_fields(
    inputs: &std::collections::BTreeMap<String, ScalarInput>,
) -> Vec<FieldIr> {
    inputs
        .iter()
        .map(|(name, member)| {
            let mut declared = field(
                name.clone(),
                FieldType::Scalar(scalar_input_type(&member.ty)),
                member.required,
                false,
            );
            declared.label.clone_from(&member.text.label);
            declared.description.clone_from(&member.text.description);
            declared
        })
        .collect()
}

pub(super) fn writable_fields(tree: &mut Vec<FieldIr>, columns: &[WritableInput]) {
    for writable in columns {
        let mut declared = field(
            writable.path.clone(),
            FieldType::Scalar(writable.ty),
            writable.omitted == Omitted::InvalidInput,
            writable.explicit_null == ExplicitNull::Accepted,
        );
        declared.values = values(writable.values.as_deref().unwrap_or_default());
        declared.label.clone_from(&writable.text.label);
        declared.description.clone_from(&writable.text.description);
        insert(
            tree,
            declared,
            &writable.path.split('.').collect::<Vec<_>>(),
            "",
        );
    }
}

pub(super) fn filter_group() -> FieldIr {
    field("filter".into(), FieldType::Object, false, false)
}

pub(super) fn add_filter_field(
    group: &mut FieldIr,
    filter: &FilterDeclaration,
    ty: SqlValueType,
    text: &FieldText,
) {
    let name = &filter.field;
    let ty = FieldType::Scalar(ty);
    let required = filter.required;
    let sent = required && filter.default.is_none();
    let declared = match FilterBinding::from(filter.match_mode) {
        FilterBinding::List => {
            let path = format!("filter.{name}[]");
            let mut repeated = field(path.clone(), FieldType::Array, false, false);
            let mut item = field(path, ty, true, false);
            item.label.clone_from(&text.label);
            item.description.clone_from(&text.description);
            repeated.children.push(item);
            repeated
        }
        FilterBinding::Range => {
            let path = format!("filter.{name}");
            let mut range = field(path.clone(), FieldType::Object, sent, false);
            range.label.clone_from(&text.label);
            range.description.clone_from(&text.description);
            for bound in ["max", "min"] {
                range.children.push(field(
                    format!("{path}.{bound}"),
                    ty,
                    required && bound == "min",
                    false,
                ));
            }
            range
        }
        FilterBinding::Boolean => {
            let path = format!("filter.{name}");
            let mut empty = field(path, FieldType::Scalar(SqlValueType::Boolean), false, false);
            empty.label.clone_from(&text.label);
            empty.description.clone_from(&text.description);
            empty
        }
    };
    group.children.push(declared);
    group.required |= sent;
}

pub(super) fn search_field() -> FieldIr {
    field(
        "search".into(),
        FieldType::Scalar(SqlValueType::Text),
        false,
        false,
    )
}

fn scalar_input_type(name: &str) -> SqlValueType {
    if name == "string" {
        // The request ID uses the JSON string type name in the input contract.
        return SqlValueType::Text;
    }
    SqlValueType::deserialize(
        serde::de::value::StrDeserializer::<serde::de::value::Error>::new(name),
    )
    .expect("generated scalar input has a valid SQL value type")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FieldType {
    Scalar(SqlValueType),
    Array,
    Object,
}

/// One field descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FieldIr {
    /// Dotted path within its carrier, e.g. `value.purchase_order_id`.
    pub path: String,
    pub ty: FieldType,
    /// Whether the contract admits null.
    pub nullable: bool,
    /// Whether the property must be present, independently of its null value.
    pub required: bool,
    /// Object members or repeated item members.
    pub children: Vec<FieldIr>,
    /// Declared repeated-item bounds.
    pub minimum: Option<u64>,
    pub maximum: Option<u64>,
    /// Closed value domain, when the contract declares one. Empty means open.
    pub values: Vec<String>,
    /// Authored field title, when declared.
    pub label: Option<String>,
    /// Authored field description, when declared.
    pub description: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omission_does_not_permit_a_null_writable_value() {
        let mut fields = Vec::new();
        writable_fields(
            &mut fields,
            &[WritableInput {
                field: "maker_id".into(),
                path: "change.maker_id".into(),
                ty: SqlValueType::Uuid,
                omitted: Omitted::Unchanged,
                explicit_null: ExplicitNull::InvalidInput,
                values: None,
                references: None,
                text: FieldText::default(),
            }],
        );
        let fields = &fields[0].children;
        assert!(!fields[0].required);
        assert!(!fields[0].nullable);
    }
}
