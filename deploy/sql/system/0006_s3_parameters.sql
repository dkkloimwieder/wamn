UPDATE registry.integration_type_version
SET parameter_schema = jsonb_set(parameter_schema, '{properties}',
    (parameter_schema -> 'properties') || '{
        "region": {"type":"string","minLength":1},
        "addressing_style": {"type":"string","enum":["path","virtual-hosted"]}
    }'::jsonb)
WHERE integration_type = 's3' AND version = 1;
