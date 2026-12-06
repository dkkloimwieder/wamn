import manifest

_package_id = "wamn_issue_tracker"
_created = ["created_at", "created_by"]
_stamps = _created + ["updated_at", "updated_by"]
_actors = {created_by = {role = "actor"}, updated_by = {role = "actor"}}
_lookup_sort = {field = "sort_order", direction = "ascending"}
_created_sort = {field = "created_at", direction = "ascending"}
_lookup_query = {result = "page", sort = {fields = ["sort_order", "name"], directions = ["ascending"]}}
_command_input = {request_id = "request_id", key = "idempotency_key", envelope = {minimum = 1, maximum = 1}}

manifest.Package {
    package = {id = _package_id, version = "0.1.0"}
    sequences = {issue = {pattern = "ISS{seq:n,width=6}"}}
    models = {
        issue_type = manifest.Model("issue_type", "tracker") {
            table = "issue_type"
            owner = _package_id
            default_sort = _lookup_sort
            audit_log = {columns = [], retention = "none"}
            operations: {get: {result = "one"}, query: _lookup_query}
        }
        issue_status = manifest.Model("issue_status", "tracker") {
            table = "issue_status"
            owner = _package_id
            default_sort = _lookup_sort
            audit_log = {columns = [], retention = "none"}
            operations: {get: {result = "one"}, query: _lookup_query}
        }
        issue_priority = manifest.Model("issue_priority", "tracker") {
            table = "issue_priority"
            owner = _package_id
            default_sort = _lookup_sort
            audit_log = {columns = [], retention = "none"}
            operations: {get: {result = "one"}, query: _lookup_query}
        }
        issue = manifest.Model("issue", "tracker") {
            table = "issue"
            owner = _package_id
            default_sort = _created_sort
            audit_log = {columns = _stamps, retention = "unlimited"}
            fields = _actors
            min_lengths = {title = 1}
            operations: {get: {result = "one", revision_field = "row_version"}}
        }
        document = manifest.Model("document", "tracker") {
            table = "document"
            owner = _package_id
            default_sort = {field = "title", direction = "ascending"}
            audit_log = {columns = _stamps, retention = "unlimited"}
            fields = _actors
            min_lengths = {title = 1}
            operations: {
                get: {result = "one"}
                query: {
                    result = "page"
                    changes = False
                    search = {fields = ["title"]}
                    filters = [{field = "archived"}]
                    sort = {fields = ["title", "updated_at"], directions = ["ascending", "descending"]}
                }
                create: {writable_fields = ["title", "body"], result = "one"}
                update: {writable_fields = ["title", "body", "archived"], revision_field = "row_version", result = "one"}
            }
        }
        issue_comment = manifest.Model("issue_comment", "tracker") {
            table = "issue_comment"
            owner = _package_id
            default_sort = _created_sort
            audit_log = {columns = _stamps, retention = "unlimited"}
            fields = _actors
            min_lengths = {body = 1}
            operations: {
                get: {result = "one"}
                query: {result = "page", changes = False, filters = [{field = "issue_id"}]}
                create: {writable_fields = ["issue_id", "body"], result = "one"}
                update: {writable_fields = ["body"], revision_field = "row_version", result = "one"}
            }
        }
        issue_position = manifest.Model("issue_position", "tracker") {
            table = "issue_position"
            owner = _package_id
            default_sort = {field = "position", direction = "ascending"}
            audit_log = {columns = [], retention = "none"}
            operations = {}
        }
        issue_dependency = manifest.Model("issue_dependency", "tracker") {
            table = "issue_dependency"
            owner = _package_id
            default_sort = _created_sort
            audit_log = {columns = _created, retention = "unlimited"}
            delete_mode = "hard"
            operations = {}
        }
        issue_document = manifest.Model("issue_document", "tracker") {
            table = "issue_document"
            owner = _package_id
            default_sort = _created_sort
            audit_log = {columns = _created, retention = "unlimited"}
            delete_mode = "hard"
            operations = {}
        }
        issue_file = manifest.Model("issue_file", "tracker") {
            table = "issue_file"
            owner = _package_id
            default_sort = _created_sort
            audit_log = {columns = _created, retention = "unlimited"}
            delete_mode = "hard"
            operations = {}
        }
    }
    custom_operations = {
        "issue.open" = manifest.Command("issue.open") {
            idempotent_by = "claim"
            input: _command_input | {
                labels = {
                    type_id = {references = {model = "issue_type"}}
                    priority_id = {references = {model = "issue_priority"}}
                    parent_id = {references = {model = "issue"}}
                }
            }
            statements = {
                lock_graph = {fetch = "one", binds = []}
                insert_issue = {
                    fetch = "one"
                    binds = ["number", "title", "type_id", "description", "acceptance_criteria", "priority_id",
                             "assignee_id", "parent_id", "app", "scheduled_start_at", "scheduled_end_at",
                             "actual_start_at", "actual_end_at"]
                }
            }
        }
        "issue.edit" = manifest.Command("issue.edit") {
            idempotent_by = "claim"
            input: _command_input | {
                revision_guards = {expected_row_version = "id"}
                labels = {
                    id = {references = {model = "issue"}}
                    type_id = {references = {model = "issue_type"}}
                    priority_id = {references = {model = "issue_priority"}}
                    parent_id = {references = {model = "issue"}}
                }
            }
            statements = {
                edit_issue = {
                    fetch = "one"
                    binds = ["id", "expected_row_version", "title", "type_id", "priority_id",
                             "description", "acceptance_criteria", "set_assignee", "assignee_id",
                             "set_parent", "parent_id", "set_app", "app", "set_scheduled_start",
                             "scheduled_start_at", "set_scheduled_end", "scheduled_end_at",
                             "set_actual_start", "actual_start_at", "set_actual_end", "actual_end_at"]
                }
            }
        }
        "issue.status_change" = manifest.Command("issue.status_change") {
            idempotent_by = "claim"
            input: _command_input | {
                revision_guards = {expected_row_version = "id"}
                labels = {
                    id = {references = {model = "issue"}}
                    status_id = {references = {model = "issue_status"}}
                }
            }
            statements = {change_status = {fetch = "one", binds = ["id", "expected_row_version", "status_id"]}}
        }
        "issue.ancestors" = manifest.Projection("issue.ancestors") {
            lists = {key_field = "id"}
            statements = {ancestors = {fetch = "bounded_list", binds = ["id"]}}
        }
    }
    components = {wamn_issue_tracker = {}}
    routes = {
        operations = {
            "issue.open" = {id = "issue-open-http", path = "/issue/open"}
            "issue.edit" = {id = "issue-edit-http", path = "/issue/edit"}
            "issue.status_change" = {id = "issue-status-change-http", path = "/issue/status-change"}
            "issue.ancestors" = {id = "issue-ancestors-http", path = "/issue/ancestors"}
        }
    }
}
