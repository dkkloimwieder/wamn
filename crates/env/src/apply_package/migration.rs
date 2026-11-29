use anyhow::Context as _;
use sqlx::Connection as _;

pub(super) async fn begin(
    client: &mut sqlx::PgConnection,
) -> anyhow::Result<sqlx::Transaction<'_, sqlx::Postgres>> {
    let mut tx = client.begin().await.context("begin package SQL")?;
    super::bind_apply_package_principal(&mut tx).await?;
    Ok(tx)
}
