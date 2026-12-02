use wamn_package::schema::ForeignKeyColumn;
use wamn_scalar::SqlValueType;
use wamn_schema::ir::{
    CatalogIr, Column, ColumnGeneration, Constraint, Exclusion, ExclusionAccessMethod,
    ExclusionElement, ExclusionKey, ForeignKeyAction, IdentityMode, Index, IndexColumn,
    IndexDirection, IrErrorType, Table, postgres_type,
};

fn complete_ir(reverse_collections: bool) -> CatalogIr {
    let mut widget_columns = vec![
        Column::new(
            "status",
            SqlValueType::Text,
            false,
            Some("'open'::text".into()),
            None,
        ),
        Column::new(
            "row_version",
            SqlValueType::Int64,
            false,
            Some("1".into()),
            None,
        ),
        Column::new("ratio", SqlValueType::Float64, false, None, None),
        Column::new("payload", SqlValueType::Bytes, false, None, None),
        Column::new("metadata", SqlValueType::Json, true, None, None),
        Column::new(
            "id",
            SqlValueType::Uuid,
            false,
            Some("uuidv7()".into()),
            None,
        ),
        Column::new("enabled", SqlValueType::Boolean, false, None, None),
        Column::new(
            "created_at",
            SqlValueType::Timestamptz,
            false,
            Some("CURRENT_TIMESTAMP".into()),
            None,
        ),
        Column::new("count", SqlValueType::Int32, false, None, None),
        Column::new(
            "amount",
            SqlValueType::Numeric,
            false,
            Some("0".into()),
            None,
        ),
        Column::new(
            "sequence_id",
            SqlValueType::Int64,
            false,
            None,
            Some(ColumnGeneration::Identity {
                mode: IdentityMode::Always,
            }),
        ),
        Column::new(
            "status_key",
            SqlValueType::Text,
            false,
            None,
            Some(ColumnGeneration::stored("lower(status)")),
        ),
    ];
    let mut widget_constraints = vec![
        Constraint::check("widget_amount_check", "(amount >= (0)::numeric)").unwrap(),
        Constraint::unique("widget_status_id_key", ["status", "id"]).unwrap(),
        Constraint::primary_key("widget_id_pkey", ["id"]).unwrap(),
    ];
    let mut widget_indexes = vec![
        Index::new(
            "widget_status_idx",
            vec![IndexColumn::new("status", IndexDirection::Asc)],
        )
        .unwrap()
        .with_unique_predicate("enabled"),
        Index::new(
            "widget_created_at_idx",
            vec![IndexColumn::new("created_at", IndexDirection::Desc)],
        )
        .unwrap(),
    ];

    let mut line_columns = vec![
        Column::new("id", SqlValueType::Uuid, false, None, None),
        Column::new("widget_id", SqlValueType::Uuid, false, None, None),
    ];
    let mut line_constraints = vec![
        Constraint::foreign_key(
            "widget_line_widget_id_fkey",
            vec![ForeignKeyColumn::new("widget_id", "id")],
            "inventory",
            "widget",
            ForeignKeyAction::NoAction,
            ForeignKeyAction::Cascade,
        )
        .unwrap(),
        Constraint::primary_key("widget_line_id_pkey", ["id"]).unwrap(),
    ];

    if reverse_collections {
        widget_columns.reverse();
        widget_constraints.reverse();
        widget_indexes.reverse();
        line_columns.reverse();
        line_constraints.reverse();
    }

    let widget = Table::new(
        "inventory",
        "widget",
        widget_columns,
        widget_constraints,
        widget_indexes,
    );
    let widget_line = Table::new(
        "inventory",
        "widget_line",
        line_columns,
        line_constraints,
        vec![
            Index::new(
                "widget_line_widget_id_idx",
                vec![IndexColumn::new("widget_id", IndexDirection::Asc)],
            )
            .unwrap(),
        ],
    );

    let tables = if reverse_collections {
        vec![widget_line, widget]
    } else {
        vec![widget, widget_line]
    };
    CatalogIr::new(tables)
}

