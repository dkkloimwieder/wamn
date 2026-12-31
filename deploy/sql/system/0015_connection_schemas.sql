WITH labels(titles, fields) AS (VALUES (
    '{"http":"HTTP","gcs":"Google Cloud Storage","s3":"S3 object store"}'::jsonb,
    '{
        "primary-authority":{"title":"Server address","description":"Enter the address of the server, for example https://server.example."},
        "tls-verification":{"title":"Certificate check","description":"Choose whether to verify the server certificate."},
        "provider":{"title":"Provider","description":"Choose the storage service that holds the bucket."},
        "container":{"title":"Bucket","description":"Enter the name of the storage bucket."},
        "prefix":{"title":"Path prefix","description":"Enter the path under which to store objects."},
        "cdn_host":{"title":"CDN host","description":"Enter the host name that serves cached objects."},
        "endpoint":{"title":"Endpoint","description":"Enter the address of the S3 service."},
        "region":{"title":"Region","description":"Enter the region that hosts the bucket."},
        "addressing_style":{"title":"Addressing style","description":"Choose whether the bucket name goes in the path or the host name."}
    }'::jsonb
))
UPDATE registry.integration_type_version
SET parameter_schema = parameter_schema || jsonb_build_object(
    'title', titles -> integration_type,
    'properties', (SELECT jsonb_object_agg(key, value || COALESCE(fields -> key, '{}'))
                   FROM jsonb_each(parameter_schema -> 'properties')))
FROM labels
WHERE version = 1 AND titles ? integration_type;

WITH labels(titles, fields) AS (VALUES (
    '{
        "none":"No authentication",
        "http_basic":"User name and password",
        "api_key":"API key",
        "hmac":"HMAC signature",
        "oauth2_client_credentials":"OAuth client credentials",
        "oauth2_client_credentials_jwt":"OAuth client credentials with a signed JWT",
        "oauth2_jwt_bearer":"OAuth JWT bearer",
        "oauth2_authorization_code":"OAuth authorization code",
        "aws_sigv4":"AWS signature version 4",
        "s3":"S3 access key",
        "google_service_account":"Google service account"
    }'::jsonb,
    '{
        "in":{"title":"Key location","description":"Choose whether to send the key in a header or the query string."},
        "name":{"title":"Header or query name","description":"Enter the header or query parameter name for the API key."},
        "algorithm":{"title":"Algorithm","description":"Choose the signing algorithm the server expects."},
        "header":{"title":"Header name","description":"Enter the HTTP header name for the signature."},
        "client_id":{"title":"Client ID","description":"Enter the client ID from your OAuth provider."},
        "token_url":{"title":"Token address","description":"Enter the full URL where the provider issues tokens."},
        "token_authority":{"title":"Token server","description":"Enter the host name and optional port of the token server."},
        "authorize_url":{"title":"Authorization address","description":"Enter the URL where users authorize access."},
        "scopes":{"title":"Scopes","description":"Enter the permissions to request from the provider."},
        "key_id":{"title":"Key ID","description":"Enter the ID of the key used to sign the JWT."},
        "scope_separator":{"title":"Scope separator","description":"Choose how to separate scopes in the request."},
        "issuer":{"title":"Issuer","description":"Enter the identity that issues the JWT."},
        "subject":{"title":"Subject","description":"Enter the identity the JWT represents."},
        "region":{"title":"Region","description":"Enter the AWS region for signing requests."},
        "service":{"title":"Service","description":"Enter the AWS service name for signing requests."}
    }'::jsonb
))
UPDATE registry.auth_type
SET parameter_schema = parameter_schema || jsonb_build_object(
    'title', titles -> code,
    'properties', COALESCE((SELECT jsonb_object_agg(key, value || COALESCE(fields -> key, '{}'))
                            FROM jsonb_each(parameter_schema -> 'properties')), '{}'))
FROM labels
WHERE titles ? code;

