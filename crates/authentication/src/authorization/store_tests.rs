use std::cell::Cell;
use std::collections::BTreeSet;

use crate::authorization::{SessionIdentityError, SessionIdentityErrorType};

use super::*;

fn authorization() -> Authorization {
    let provider = wamn_postgres::StaticCredentialProvider::default();
    Authorization::new(Arc::new(WamnPostgres::with_provider(Arc::new(provider))))
}

fn configure(
    authorization: &Authorization,
    project: &str,
    env: &str,
    grant_cache_seconds: u32,
) -> (ProjectId, ProjectEnvKey) {
    let app = AppConfig {
        org: "org".parse().unwrap(),
        project: project.parse().unwrap(),
        env: env.parse().unwrap(),
        app: "app".parse().unwrap(),
        grant_cache_seconds,
        screen_topics: std::collections::BTreeMap::new(),
        components: Vec::new(),
        connections: Vec::new(),
    };
    let key = wamn_registry::project_env_key(&app.org, &app.project, &app.env);
    authorization.configure_app(&app).unwrap();
    (app.project, key)
}

fn active_grants(role: &str) -> PrincipalGrants {
    PrincipalGrants {
        present: true,
        active: true,
        user: true,
        roles: [(role.to_owned(), BTreeSet::new())].into(),
    }
}

#[tokio::test]
async fn concurrent_first_grant_reads_are_shared() {
    let authorization = authorization();
    let (project, key) = configure(&authorization, "project-a", "dev", 60);
    for grants in [active_grants("reader"), PrincipalGrants::default()] {
        let principal = uuid::Uuid::new_v4().into();
        let reads = Cell::new(0);
        let call = || {
            authorization.principal_grants_from(&project, &key, &principal, async {
                reads.set(reads.get() + 1);
                tokio::task::yield_now().await;
                Ok(grants.clone())
            })
        };

        let (first, second) = tokio::join!(biased; call(), call());
        assert_eq!(reads.get(), 1);
        for result in [first, second] {
            assert!(
                *result.unwrap() == grants,
                "the caller gets the supplied grants"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_after_the_pending_deadline_reads_fresh_grants() {
    let authorization = authorization();
    let (project, key) = configure(&authorization, "project-a", "dev", 1);
    let principal = uuid::Uuid::new_v4().into();
    let lifetime = authorization.lifetime(&project, &key).unwrap();
    let first = authorization.principal_grants_from(&project, &key, &principal, async {
        tokio::time::sleep(lifetime + Duration::from_millis(1)).await;
        Ok(active_grants("reader"))
    });
    let later = async {
        tokio::time::advance(lifetime).await;
        authorization
            .principal_grants_from(&project, &key, &principal, async {
                Ok(active_grants("writer"))
            })
            .await
    };

    let (first, later) = tokio::join!(biased; first, later);
    assert!(first.unwrap().roles.contains_key("reader"));
    assert!(later.unwrap().roles.contains_key("writer"));
    let cached = authorization
        .principal_grants_from(&project, &key, &principal, async {
            panic!("unexpected read")
        })
        .await
        .unwrap();
    assert!(cached.roles.contains_key("writer"));
}

#[tokio::test]
async fn grant_query_failures_keep_their_classification() {
    let authorization = authorization();
    for lifetime in [0, 60] {
        let (project, key) = configure(&authorization, "project-a", "dev", lifetime);
        let principal = uuid::Uuid::new_v4().into();
        let reads = Cell::new(0);
        let call = || {
            authorization.principal_grants_from(&project, &key, &principal, async {
                reads.set(reads.get() + 1);
                tokio::task::yield_now().await;
                Err(PlatformGrantReadError::Query(SessionIdentityError {
                    type_: SessionIdentityErrorType::Infrastructure,
                    context: "read the principal grants",
                    source: Arc::new(sqlx::Error::PoolClosed.into()),
                }))
            })
        };

        let (first, second) = tokio::join!(biased; call(), call());
        assert_eq!(reads.get(), 1 + usize::from(lifetime == 0));
        for result in [first, second] {
            let error = result.expect_err("the grant read failed");
            let error = error
                .downcast_ref::<SessionIdentityError>()
                .expect("grant query errors retain their type");
            assert!(matches!(
                error.type_,
                SessionIdentityErrorType::Infrastructure
            ));
            assert!(matches!(
                error.source.downcast_ref::<sqlx::Error>(),
                Some(sqlx::Error::PoolClosed)
            ));
        }
    }
}

#[tokio::test]
async fn principal_grants_retry_missing_and_inactive_reads() {
    let authorization = authorization();
    let (project, key) = configure(&authorization, "project-a", "dev", 60);
    let principal = uuid::Uuid::new_v4().into();
    let mut results = [
        Ok(PrincipalGrants::default()),
        Ok(PrincipalGrants {
            present: true,
            ..Default::default()
        }),
        Ok(active_grants("reader")),
    ]
    .into_iter();
    let mut call = async || {
        authorization
            .principal_grants_from(&project, &key, &principal, async {
                results.next().expect("the next read result")
            })
            .await
    };

    assert!(!call().await.unwrap().present);
    let inactive = call().await.unwrap();
    assert!(inactive.present && !inactive.active);
    assert!(call().await.unwrap().roles.contains_key("reader"));
}

#[tokio::test]
async fn principal_grants_are_separate_by_principal_project_and_environment() {
    let authorization = authorization();
    let (project, key) = configure(&authorization, "project-a", "dev", 60);
    let (other_project, other_key) = configure(&authorization, "project-b", "dev", 60);
    let (_, other_env) = configure(&authorization, "project-a", "test", 60);
    let principal = uuid::Uuid::new_v4().into();
    let other_principal = uuid::Uuid::new_v4().into();
    let reads = [
        (&project, &key, &principal, "reader"),
        (&project, &key, &other_principal, "writer"),
        (&other_project, &other_key, &principal, "editor"),
        (&project, &other_env, &principal, "reviewer"),
    ];
    for (project, key, principal, role) in reads {
        let grants = authorization
            .principal_grants_from(project, key, principal, async { Ok(active_grants(role)) })
            .await
            .unwrap();
        assert!(grants.roles.contains_key(role));
    }
    for (project, key, principal, role) in reads {
        let grants = authorization
            .principal_grants_from(project, key, principal, async { panic!("unexpected read") })
            .await
            .unwrap();
        assert!(grants.roles.contains_key(role));
    }
}
