//! Connection parameter validation with the system bootstrap's auth schemas.

use crate::connections::administration::validate_connection_parameters;
use anyhow::Context as _;
use serde_json::{Value, json};
use wamn_connection::administration::validates;
use wamn_test_infrastructure::{containers::start_postgres, identity};

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn seeded_auth_schemas_refuse_undeclared_parameters() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let url = identity::system(&postgres).await;
    let mut system = wamn_postgres::connect(url.as_str()).await?;
    let auth_types: Vec<(String, Value)> =
        sqlx::query_as("SELECT code, parameter_schema FROM registry.auth_type ORDER BY code")
            .fetch_all(&mut system)
            .await?;
    assert!(!auth_types.is_empty(), "bootstrap must seed auth types");

    let integration_schemas = [json!({})];
    for (auth_type, schema) in auth_types {
        let properties = schema["properties"]
            .as_object()
            .with_context(|| format!("{auth_type} must declare its auth properties"))?;
        let mut parameters = json!({"auth": {}});
        for (key, property) in properties {
            parameters["auth"][key] = if let Some(example) = property["enum"].get(0) {
                example.clone()
            } else {
                match property["type"].as_str() {
                    Some("string") => json!("example"),
                    Some("array") => json!(["example"]),
                    _ => anyhow::bail!("no sample for {auth_type}.{key}"),
                }
            };
        }
        validate_connection_parameters(&parameters, None, &integration_schemas, &schema)
            .with_context(|| format!("{auth_type} must accept its declared auth parameters"))?;

        let unknown_key = "undeclared";
        assert!(!properties.contains_key(unknown_key), "{auth_type}");
        parameters["auth"][unknown_key] = json!("example");
        let error =
            validate_connection_parameters(&parameters, None, &integration_schemas, &schema)
                .expect_err(&format!(
                    "{auth_type} accepted an undeclared auth parameter"
                ));
        assert_eq!(
            (error.code, error.field),
            ("invalid_input", "parameters.auth"),
            "{auth_type}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn gcs_checks_the_seeded_credential_schema_and_signing_key() -> anyhow::Result<()> {
    use crate::connections::administration::validate_credential;

    let postgres = start_postgres().await?;
    let url = identity::system(&postgres).await;
    let mut system = wamn_postgres::connect(url.as_str()).await?;
    let schema: Value = sqlx::query_scalar(
        "SELECT credential_schema FROM registry.auth_type a
         JOIN registry.integration_type_auth i ON i.auth_type = a.code
         WHERE i.integration_type = 'gcs' AND a.code = 'google_service_account'",
    )
    .fetch_one(&mut system)
    .await?;
    let key = rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)?
        .serialize_pem();
    let mut account =
        json!({"client_email":"service@example.org","private_key_id":"id","private_key":key});
    let validate = |auth: &str, credential: Option<&str>| {
        validate_credential(credential, None, ("gcs", auth), &json!({}), Some(&schema))
    };
    let auth = "google_service_account";
    let valid = account.to_string();
    validate(auth, Some(&valid))?;
    let refused = |result: Result<(), _>| {
        let error: wamn_connection::administration::ConnectionError = result.unwrap_err();
        assert_eq!((error.code, error.field), ("invalid_input", "credential"));
    };
    refused(validate(auth, None));
    refused(validate("none", Some(&valid)));
    account["extra"] = true.into();
    refused(validate(auth, Some(&account.to_string())));
    account.as_object_mut().unwrap().remove("extra");
    account["private_key"] = "invalid".into();
    refused(validate(auth, Some(&account.to_string())));
    Ok(())
}

