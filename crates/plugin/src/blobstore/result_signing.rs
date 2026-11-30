//! Sign operation results with the file routes of the bound workload.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use serde_json::value::RawValue;
use wamn_app::app_config::AppConfig;
use wamn_app::result_signing::{ResultSigning, ResultSigningError};
use wamn_connection::connection_facts::ConnectionCache;
use wamn_connection::invocation::ReleaseContext;
use wamn_package::{SignedFileField, SignedFileResultClass};

use crate::OperationHost;

use super::file_route::FileRoutes;

pub(crate) struct WorkloadFiles {
    app: Arc<AppConfig>,
    routes: tokio::sync::OnceCell<Arc<FileRoutes>>,
}

impl OperationHost {
    /// Bind file routes to the resolved ingress component's application.
    pub fn register_file_routes(&self, workload: &str, app: Arc<AppConfig>) {
        self.file_workloads
            .write()
            .expect("file workloads lock poisoned")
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
            .expect("file workloads lock poisoned")
            .remove(workload);
    }

    /// Get the file routes for a bound workload.
    pub async fn file_routes(&self, workload: &str) -> anyhow::Result<Arc<FileRoutes>> {
        let state = self
            .file_workloads
            .read()
            .expect("file workloads lock poisoned")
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
    ) -> Result<String, ResultSigningError> {
        let deadline = tokio::time::Instant::from_std(request.deadline);
        let result = async {
            let caller = request
                .caller
                .filter(|caller| caller.permits(request.operation.as_str()))
                .context("signed result has no operation authority")?;
            let routes = self.file_routes(request.workload).await?;
            let payload = &request.payload;
            let mut response_bytes = payload.len();
            if response_bytes > request.response_bytes {
                return Err(wamn_engine::operation::logged::response_too_large().into());
            }
            let answers: Vec<&RawValue> = serde_json::from_str(payload)
                .context("decode operation result for file signing")?;
            let mut replacements = BTreeMap::new();
            for field in &request.reads.fields {
                let lifetime = Duration::from_secs(field.read.lifetime_seconds()?);
                for file in file_fields(&answers, request.reads.class, field)? {
                    let file = file.get();
                    let start = file.as_ptr().addr() - payload.as_ptr().addr();
                    anyhow::ensure!(
                        !replacements.contains_key(&start),
                        "signed result field is repeated"
                    );
                    let id = serde_json::from_str::<Cow<'_, str>>(file)
                        .context("signed result field is not a file UUID")?
                        .parse()?;
                    let url = routes
                        .signed_url(caller.principal_id(), id, lifetime, deadline)
                        .await?;
                    response_bytes -= file.len();
                    let remaining = request.response_bytes - response_bytes;
                    let url = wamn_engine::operation::logged::encode_result(&url, remaining)?;
                    response_bytes += url.len();
                    replacements.insert(start, (start + file.len(), url));
                }
            }
            if replacements.is_empty() {
                return Ok(request.payload);
            }
            let mut signed = String::with_capacity(response_bytes);
            let mut previous = 0;
            for (start, (end, url)) in replacements {
                signed.push_str(&payload[previous..start]);
                signed.push_str(&url);
                previous = end;
            }
            signed.push_str(&payload[previous..]);
            Ok(signed)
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
