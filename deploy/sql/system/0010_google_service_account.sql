INSERT INTO registry.auth_type (code, credential_schema, parameter_schema) VALUES
    ('google_service_account',
     '{"type":"object","properties":{"client_email":{"type":"string","minLength":1},"private_key_id":{"type":"string","minLength":1},"private_key":{"type":"string","minLength":1}},"required":["client_email","private_key_id","private_key"],"additionalProperties":false}',
     '{"type":"object","properties":{},"additionalProperties":false}');

UPDATE registry.integration_type_auth SET auth_type = 'none'
WHERE integration_type = 'gcs' AND auth_type = 'custom';

DELETE FROM registry.auth_type WHERE code = 'custom';

INSERT INTO registry.integration_type_auth (integration_type, auth_type) VALUES
    ('gcs', 'google_service_account');
