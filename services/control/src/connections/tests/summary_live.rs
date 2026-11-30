use wamn_postgres::provisioning_transaction::provisioning_transaction;

/// The native connection summaries preserve nullable credential and token metadata.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn native_connection_summary_decodes_query_rows() -> anyhow::Result<()> {
    use crate::connections::{
        administration::{Outcome, configure},
        project::{Administration, SystemFacts},
    };
    use serde_json::json;
    use wamn_test_infrastructure::database;

    let project = database::project().await?;
    let system = database::system().await?;
    let mut project = project.admin().await?;
    let mut system = system.admin().await?;
    let mut transaction = provisioning_transaction(&mut project).await?;
    sqlx::raw_sql(
        "INSERT INTO platform.connection
             (id, name, integration_type, auth_type, target_id, active_generation, service_principal_id)
         VALUES ('00000000-0000-0000-0000-000000000001', 'plain', 'http', 'none', uuidv7(), 1, uuidv7()),
                ('00000000-0000-0000-0000-000000000002', 'authenticated', 'http', 'api_key', uuidv7(), 1, uuidv7());
         INSERT INTO platform.credential (id, connection_id, ref, version)
         VALUES ('00000000-0000-0000-0000-000000000003', '00000000-0000-0000-0000-000000000002', 'fixture-only', '1');
         INSERT INTO platform.connection_generation (connection_id, generation, parameters, credential_id)
         VALUES ('00000000-0000-0000-0000-000000000001', 1, '{}', NULL),
                ('00000000-0000-0000-0000-000000000002', 1, '{}', '00000000-0000-0000-0000-000000000003');
         INSERT INTO platform.oauth_token(connection_id,ciphertext,nonce,wrapped_key,key_id,expires_at,updated_at)
         VALUES ('00000000-0000-0000-0000-000000000002',decode('01','hex'),decode('02','hex'),
                 decode('03','hex'),'fixture','-infinity',now());
         INSERT INTO platform.connection_event
             (connection_id,generation,principal_id,event_type,outcome)
         VALUES ('00000000-0000-0000-0000-000000000002',1,uuidv7(),'token_refresh','failed'),
                ('00000000-0000-0000-0000-000000000002',1,uuidv7(),'token_refresh','succeeded'),
                ('00000000-0000-0000-0000-000000000002',1,uuidv7(),'oauth_callback','refused');",
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;

    let mut facts = SystemFacts::default();
    facts.read_versions(&mut system, None).await?;
    let mut transaction = provisioning_transaction(&mut project).await?;
    let mut administration = Administration::new(&mut transaction);
    let Outcome::List(rows) = configure(
        &mut administration,
        &facts,
        "connection.list",
        &json!({"project":"billing", "env":"dev"}),
    )
    .await?
    else {
        panic!("expected connection list");
    };
    for name in ["plain", "authenticated"] {
        let listed = rows
            .iter()
            .find(|details| details.row.name == name)
            .expect("fixture row");
        let Outcome::Connection(found) = configure(
            &mut administration,
            &facts,
            "connection.get",
            &json!({"project":"billing", "env":"dev", "name":name}),
        )
        .await?
        else {
            panic!("expected a connection");
        };
        assert_eq!(listed.row.id, found.row.id);
        assert!(found.row.active);
        let has_credential = name == "authenticated";
        assert_eq!(found.row.credential_created_at.is_some(), has_credential);
        assert_eq!(found.row.credential_created_by.is_some(), has_credential);
        assert_eq!(
            found.row.refresh_status.as_deref(),
            has_credential.then_some("ok")
        );
        assert_eq!(
            found.row.expires_at.as_deref(),
            has_credential.then_some("-infinity")
        );
    }
    Ok(())
}
