//! Check how the S3 client reports a refused delete.

use std::net::Ipv4Addr;
use std::time::Duration;

use serde_json::json;
use wamn_storage::{
    client::s3,
    store::{ObjectErrorType, ObjectPath},
};
use wamn_test_infrastructure::containers::{create_object_store_account, start_object_store};

#[tokio::test]
#[ignore = "requires: docker"]
async fn refused_delete_reports_access_denied() -> anyhow::Result<()> {
    let bucket = "test-files";
    let (rustfs, endpoint, admin) = start_object_store(bucket).await?;
    let endpoint = endpoint.into();
    let client = |credential: &str| {
        s3(
            &endpoint,
            bucket,
            credential,
            Duration::from_secs(10),
            |ip| ip == Ipv4Addr::LOCALHOST,
        )
    };
    let path = ObjectPath::new("private/file")?;
    client(&admin)?.store.put(&path, b"data".to_vec()).await?;
    let grants = json!([{
        "Effect":"Allow", "Action":["s3:GetObject"],
        "Resource":[format!("arn:aws:s3:::{bucket}/public/*")]
    }]);
    let (access, secret) = create_object_store_account(&rustfs, "reader", grants).await?;
    let credential = json!({"ACCESS_KEY_ID":access,"ACCESS_SECRET_KEY":secret});
    let error = client(&credential.to_string())?
        .store
        .delete(&path)
        .await
        .unwrap_err();
    assert_eq!(error.type_(), ObjectErrorType::AccessDenied);
    Ok(())
}