#[test]
fn canonical_bytes_freeze_the_complete_ir() {
    let ir = complete_ir(false);
    let expected = concat!(
        r#"{"tables":[{"schema":"inventory","name":"widget","columns":["#,
        r#"{"name":"amount","type":"numeric","nullable":false,"default":"0","generation":null},"#,
        r#"{"name":"count","type":"int32","nullable":false,"default":null,"generation":null},"#,
        r#"{"name":"created_at","type":"timestamptz","nullable":false,"default":"CURRENT_TIMESTAMP","generation":null},"#,
        r#"{"name":"enabled","type":"boolean","nullable":false,"default":null,"generation":null},"#,
        r#"{"name":"id","type":"uuid","nullable":false,"default":"uuidv7()","generation":null},"#,
        r#"{"name":"metadata","type":"json","nullable":true,"default":null,"generation":null},"#,
        r#"{"name":"payload","type":"bytes","nullable":false,"default":null,"generation":null},"#,
        r#"{"name":"ratio","type":"float64","nullable":false,"default":null,"generation":null},"#,
        r#"{"name":"row_version","type":"int64","nullable":false,"default":"1","generation":null},"#,
        r#"{"name":"sequence_id","type":"int64","nullable":false,"default":null,"generation":{"type":"identity","mode":"always"}},"#,
        r#"{"name":"status","type":"text","nullable":false,"default":"'open'::text","generation":null},"#,
        r#"{"name":"status_key","type":"text","nullable":false,"default":null,"generation":{"type":"stored","expression":"lower(status)"}}],"#,
        r#""constraints":[{"name":"widget_amount_check","type":"check","expression":"(amount >= (0)::numeric)"},"#,
        r#"{"name":"widget_id_pkey","type":"primary_key","columns":["id"]},"#,
        r#"{"name":"widget_status_id_key","type":"unique","columns":["status","id"]}],"#,
        r#""indexes":[{"name":"widget_created_at_idx","columns":[{"name":"created_at","direction":"desc"}]},"#,
        r#"{"name":"widget_status_idx","columns":[{"name":"status","direction":"asc"}],"unique_predicate":"enabled"}]},"#,
        r#"{"schema":"inventory","name":"widget_line","columns":["#,
        r#"{"name":"id","type":"uuid","nullable":false,"default":null,"generation":null},"#,
        r#"{"name":"widget_id","type":"uuid","nullable":false,"default":null,"generation":null}],"#,
        r#""constraints":[{"name":"widget_line_id_pkey","type":"primary_key","columns":["id"]},"#,
        r#"{"name":"widget_line_widget_id_fkey","type":"foreign_key","columns":[{"column":"widget_id","referenced_column":"id"}],"referenced_schema":"inventory","referenced_table":"widget","on_update":"no_action","on_delete":"cascade"}],"#,
        r#""indexes":[{"name":"widget_line_widget_id_idx","columns":[{"name":"widget_id","direction":"asc"}]}]}]}"#,
    )
    .as_bytes();

    assert_eq!(ir.canonical_json_bytes(), expected);
    assert_eq!(serde_json::from_slice::<CatalogIr>(expected).unwrap(), ir);
}

#[test]
fn canonical_bytes_ignore_input_collection_order() {
    assert_eq!(
        complete_ir(false).canonical_json_bytes(),
        complete_ir(true).canonical_json_bytes()
    );
}

#[test]
fn frozen_types_and_names_refuse_unsupported_input() {
    let constraint_name_error = Constraint::primary_key("", ["id"]).unwrap_err();
    assert_eq!(constraint_name_error.error_type(), IrErrorType::EmptyName);
    assert_eq!(constraint_name_error.input(), "constraint");

    let index_name_error = Index::new("", Vec::new()).unwrap_err();
    assert_eq!(index_name_error.error_type(), IrErrorType::EmptyName);

    assert_eq!(postgres_type("boolean").unwrap(), SqlValueType::Boolean);
    assert_eq!(postgres_type("integer").unwrap(), SqlValueType::Int32);
    assert_eq!(postgres_type("bigint").unwrap(), SqlValueType::Int64);
    assert_eq!(
        postgres_type("double precision").unwrap(),
        SqlValueType::Float64
    );
    assert_eq!(postgres_type("text").unwrap(), SqlValueType::Text);
    assert_eq!(postgres_type("bytea").unwrap(), SqlValueType::Bytes);
    assert_eq!(postgres_type("numeric").unwrap(), SqlValueType::Numeric);
    assert_eq!(
        postgres_type("timestamp with time zone").unwrap(),
        SqlValueType::Timestamptz
    );
    assert_eq!(postgres_type("jsonb").unwrap(), SqlValueType::Json);
    assert_eq!(postgres_type("uuid").unwrap(), SqlValueType::Uuid);

    assert_eq!(
        postgres_type("character varying").unwrap(),
        SqlValueType::Text
    );
    let type_error = postgres_type("date").unwrap_err();
    assert_eq!(type_error.error_type(), IrErrorType::UnsupportedType);
    assert_eq!(type_error.input(), "date");
}

