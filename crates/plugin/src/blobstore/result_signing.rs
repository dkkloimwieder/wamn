//! Sign operation results with the file routes of the bound workload.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use serde_json::value::RawValue;
use uuid::Uuid;
use wamn_app::app_config::AppConfig;
use wamn_app::result_signing::{ResultSigning, ResultSigningError};
use wamn_connection::invocation::ReleaseContext;
use wamn_package::{SignedFileField, SignedFileReads, SignedFileResultClass};

use crate::OperationHost;

use super::file_route::{FileError, FileRoutes};

// Limit catalog and storage requests even when every file is different.
const MAX_SIGNED_FILES: usize = 256;

pub(crate) type SignedUrls = HashMap<(Uuid, Duration), String>;

pub(crate) struct WorkloadFiles {
    app: Arc<AppConfig>,
    routes: tokio::sync::OnceCell<Arc<FileRoutes>>,
}

impl OperationHost {
    /// Bind file routes to the resolved ingress component's application.
    pub fn register_file_routes(&self, workload: &str, app: Arc<AppConfig>) {
        self.file_workloads
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                workload.to_owned(),
                Arc::new(WorkloadFiles {
                    app,
                    routes: tokio::sync::OnceCell::new(),
                }),
            );
    }

    /// Release the file routes of a workload.
    pub fn unregister_file_routes(&self, workload: &str) {
        self.file_workloads
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(workload);
    }

    /// Get the file routes for a bound workload.
    pub async fn file_routes(&self, workload: &str) -> anyhow::Result<Arc<FileRoutes>> {
        let state = self
            .file_workloads
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(workload)
            .map(Arc::clone)
            .context("application file routes are unbound")?;
        state
            .routes
            .get_or_try_init(|| async {
                let app = &state.app;
                let facts = Arc::clone(&self.authorization).facts(Arc::clone(app))?;
                let context = Arc::new(ReleaseContext::new(Arc::clone(app), facts)?);
                Ok(Arc::new(FileRoutes::new(
                    context,
                    Arc::clone(&self.store),
                    Arc::clone(&self.file_storage),
                )))
            })
            .await
            .map(Arc::clone)
    }

    pub(crate) async fn sign_result(
        &self,
        request: ResultSigning<'_>,
        urls: &mut SignedUrls,
    ) -> Result<String, ResultSigningError> {
        let deadline = tokio::time::Instant::from_std(request.deadline);
        let result = async {
            let caller = request
                .caller
                .filter(|caller| caller.permits(request.operation.as_str()))
                .context("signed result has no operation authority")?;
            let routes = self.file_routes(request.workload).await?;
            sign_files(
                request.payload,
                request.reads,
                request.response_bytes,
                urls,
                |id, lifetime| routes.signed_url(caller, id, lifetime, deadline),
            )
            .await
        };
        let outcome = tokio::time::timeout_at(deadline, result)
            .await
            .map_err(anyhow::Error::from)
            .and_then(std::convert::identity);
        match outcome {
            Ok(payload) => Ok(payload),
            Err(error) => {
                tracing::warn!(%error, operation = %request.operation, "file result signing failed");
                Err(error.downcast().unwrap_or_else(|_| ResultSigningError {
                    code: Some("result_signing_failed".into()),
                    message: "file result signing failed".into(),
                }))
            }
        }
    }
}

async fn sign_files<F: Future<Output = Result<String, FileError>>>(
    payload: String,
    reads: &SignedFileReads,
    limit: usize,
    urls: &mut SignedUrls,
    mut sign: impl FnMut(Uuid, Duration) -> F,
) -> anyhow::Result<String> {
    let mut response_bytes = payload.len();
    if response_bytes > limit {
        return Err(wamn_engine::operation::logged::response_too_large().into());
    }
    let answers: Vec<&RawValue> =
        serde_json::from_str(&payload).context("decode operation result for file signing")?;
    let mut replacements = BTreeMap::new();
    for field in &reads.fields {
        let lifetime = Duration::from_secs(field.read.lifetime_seconds()?);
        for file in file_fields(&answers, reads.class, field)? {
            let file = file.get();
            let start = file.as_ptr().addr() - payload.as_ptr().addr();
            anyhow::ensure!(
                !replacements.contains_key(&start),
                "signed result field is repeated"
            );
            let id = serde_json::from_str::<Cow<'_, str>>(file)
                .context("signed result field is not a file UUID")?
                .parse()?;
            response_bytes -= file.len();
            let remaining = limit - response_bytes;
            let key = (id, lifetime);
            let count = urls.len();
            let url = match urls.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    anyhow::ensure!(count < MAX_SIGNED_FILES, "too many distinct files to sign");
                    let url = sign(id, lifetime).await?;
                    entry.insert(wamn_engine::operation::logged::encode_result(
                        &url, remaining,
                    )?)
                }
            };
            if url.len() > remaining {
                return Err(wamn_engine::operation::logged::response_too_large().into());
            }
            response_bytes += url.len();
            replacements.insert(start, (start + file.len(), key));
        }
    }
    if replacements.is_empty() {
        return Ok(payload);
    }
    let mut signed = String::with_capacity(response_bytes);
    let mut previous = 0;
    for (start, (end, key)) in replacements {
        signed.push_str(&payload[previous..start]);
        signed.push_str(&urls[&key]);
        previous = end;
    }
    signed.push_str(&payload[previous..]);
    Ok(signed)
}

