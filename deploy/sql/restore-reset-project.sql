BEGIN;
SELECT set_config('wamn.principal_id', wamn_authority.platform_principal('wamn:provisioning')::text, true),
       set_config('wamn.operation', 'admin:restore', true);
DELETE FROM platform.user_authority_version;
UPDATE platform.env SET version = DEFAULT;
COMMIT;
