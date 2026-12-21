INSERT INTO registry.auth_type (code, credential_schema, parameter_schema) VALUES
    ('oauth2_jwt_bearer', NULL,
     '{"type":"object","properties":{"issuer":{"type":"string"},"token_url":{"type":"string"},"token_authority":{"type":"string","minLength":1},"scopes":{"type":"array","items":{"type":"string"}},"subject":{"type":"string"},"key_id":{"type":"string"},"algorithm":{"type":"string","enum":["PS256","ES256","RS256"]},"scope_separator":{"type":"string","enum":[" ",","],"default":" "}},"required":["issuer","token_url","key_id","algorithm"],"additionalProperties":false}');

INSERT INTO registry.integration_type_auth (integration_type, auth_type) VALUES
    ('http', 'oauth2_jwt_bearer');
