//! Projects declared field presence, null values and nested shapes.

use crate::manifest::{
    ContractFieldDeclaration, CountLimitDeclaration, CustomOperationInputDeclaration,
    FieldReference,
};
use crate::operation_contract::{ExplicitNull, FilterBinding, InputDeclaration, Omitted};
use serde::{Deserialize, Serialize};

fn field(path: String, type_name: String, required: bool, nullable: bool) -> FieldIr {
    FieldIr {
        path,
        type_name,
        required,
        nullable,
        revision: crate::manifest::Revision::default(),
        values: Vec::new(),
        children: Vec::new(),
        minimum: None,
        maximum: None,
        label: None,
        description: None,
        references: None,
        column: None,
    }
}

fn reference(reference: &FieldReference) -> ReferenceIr {
    ReferenceIr {
        model: reference.model.to_string(),
        narrowed_by: reference.narrowed_by.clone(),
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
            let mut array = field(leaf.path.clone(), "array".into(), leaf.required, false);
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
                    "array"
                } else {
                    "object"
                }
                .into(),
                true,
                false,
            ));
            tree.len() - 1
        });
    insert(&mut tree[index].children, leaf, rest, &path);
    tree.sort_by(|a, b| a.path.cmp(&b.path));
}

pub fn fields_of(fields: &[ContractFieldDeclaration]) -> Vec<FieldIr> {
    let mut tree = Vec::new();
    for declared in fields {
        let path = &declared.path;
        let mut leaf = field(
            path.clone(),
            declared.ty.as_str().to_owned(),
            true,
            declared.nullable,
        );
        leaf.values = values(&declared.values);
        leaf.revision.clone_from(&declared.revision);
        leaf.label.clone_from(&declared.label);
        leaf.description.clone_from(&declared.description);
        leaf.references = declared.references.as_ref().map(reference);
        insert(&mut tree, leaf, &path.split('.').collect::<Vec<_>>(), "");
    }
    tree
}

pub fn authored_input_fields(declaration: &CustomOperationInputDeclaration) -> Vec<FieldIr> {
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

pub fn input_fields_of(contract: &InputDeclaration) -> Vec<FieldIr> {
    if let Some(fields) = &contract.fields {
        return custom_fields(fields, contract.line.as_ref().map(|line| &line.limit));
    }
    let mut tree = Vec::new();
    for (name, member) in &contract.scalar_inputs {
        let mut declared = field(name.clone(), member.ty.clone(), member.required, false);
        declared.revision.clone_from(&member.revision);
        declared.label.clone_from(&member.text.label);
        declared.description.clone_from(&member.text.description);
        tree.push(declared);
    }
    for writable in contract.writable_fields.iter().flatten() {
        let mut declared = field(
            writable.path.clone(),
            writable.ty.as_str().to_owned(),
            writable.omitted == Omitted::InvalidInput,
            writable.explicit_null == ExplicitNull::Accepted,
        );
        declared.values = values(writable.values.as_deref().unwrap_or_default());
        declared.label.clone_from(&writable.text.label);
        declared.description.clone_from(&writable.text.description);
        declared.references = writable.references.as_ref().map(reference);
        declared.column = Some(writable.field.clone());
        insert(
            &mut tree,
            declared,
            &writable.path.split('.').collect::<Vec<_>>(),
            "",
        );
    }
    let mut sent_any = false;
    for filter in contract.filters.iter().flatten() {
        let name = &filter.field;
        let type_name = filter.ty.as_str();
        let required = filter.required;
        let sent = required && filter.default.is_none();
        let (path, declared) = match filter.binding {
            FilterBinding::List => {
                let path = format!("filter.{name}[]");
                let mut repeated = field(path.clone(), "array".into(), false, false);
                let mut item = field(path.clone(), type_name.into(), true, false);
                item.label.clone_from(&filter.text.label);
                item.description.clone_from(&filter.text.description);
                repeated.children.push(item);
                (path, repeated)
            }
            FilterBinding::Range => {
                let path = format!("filter.{name}");
                let mut range = field(path.clone(), "object".into(), sent, false);
                range.label.clone_from(&filter.text.label);
                range.description.clone_from(&filter.text.description);
                for bound in ["max", "min"] {
                    range.children.push(field(
                        format!("{path}.{bound}"),
                        type_name.into(),
                        required && bound == "min",
                        false,
                    ));
                }
                (path, range)
            }
            FilterBinding::Boolean => {
                let path = format!("filter.{name}");
                let mut empty = field(path.clone(), "boolean".into(), false, false);
                empty.label.clone_from(&filter.text.label);
                empty.description.clone_from(&filter.text.description);
                (path, empty)
            }
        };
        insert(
            &mut tree,
            declared,
            &path.split('.').collect::<Vec<_>>(),
            "",
        );
        if let Some(group) = tree.iter_mut().find(|item| item.path == "filter") {
            sent_any |= sent;
            group.required = sent_any;
        }
    }
    if contract.search.is_some() {
        tree.push(field("search".into(), "string".into(), false, false));
    }
    tree.sort();
    tree.dedup();
    tree
}

/// One field descriptor.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct FieldIr {
    /// Dotted path within its carrier, e.g. `value.purchase_order_id`.
    pub path: String,
    /// Contract type name, e.g. `uuid`, `text`, `timestamptz`, `int64`.
    pub type_name: String,
    /// Whether the contract admits null.
    pub nullable: bool,
    /// Whether the property must be present, independently of its null value.
    pub required: bool,
    /// Whether this signed integer is a revision serialized as a decimal JSON
    /// string, and the input path whose record it guards when the contract
    /// names one.
    #[serde(default, skip_serializing_if = "crate::manifest::Revision::is_absent")]
    pub revision: crate::manifest::Revision,
    /// Object members or repeated item members, ordered by path.
    pub children: Vec<FieldIr>,
    /// Declared repeated-item bounds.
    pub minimum: Option<u64>,
    pub maximum: Option<u64>,
    /// Closed value domain, when the contract declares one. Empty means open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    /// Authored field title, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Authored field description, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The record this input names, when it names one.
    ///
    /// An authored operation declares it. A generated action derives it from
    /// the column's own foreign key, so both arrive here the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references: Option<ReferenceIr>,
    /// The model column this input writes, when a generated write states one
    /// (`writable_fields[].field`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
}

/// The model whose record one input names.
///
/// Read straight from the contract file, so its members keep the spelling
/// `generate/operations.rs` writes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceIr {
    /// Model whose record the value names.
    pub model: String,
    /// Input path of the same operation that narrows the list, when one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narrowed_by: Option<String>,
}

/// Leaf descriptors for flat display controls and typed schema hints.
pub fn leaf_fields(fields: &[FieldIr]) -> Vec<&FieldIr> {
    fields
        .iter()
        .flat_map(|field| {
            if field.children.is_empty() {
                vec![field]
            } else {
                leaf_fields(&field.children)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn omission_does_not_permit_a_null_writable_value() {
        let input = serde_json::from_value(json!({"writable_fields":[{
            "field":"maker_id","path":"change.maker_id","type":"uuid",
            "omitted":"unchanged","explicit_null":"invalid_input"
        }]}))
        .unwrap();
        let fields = input_fields_of(&input);
        let fields = &fields[0].children;
        assert!(!fields[0].required);
        assert!(!fields[0].nullable);
    }
}
