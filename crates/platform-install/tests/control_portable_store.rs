//! Access to the system catalog schema.

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn system_catalog_belongs_to_the_owner_and_denies_public_access() -> anyhow::Result<()> {
    use wamn_test_infrastructure::{containers::start_postgres, database, identity};

    let postgres = start_postgres().await?;
    identity::system(&postgres).await;
    let mut observer = database::observer(&postgres, wamn_registry::name::SYSTEM_DATABASE).await?;
    let (owner, public_access): (String, bool) = sqlx::query_as(
        "SELECT pg_get_userbyid(nspowner)::text, EXISTS (
            SELECT FROM aclexplode(COALESCE(nspacl, acldefault('n', nspowner)))
            WHERE grantee = 0
         )
         FROM pg_namespace WHERE oid = 'catalog'::regnamespace",
    )
    .fetch_one(&mut observer)
    .await?;
    assert_eq!(owner, wamn_role::SYSTEM_ROLE);
    assert!(!public_access, "PUBLIC can access the system catalog");
    Ok(())
}
