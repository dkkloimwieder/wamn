import manifest

_package_id = "wamn_inventory"
_posting_line_maximum = 100
_stamp_columns = ["created_at", "created_by", "updated_at", "updated_by"]
_actor_fields = {created_by = {role = "actor"}, updated_by = {role = "actor"}}

manifest.Package {
    package = {id = _package_id, version = "0.4.0"}
    client_package = {name = "wamn-inventory"}
    sequences = {
        inventory = {pattern = "INV{seq:n,width=6}"}
        inv_trx = {pattern = "IT{seq:n,width=6}"}
    }
    models = {
        item_type = manifest.Model("item_type", "inv") {
            table = "item_type"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        item_status = manifest.Model("item_status", "inv") {
            table = "item_status"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        item_revision_status = manifest.Model("item_revision_status", "inv") {
            table = "item_revision_status"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        facility_status = manifest.Model("facility_status", "inv") {
            table = "facility_status"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        location_type = manifest.Model("location_type", "inv") {
            table = "location_type"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        location_status = manifest.Model("location_status", "inv") {
            table = "location_status"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        inventory_type = manifest.Model("inventory_type", "inv") {
            table = "inventory_type"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        inventory_status = manifest.Model("inventory_status", "inv") {
            table = "inventory_status"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        inv_trx_line_type = manifest.Model("inv_trx_line_type", "inv") {
            table = "inv_trx_line_type"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        inv_trx_reason = manifest.Model("inv_trx_reason", "inv") {
            table = "inv_trx_reason"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        unit_of_measure_type = manifest.Model("unit_of_measure_type", "inv") {
            table = "unit_of_measure_type"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "none"}
            fields = _actor_fields
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        unit_of_measure = manifest.Model("unit_of_measure", "inv") {
            table = "unit_of_measure"
            owner = _package_id
            default_sort = {field = "code", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "none"}
            fields = _actor_fields
            operations: {
                get: {result = "one"}
                query: {result = "page"}
            }
        }
        facility = manifest.Model("facility", "inv") {
            table = "facility"
            owner = _package_id
            default_sort = {field = "number", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            operations: {
                get: {result = "one"}
                query: {result = "page"}
                create: {writable_fields = ["number", "name", "status_id"], result = "one"}
                update: {writable_fields = ["name", "status_id"], revision_field = "row_version", result = "one"}
            }
        }
        location = manifest.Model("location", "inv") {
            table = "location"
            owner = _package_id
            default_sort = {field = "number", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            operations: {
                get: {result = "one"}
                query: {result = "page"}
                create: {writable_fields = ["facility_id", "number", "name", "type_id", "status_id"], result = "one"}
                update: {writable_fields = ["name", "status_id"], revision_field = "row_version", result = "one"}
            }
        }
        item = manifest.Model("item", "inv") {
            table = "item"
            owner = _package_id
            default_sort = {field = "number", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            operations: {
                get: {result = "one"}
                query: {result = "page"}
                create: {
                    writable_fields = [
                        "number", "name", "description", "reference_number", "weight", "weight_uom_id",
                        "uom_type_id", "stock_uom_id", "purchase_uom_id", "sales_uom_id",
                        "consumption_uom_id", "type_id", "status_id",
                    ]
                    result = "one"
                }
                update: {
                    writable_fields = ["name", "description", "status_id"]
                    revision_field = "row_version"
                    result = "one"
                }
            }
        }
        item_revision = manifest.Model("item_revision", "inv") {
            table = "item_revision"
            owner = _package_id
            default_sort = {field = "revision", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            operations: {
                get: {result = "one"}
                query: {result = "page"}
                create: {
                    writable_fields = ["item_id", "revision", "status_id", "description", "effective_at", "expiration_at"]
                    result = "one"
                }
                update: {writable_fields = ["description", "status_id"], revision_field = "row_version", result = "one"}
            }
        }
        inventory = manifest.Model("inventory", "inv") {
            table = "inventory"
            owner = _package_id
            default_sort = {field = "created_at", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            min_lengths = {id = 1}
            field_text = {id = {label = "Inventory Number"}}
            operations: {
                get: {result = "one", revision_field = "row_version"}
                query: {
                    result = "page"
                    sort = {fields = ["created_at"], directions = ["ascending", "descending"]}
                }
            }
        }
        inv_trx = manifest.Model("inv_trx", "inv") {
            table = "inv_trx"
            owner = _package_id
            default_sort = {field = "created_at", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "none"}
            fields = _actor_fields
            operations = {}
        }
        inv_trx_line = manifest.Model("inv_trx_line", "inv") {
            table = "inv_trx_line"
            owner = _package_id
            default_sort = {field = "created_at", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "none"}
            fields = _actor_fields
            operations = {}
        }
    }
    custom_operations = {
        "inventory.open" = manifest.Command("inventory.open") {
            transaction = "explicit_per_input"
            idempotent_by = "claim"
            input: {
                request_id = "request_id"
                key = "idempotency_key"
                envelope = {minimum = 1, maximum = 1}
                line = {minimum = 1, maximum = _posting_line_maximum}
                labels = {
                    "reason_id" = {references = {model = "inv_trx_reason"}}
                    "line[].item_id" = {references = {model = "item"}}
                    "line[].item_revision_id" = {references = {model = "item_revision"}}
                    "line[].location_id" = {references = {model = "location"}}
                    "line[].type_id" = {references = {model = "inventory_type"}}
                    "line[].status_id" = {references = {model = "inventory_status"}}
                }
            }
            statements = {
                add_header = {fetch = "optional_one", binds = ["transaction_number", "occurred_at", "reason_id", "memo"]}
                add_line = {
                    fetch = "one"
                    binds = [
                        "inventory_number", "item_id", "item_revision_id", "location_id", "type_id",
                        "status_id", "quantity", "transaction_id", "line_number",
                    ]
                }
            }
        }
        "inventory.adjust" = manifest.Command("inventory.adjust") {
            transaction = "explicit_per_input"
            idempotent_by = "claim"
            input: {
                request_id = "request_id"
                key = "idempotency_key"
                envelope = {minimum = 1, maximum = 1}
                line = {minimum = 1, maximum = _posting_line_maximum}
                revision_guards = {"line[].expected_row_version" = "line[].inventory_id"}
                labels = {
                    "reason_id" = {references = {model = "inv_trx_reason"}}
                    "line[].inventory_id" = {references = {model = "inventory"}}
                }
            }
            statements = {
                plan = {fetch = "one", binds = ["requested_lines", "reason_id"]}
                post = {
                    fetch = "bounded_list"
                    binds = ["transaction_number", "occurred_at", "reason_id", "memo", "changes"]
                }
            }
        }
        "inventory.move" = manifest.Command("inventory.move") {
            transaction = "explicit_per_input"
            idempotent_by = "claim"
            input: {
                request_id = "request_id"
                key = "idempotency_key"
                envelope = {minimum = 1, maximum = 1}
                line = {minimum = 1, maximum = _posting_line_maximum}
                revision_guards = {"line[].expected_row_version" = "line[].inventory_id"}
                labels = {
                    "reason_id" = {references = {model = "inv_trx_reason"}}
                    "line[].inventory_id" = {references = {model = "inventory"}}
                    "line[].dst_location_id" = {references = {model = "location"}}
                }
            }
            statements = {
                plan = {fetch = "one", binds = ["requested_lines", "reason_id"]}
                post = {
                    fetch = "bounded_list"
                    binds = ["transaction_number", "occurred_at", "reason_id", "memo", "changes"]
                }
            }
        }
        "inventory.status_change" = manifest.Command("inventory.status_change") {
            transaction = "explicit_per_input"
            idempotent_by = "claim"
            input: {
                request_id = "request_id"
                key = "idempotency_key"
                envelope = {minimum = 1, maximum = 1}
                line = {minimum = 1, maximum = _posting_line_maximum}
                revision_guards = {"line[].expected_row_version" = "line[].inventory_id"}
                labels = {
                    "reason_id" = {references = {model = "inv_trx_reason"}}
                    "line[].inventory_id" = {references = {model = "inventory"}}
                    "line[].dst_status_id" = {references = {model = "inventory_status"}}
                }
            }
            statements = {
                plan = {fetch = "one", binds = ["requested_lines", "reason_id"]}
                post = {
                    fetch = "bounded_list"
                    binds = ["transaction_number", "occurred_at", "reason_id", "memo", "changes"]
                }
            }
        }
        "inventory.split" = manifest.Command("inventory.split") {
            transaction = "explicit_per_input"
            idempotent_by = "claim"
            input: {
                request_id = "request_id"
                key = "idempotency_key"
                envelope = {minimum = 1, maximum = 1}
                revision_guards = {"expected_row_version" = "inventory_id"}
                labels = {
                    "reason_id" = {references = {model = "inv_trx_reason"}}
                    "inventory_id" = {references = {model = "inventory"}}
                }
            }
            statements = {
                plan = {fetch = "one", binds = ["inventory_id", "expected_row_version", "split_quantity", "reason_id"]}
                post = {
                    fetch = "bounded_list"
                    binds = ["transaction_number", "occurred_at", "reason_id", "memo", "changes", "inventory_number"]
                }
            }
        }
        "inventory.merge" = manifest.Command("inventory.merge") {
            transaction = "explicit_per_input"
            idempotent_by = "claim"
            input: {
                request_id = "request_id"
                key = "idempotency_key"
                envelope = {minimum = 1, maximum = 1}
                line = {minimum = 2, maximum = _posting_line_maximum}
                revision_guards = {"line[].expected_row_version" = "line[].inventory_id"}
                labels = {
                    "reason_id" = {references = {model = "inv_trx_reason"}}
                    "dst_inventory_id" = {references = {model = "inventory"}}
                    "line[].inventory_id" = {references = {model = "inventory"}}
                }
            }
            statements = {
                plan = {fetch = "one", binds = ["requested_lines", "reason_id", "dst_inventory_id"]}
                post = {
                    fetch = "bounded_list"
                    binds = ["transaction_number", "occurred_at", "reason_id", "memo", "changes"]
                }
            }
        }
        "inventory.current" = manifest.Projection("inventory.current") {
            lists = {key_field = "id"}
            statements = {
                by_id = {fetch = "optional_one", binds = ["id"]}
                current = {
                    fetch = "bounded_list"
                    binds = ["id", "item_id", "facility_id", "location_id", "status_id", "after_cursor"]
                }
                validate_cursor = {fetch = "one", binds = ["after_cursor"]}
            }
        }

        "inventory.history" = manifest.Projection("inventory.history") {
            lists = {key_field = "cursor"}
            statements = {
                validate_cursor = {fetch = "one", binds = ["inventory_id", "cursor_id"]}
                history = {fetch = "bounded_list", binds = ["inventory_id", "after_cursor", "previous_page"]}
            }
        }
        "inventory.transaction" = manifest.Projection("inventory.transaction") {
            lists = {key_field = "id"}
            statements = {
                effects = {fetch = "bounded_list", binds = ["transaction_id"]}
            }
        }
        "inventory.trace" = manifest.Projection("inventory.trace") {
            statements = {
                neighbors = {
                    fetch = "bounded_list"
                    binds = ["inventory_id", "direction", "step_limit", "known_edges"]
                }
                effects = {fetch = "bounded_list", binds = ["inventory_ids", "effect_limit"]}
                identities = {fetch = "bounded_list", binds = ["inventory_ids"]}
            }
        }
    }
    components = {wamn_inventory = {written_join_order = True}}
    routes = {
        operations = {
            "inventory.open" = {id = "inventory-open-http", path = "/inventory/open"}
            "inventory.adjust" = {id = "inventory-adjust-http", path = "/inventory/adjust"}
            "inventory.move" = {id = "inventory-move-http", path = "/inventory/move"}
            "inventory.status_change" = {id = "inventory-status-change-http", path = "/inventory/status-change"}
            "inventory.split" = {id = "inventory-split-http", path = "/inventory/split"}
            "inventory.merge" = {id = "inventory-merge-http", path = "/inventory/merge"}
            "inventory.current" = {id = "inventory-current-http", path = "/inventory/current"}
            "inventory.history" = {id = "inventory-history-http", path = "/inventory/history"}
            "inventory.transaction" = {id = "inventory-transaction-http", path = "/inventory/transaction"}
            "inventory.trace" = {id = "inventory-trace-http", path = "/inventory/trace"}
        }
    }
}
