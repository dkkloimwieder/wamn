import manifest

_package_id = "wamn_inventory"
_stamp_columns = ["created_at", "created_by", "updated_at", "updated_by"]
_actor_fields = {created_by = {role = "actor"}, updated_by = {role = "actor"}}

manifest.Package {
    package = {id = _package_id, version = "0.1.0"}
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
            operations = {}
        }
        location = manifest.Model("location", "inv") {
            table = "location"
            owner = _package_id
            default_sort = {field = "number", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            operations = {}
        }
        item = manifest.Model("item", "inv") {
            table = "item"
            owner = _package_id
            default_sort = {field = "number", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            operations = {}
        }
        item_revision = manifest.Model("item_revision", "inv") {
            table = "item_revision"
            owner = _package_id
            default_sort = {field = "revision", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            operations = {}
        }
        inventory = manifest.Model("inventory", "inv") {
            table = "inventory"
            owner = _package_id
            default_sort = {field = "created_at", direction = "ascending"}
            audit_log = {columns = _stamp_columns, retention = "unlimited"}
            fields = _actor_fields
            min_lengths = {id = 1}
            field_text = {id = {label = "Inventory Number"}}
            operations = {}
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
    components = {wamn_inventory = {}}
}
