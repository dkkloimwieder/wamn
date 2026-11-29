use std::sync::Arc;

use anyhow::Context as _;
use object_store::ObjectStore;
use uuid::Uuid;
use wamn_connection::connection_credentials::ConnectionCredentials;
use wamn_connection::connection_facts::ConnectionFacts;
use wamn_identity_protocol::{AuthorityClass, workload_role::WorkloadRoleFamily};
use wamn_postgres::{ClassCredentials, ProjectConfig, StaticCredentialProvider, WamnPostgres};
use wamn_registry::Triple;
use wamn_storage::store::Objects;
use wamn_test_infrastructure::database::{self, Project};

use super::{BoundContainer, ConnectionAuthority};

pub(crate) struct ActiveConnection {
    facts: Arc<ConnectionFacts>,
    id: Uuid,
    generation: i64,
    // ConnectionFacts holds a weak reference to the pool owner.
    _pools: Arc<WamnPostgres>,
    _database: Project,
}

impl ActiveConnection {
    pub(crate) async fn start() -> anyhow::Result<Self> {
        let database = database::project().await?;
        let mut admin = database.admin().await?;
        let mut transaction =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
        let id: Uuid = sqlx::query_scalar(
            "WITH connection AS (
                INSERT INTO platform.connection
                    (name, integration_type, auth_type, target_id, active_generation, service_principal_id)
                VALUES ('files', 'gcs', 'none', uuidv7(), 1, uuidv7())
                RETURNING id, active_generation
            )
            INSERT INTO platform.connection_generation (connection_id, generation, parameters)
            SELECT id, active_generation, '{\"provider\":\"gcs\",\"container\":\"wamn-test\",\"prefix\":\"files\"}'::jsonb
            FROM connection
            RETURNING connection_id",
        )
        .fetch_one(&mut *transaction)
        .await?;
        transaction.commit().await?;
        drop(admin);

        let target = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
        let login = database.login_url(WorkloadRoleFamily::Platform.login_name())?;
        let mut provider = StaticCredentialProvider::default();
        provider.insert(
            target.project.clone(),
            ProjectConfig {
                credentials: ClassCredentials::default()
                    .with_class(AuthorityClass::Platform, login),
                guest_pool_max_size: 1,
                platform_pool_max_size: 2,
                wait_timeout_ms: 2000,
                statement_timeout_ms: 5000,
            },
        );
        let pools = Arc::new(WamnPostgres::with_provider(Arc::new(provider)));
        let facts = Arc::new(ConnectionFacts::new(
            Arc::new(ConnectionCredentials::for_org(&target.org, None)),
            &pools,
            &wamn_registry::name::project_env_key(&target.org, &target.project, &target.env),
            &target.project,
            &target.env,
        ));
        let generation = facts
            .answer(&id)
            .await?
            .context("active test connection is missing")?
            .fact
            .active_generation;
        Ok(Self {
            facts,
            id,
            generation,
            _pools: pools,
            _database: database,
        })
    }

    pub(crate) fn bind(
        &self,
        store: Arc<dyn ObjectStore>,
        container: &str,
        prefix: &str,
    ) -> BoundContainer {
        BoundContainer::new(
            Objects::new(store),
            container,
            prefix,
            ConnectionAuthority::Live {
                facts: Arc::clone(&self.facts),
                id: self.id,
                generation: self.generation,
            },
        )
    }
}
