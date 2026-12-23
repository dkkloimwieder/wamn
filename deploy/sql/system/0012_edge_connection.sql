INSERT INTO registry.integration_type (code, runtime_type, local_only)
VALUES ('edge', 'host', false);

INSERT INTO registry.integration_type_version
    (integration_type, version, digest, parameter_schema, operations, exports, write_interfaces, published_at)
VALUES ('edge', 1, NULL,
        '{"type":"object","properties":{},"additionalProperties":false}',
        'wamn:connection/http', ARRAY['wamn:connection/http@0.1.0'], '{}', transaction_timestamp());

INSERT INTO registry.integration_type_auth (integration_type, auth_type)
VALUES ('edge', 'none');