fn exclusion_ir(reverse_collections: bool) -> CatalogIr {
    let mut exclusions = vec![
        Exclusion::new(
            "dock_appointment_no_overlap",
            ExclusionAccessMethod::Gist,
            vec![
                ExclusionKey::new(ExclusionElement::column("dock_id"), "="),
                ExclusionKey::new(
                    ExclusionElement::expression("tstzrange(starts_at, ends_at)"),
                    "&&",
                ),
            ],
            // The catalog reports the expression's columns as dependencies, so
            // they are part of the set even though no key names them.
            ["starts_at", "dock_id", "ends_at"],
        )
        .unwrap(),
        Exclusion::new(
            "dock_appointment_one_carrier",
            ExclusionAccessMethod::Gist,
            vec![ExclusionKey::new(
                ExclusionElement::column("carrier_id"),
                "=",
            )],
            ["carrier_id"],
        )
        .unwrap(),
    ];
    if reverse_collections {
        exclusions.reverse();
    }
    CatalogIr::new(vec![
        Table::new(
            "inventory",
            "dock_appointment",
            vec![Column::new(
                "dock_id",
                SqlValueType::Uuid,
                false,
                None,
                None,
            )],
            vec![Constraint::primary_key("dock_appointment_dock_id_pkey", ["dock_id"]).unwrap()],
            Vec::new(),
        )
        .with_exclusions(exclusions),
    ])
}

#[test]
fn canonical_bytes_freeze_an_exclusion_constraint() {
    let expected = concat!(
        r#"{"tables":[{"schema":"inventory","name":"dock_appointment","columns":["#,
        r#"{"name":"dock_id","type":"uuid","nullable":false,"default":null,"generation":null}],"#,
        r#""constraints":[{"name":"dock_appointment_dock_id_pkey","type":"primary_key","columns":["dock_id"]}],"#,
        r#""indexes":[],"#,
        r#""exclusions":[{"name":"dock_appointment_no_overlap","access_method":"gist","keys":["#,
        r#"{"element":"column","name":"dock_id","operator":"="},"#,
        r#"{"element":"expression","expression":"tstzrange(starts_at, ends_at)","operator":"&&"}],"#,
        r#""columns":["dock_id","ends_at","starts_at"]},"#,
        r#"{"name":"dock_appointment_one_carrier","access_method":"gist","keys":["#,
        r#"{"element":"column","name":"carrier_id","operator":"="}],"#,
        r#""columns":["carrier_id"]}]}]}"#,
    )
    .as_bytes();

    assert_eq!(exclusion_ir(false).canonical_json_bytes(), expected);
    // Exclusion constraints normalize like every other unordered collection,
    // while the keys inside one keep the order the constraint declares.
    assert_eq!(
        exclusion_ir(true).canonical_json_bytes(),
        exclusion_ir(false).canonical_json_bytes()
    );

    let name_error =
        Exclusion::new("", ExclusionAccessMethod::Gist, Vec::new(), [""; 0]).unwrap_err();
    assert_eq!(name_error.error_type(), IrErrorType::EmptyName);
}

#[test]
fn a_table_without_an_exclusion_constraint_keeps_its_canonical_bytes() {
    let document: serde_json::Value =
        serde_json::from_slice(&complete_ir(false).canonical_json_bytes()).unwrap();
    assert!(
        document["tables"]
            .as_array()
            .unwrap()
            .iter()
            .all(|table| table.get("exclusions").is_none())
    );
}