-- Each HTTP credential requires every field it declares.
WITH credentials(methods, fields) AS (VALUES
    (ARRAY['http_basic'], '{
        "username":{"type":"string","pattern":"^[^:]*$","title":"User name","description":"Enter a user name without a colon."},
        "password":{"type":"string","writeOnly":true,"title":"Password","minLength":0,"description":"Enter the password for this user. The password can be empty."}
    }'::jsonb),
    (ARRAY['api_key'], '{
        "key":{"type":"string","minLength":1,"writeOnly":true,"title":"API key","description":"If sent in a header, the key must be a valid HTTP header value."}
    }'::jsonb),
    (ARRAY['hmac'], '{
        "secret":{"type":"string","minLength":1,"writeOnly":true,"title":"Signing key","description":"Enter the shared key used to sign requests."}
    }'::jsonb),
    (ARRAY['oauth2_client_credentials','oauth2_authorization_code'], '{
        "client_secret":{"type":"string","minLength":1,"writeOnly":true,"title":"Client secret","description":"Enter the secret issued for this OAuth client."}
    }'::jsonb),
    (ARRAY['oauth2_client_credentials_jwt','oauth2_jwt_bearer'], '{
        "private_key":{"type":"string","minLength":1,"writeOnly":true,"contentMediaType":"application/x-pem-file","title":"Private key","description":"Enter a PEM private key that can sign with the selected algorithm."}
    }'::jsonb),
    (ARRAY['aws_sigv4'], '{
        "access_key_id":{"type":"string","minLength":1,"pattern":"^[ -~]+$","title":"Access key ID","description":"Use printable ASCII characters, including spaces."},
        "secret_access_key":{"type":"string","minLength":1,"writeOnly":true,"title":"Secret access key","description":"Enter the secret that matches the access key ID."}
    }'::jsonb)
)
UPDATE registry.auth_type
SET credential_schema = jsonb_build_object(
    'type', 'object', 'properties', fields, 'additionalProperties', false,
    'required', (SELECT jsonb_agg(key ORDER BY key) FROM jsonb_object_keys(fields) AS f(key)))
FROM credentials
WHERE code = ANY(methods);

WITH labels(fields) AS (VALUES ('{
    "ACCESS_KEY_ID":{"title":"Access key ID","description":"Enter the access key ID for the S3 service."},
    "ACCESS_SECRET_KEY":{"title":"Secret access key","description":"Enter the secret that matches the access key ID.","writeOnly":true},
    "client_email":{"title":"Service account email","description":"Enter the email address of the Google service account."},
    "private_key_id":{"title":"Private key ID","description":"Enter the key ID from the Google key file."},
    "private_key":{"title":"Private key","description":"Enter the RSA signing key in PEM format from the Google key file.","writeOnly":true,"contentMediaType":"application/x-pem-file"}
}'::jsonb))
UPDATE registry.auth_type
SET credential_schema = jsonb_set(credential_schema, '{properties}',
    (SELECT jsonb_object_agg(key, value || COALESCE(fields -> key, '{}'))
     FROM jsonb_each(credential_schema -> 'properties')))
FROM labels
WHERE code IN ('s3', 'google_service_account');

CREATE OR REPLACE FUNCTION registry.configure_integration_type(org_id text, operation text, payload jsonb) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
BEGIN
    IF (COALESCE(pg_has_role(session_user, to_regrole('wamn_control'), 'member'), false)
        OR COALESCE(pg_has_role(session_user, to_regrole('wamn_apply'), 'member'), false))
       AND NOT EXISTS (SELECT FROM pg_roles WHERE rolname = session_user AND rolsuper)
       AND org_id IS DISTINCT FROM registry.login_org() THEN
        RAISE EXCEPTION 'org access refused' USING ERRCODE='42501';
    END IF;
    IF operation <> 'integration_type.list' THEN
        RETURN jsonb_build_object('error','invalid_input','field','operation');
    END IF;
    RETURN jsonb_build_object('integration_types', COALESCE((
        SELECT jsonb_agg(to_jsonb(t) || jsonb_build_object(
            'versions', COALESCE((
                SELECT jsonb_agg(to_jsonb(v) ORDER BY v.version)
                FROM registry.integration_type_version v WHERE v.integration_type=t.code), '[]'::jsonb),
            'auth_types', COALESCE((
                SELECT jsonb_agg(jsonb_build_object(
                    'code', a.code, 'title', a.parameter_schema -> 'title',
                    'parameter_schema', a.parameter_schema, 'credential_schema', a.credential_schema)
                    ORDER BY a.code)
                FROM registry.integration_type_auth i
                JOIN registry.auth_type a ON a.code=i.auth_type
                WHERE i.integration_type=t.code), '[]'::jsonb)) ORDER BY t.code)
        FROM registry.integration_type t), '[]'::jsonb));
END $$;