fn file_fields<'a>(
    answers: &[&'a RawValue],
    class: SignedFileResultClass,
    field: &SignedFileField,
) -> anyhow::Result<Vec<&'a RawValue>> {
    let mut files = Vec::new();
    for answer in answers {
        let answer: HashMap<String, &RawValue> =
            serde_json::from_str(answer.get()).context("operation result is not an object")?;
        if let Some(error) = answer.get("error") {
            anyhow::ensure!(
                error.get().starts_with('{') && !answer.contains_key("value"),
                "operation result mixes a value with a refusal"
            );
            continue;
        }
        let value = *answer
            .get("value")
            .context("operation outcome has no value")?;
        match class {
            SignedFileResultClass::One => {
                file_field(value, &field.path, field.nullable, &mut files)?;
            }
            SignedFileResultClass::OptionalOne => {
                if value.get() != "null" {
                    file_field(value, &field.path, field.nullable, &mut files)?;
                }
            }
            SignedFileResultClass::BoundedList | SignedFileResultClass::Page => {
                let value: HashMap<String, &RawValue> = serde_json::from_str(value.get())?;
                let rows = value.get("rows").context("signed result has no rows")?;
                for row in serde_json::from_str::<Vec<&RawValue>>(rows.get())
                    .context("signed result has no rows")?
                {
                    file_field(row, &field.path, field.nullable, &mut files)?;
                }
            }
        }
    }
    Ok(files)
}

fn file_field<'a>(
    value: &'a RawValue,
    path: &str,
    nullable: bool,
    files: &mut Vec<&'a RawValue>,
) -> anyhow::Result<()> {
    if path.is_empty() {
        if !nullable || value.get() != "null" {
            files.push(value);
        }
        return Ok(());
    }
    let (member, rest) = path.split_once('.').unwrap_or((path, ""));
    let name = member.strip_suffix("[]").unwrap_or(member);
    let value: HashMap<String, &RawValue> = serde_json::from_str(value.get())?;
    let field = *value.get(name).context("signed result field is missing")?;
    if member.ends_with("[]") {
        for element in serde_json::from_str::<Vec<&RawValue>>(field.get())
            .context("signed result field is not a list")?
        {
            file_field(element, rest, nullable, files)?;
        }
    } else {
        file_field(field, rest, nullable, files)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wamn_package::SignedFileRead;

    fn reads() -> SignedFileReads {
        SignedFileReads {
            class: SignedFileResultClass::One,
            fields: vec![SignedFileField {
                path: "files[]".into(),
                nullable: false,
                read: SignedFileRead::default(),
            }],
        }
    }

    #[tokio::test]
    async fn signs_each_file_once_per_lifetime() {
        let mut reads = reads();
        reads.fields.push(SignedFileField {
            path: "preview".into(),
            nullable: false,
            read: SignedFileRead {
                lifetime_seconds: Some(30),
            },
        });
        let id = Uuid::nil();
        let payload = json!([{"value":{"files":[id,id],"preview":id}}]).to_string();
        let mut calls = 0;
        let signed = sign_files(
            payload,
            &reads,
            1024,
            &mut SignedUrls::new(),
            |_, lifetime| {
                calls += 1;
                std::future::ready(Ok(lifetime.as_secs().to_string()))
            },
        )
        .await
        .unwrap();
        assert_eq!(calls, 2);
        let signed: serde_json::Value = serde_json::from_str(&signed).unwrap();
        let value = &signed[0]["value"];
        assert_eq!(value["files"][0], value["files"][1]);
        assert_ne!(value["files"][0], value["preview"]);
    }

    #[tokio::test]
    async fn queued_answers_share_signed_urls() {
        let mut urls = SignedUrls::new();
        let mut calls = 0;
        for _ in 0..2 {
            let payload = json!([{"value":{"files":[Uuid::nil()]}}]).to_string();
            sign_files(payload, &reads(), 1024, &mut urls, |_, _| {
                calls += 1;
                std::future::ready(Ok("url".into()))
            })
            .await
            .unwrap();
        }
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn refuses_excess_files_before_signing_them() {
        let files: Vec<_> = (0..=MAX_SIGNED_FILES)
            .map(|i| Uuid::from_u128(i as u128))
            .collect();
        let payload = json!([{"value":{"files":files}}]).to_string();
        let limit = payload.len();
        let mut calls = 0;
        let result = sign_files(payload, &reads(), limit, &mut SignedUrls::new(), |_, _| {
            calls += 1;
            std::future::ready(Ok("url".into()))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls, MAX_SIGNED_FILES);
    }

    #[tokio::test]
    async fn repeated_urls_use_the_remaining_bytes() {
        let id = Uuid::nil();
        let payload = json!([{"value":{"files":[id,id]}}]).to_string();
        let limit = payload.len() + 1;
        let error = sign_files(payload, &reads(), limit, &mut SignedUrls::new(), |id, _| {
            std::future::ready(Ok(format!("/{id}")))
        })
        .await
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<ResultSigningError>().unwrap().code,
            wamn_engine::operation::logged::response_too_large().code
        );
    }
}
