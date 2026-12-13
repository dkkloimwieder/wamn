//! Exercise the shared storage client against the platform's RustFS image.

use std::net::Ipv4Addr;
use std::time::Duration;

use hyper::{Method, Request, StatusCode};
use tokio::time::Instant;
use wamn_storage::{client::s3, store::ObjectPath};
use wamn_test_infrastructure::containers::start_object_store;

#[tokio::test]
#[ignore = "requires: docker"]
async fn rustfs_round_trips_objects_and_serves_a_presigned_get() -> anyhow::Result<()> {
    let bucket = "wamn-files";
    let (_container, endpoint, credential) = start_object_store(bucket).await?;
    let timeout = Duration::from_secs(10);
    let client = s3(&endpoint.into(), bucket, &credential, timeout, |address| {
        address == Ipv4Addr::LOCALHOST
    })?;

    let path = ObjectPath::new("files/plain.txt")?;
    let contents = b"plain object";
    client.store.put(&path, contents.to_vec()).await?;
    assert_eq!(
        client.store.get(&path).await?.bytes().await?,
        contents.as_slice()
    );

    let multipart = ObjectPath::new("files/multipart.bin")?;
    // S3 requires at least 5 MiB for each part before the last part.
    let mut parts = vec![b'a'; 5 * 1024 * 1024];
    let mut upload = client
        .store
        .start_upload(&multipart, "private", Instant::now() + timeout)
        .await?;
    upload.write(&parts).await?;
    upload.write(b"last part").await?;
    upload.finish().await?;
    parts.extend_from_slice(b"last part");
    let downloaded = client.store.get(&multipart).await?.bytes().await?;
    assert!(
        downloaded.as_ref() == parts.as_slice(),
        "multipart GET must return both parts"
    );

    let signed = client.signer.signed_get(&path, timeout).await?;
    let request = Request::builder()
        .method(Method::GET)
        .uri(signed)
        .body(bytes::Bytes::new())?;
    let response = wamn_http_client::HttpClient::builder(timeout)
        .build()?
        .send(request, timeout, 4096)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.body().as_ref(), contents);

    for path in [&path, &multipart] {
        client.store.delete(path).await?;
        assert!(
            client
                .store
                .get(path)
                .await
                .expect_err("deleted object must be absent")
                .is_not_found()
        );
    }
    Ok(())
}