fn http_sample(code: &str) -> anyhow::Result<(Value, Value)> {
    let token_url = "https://example.org/token";
    Ok(match code {
        "http_basic" => (json!({}), json!({"username":"","password":""})),
        "api_key" => (
            json!({"in":"header","name":"x-api-key"}),
            json!({"key":"sample"}),
        ),
        "hmac" => (
            json!({"algorithm":"sha256","header":"x-signature"}),
            json!({"secret":"sample"}),
        ),
        "aws_sigv4" => (
            json!({"region":"us-east-1","service":"s3"}),
            json!({"access_key_id":"example id","secret_access_key":"sample"}),
        ),
        "oauth2_client_credentials" | "oauth2_authorization_code" => {
            let mut parameters = json!({"client_id":"app","token_url":token_url,"scopes":[]});
            if code == "oauth2_authorization_code" {
                parameters["authorize_url"] = json!("https://example.org/authorize");
            }
            (parameters, json!({"client_secret":"sample"}))
        }
        "oauth2_client_credentials_jwt" | "oauth2_jwt_bearer" => {
            let mut parameters = json!({"token_url":token_url,"key_id":"id","algorithm":"ES256"});
            let id = if code == "oauth2_jwt_bearer" {
                "issuer"
            } else {
                "client_id"
            };
            parameters[id] = json!("app");
            let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?.serialize_pem();
            (parameters, json!({"private_key":key}))
        }
        _ => anyhow::bail!("no HTTP credential sample for {code}"),
    })
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn http_credential_schemas_match_the_parsers() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let url = identity::system(&postgres).await;
    let mut system = wamn_postgres::connect(url.as_str()).await?;
    let methods: Vec<(String, Option<Value>)> = sqlx::query_as(
        "SELECT a.code, a.credential_schema FROM registry.integration_type_auth i
         JOIN registry.auth_type a ON a.code = i.auth_type WHERE i.integration_type = 'http'",
    )
    .fetch_all(&mut system)
    .await?;
    assert!(!methods.is_empty());
    for (code, schema) in methods {
        if code == "none" {
            assert!(schema.is_none());
            wamn_http::validate_credential(&code, None, None)?;
            assert!(wamn_http::validate_credential(&code, None, Some("{}")).is_err());
            continue;
        }
        let schema = schema.with_context(|| format!("missing credential schema for {code}"))?;
        let (parameters, mut sample) = http_sample(&code)?;
        let parse = |value: &Value| {
            wamn_http::validate_credential(&code, Some(&parameters), Some(&value.to_string()))
        };
        assert!(validates(&sample, &schema), "{code}");
        parse(&sample)?;
        let refused = |value: &Value| {
            assert!(!validates(value, &schema), "{code}");
            assert!(
                matches!(
                    parse(value),
                    Err(wamn_http::CredentialValidationError::Credential)
                ),
                "{code}"
            );
        };
        for (field, property) in schema["properties"]
            .as_object()
            .context("missing properties")?
        {
            let original = sample
                .as_object_mut()
                .unwrap()
                .remove(field)
                .context("missing sample field")?;
            refused(&sample);
            if !original.as_str().unwrap().is_empty() {
                sample[field] = json!("");
                refused(&sample);
            }
            if let Some(invalid) = match field.as_str() {
                "username" => Some("a:b"),
                "access_key_id" => Some("a\nb"),
                _ => None,
            } {
                let pattern =
                    regex::Regex::new(property["pattern"].as_str().context("missing pattern")?)?;
                assert!(pattern.is_match(original.as_str().unwrap()));
                assert!(!pattern.is_match(invalid));
                sample[field] = json!(invalid);
                assert!(parse(&sample).is_err(), "{code}");
            }
            sample[field] = original;
        }
        sample["undeclared"] = json!("extra");
        refused(&sample);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn integration_type_list_preserves_registry_schemas() -> anyhow::Result<()> {
    use crate::connections::project::configure_integration_type;
    use wamn_routes::HostOperation;

    let postgres = start_postgres().await?;
    let url = identity::system(&postgres).await;
    let mut system = wamn_postgres::connect(url.as_str()).await?;
    let result = configure_integration_type(
        &mut system,
        &"acme".parse()?,
        HostOperation::IntegrationTypeList.name(),
        &json!({}),
    )
    .await?;
    let find = |code: &str| {
        result
            .integration_types
            .iter()
            .find(|item| item.code == code)
            .context("missing integration type")
    };
    let http = find("http")?;
    let auth = |code: &str| {
        http.auth_types
            .iter()
            .find(|item| item.code == code)
            .context("missing authentication type")
    };
    let api = auth("api_key")?;
    assert_eq!(api.title, "API key");
    let (parameters, credential): (Value, Value) = sqlx::query_as(
        "SELECT parameter_schema, credential_schema FROM registry.auth_type WHERE code = 'api_key'",
    )
    .fetch_one(&mut system)
    .await?;
    let wire = serde_json::to_value(api)?;
    assert_eq!(wire["parameter_schema"], parameters);
    assert_eq!(wire["credential_schema"], credential);
    assert_eq!(
        serde_json::to_value(auth("none")?)?.get("credential_schema"),
        Some(&Value::Null)
    );
    let s3 = find("s3")?
        .auth_types
        .iter()
        .find(|item| item.code == "s3")
        .context("missing S3 authentication")?;
    assert!(validates(
        &json!({"ACCESS_KEY_ID":"example","ACCESS_SECRET_KEY":"sample"}),
        s3.credential_schema.as_ref().context("missing S3 schema")?,
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn external_system_list_returns_the_stored_id_and_name() -> anyhow::Result<()> {
    use crate::connections::{
        administration::{Outcome, configure},
        project::{Administration, SystemFacts},
    };
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_routes::HostOperation;

    let project = wamn_test_infrastructure::database::project().await?;
    let mut client = project.admin().await?;
    let mut transaction = provisioning_transaction(&mut client).await?;
    let id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.external_system(name) VALUES ('source') RETURNING id",
    )
    .fetch_one(&mut *transaction)
    .await?;
    let Outcome::ExternalSystems(result) = configure(
        &mut Administration::new(&mut transaction),
        &SystemFacts::default(),
        HostOperation::ExternalSystemList,
        None,
        None,
    )
    .await?
    else {
        anyhow::bail!("expected external systems");
    };
    let source = result
        .external_systems
        .iter()
        .find(|item| item.name == "source")
        .context("missing external system")?;
    assert_eq!(source.id, id.to_string());
    Ok(())
}
