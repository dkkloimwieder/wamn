//! Select complete org archives before downloading any object.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::{DateTime, TimeDelta, Utc};
use futures_util::{TryStreamExt as _, stream};
use serde::Deserialize;
use tokio::{
    fs,
    io::AsyncWriteExt as _,
    time::{Instant, timeout_at},
};
use url::Url;
use wamn_connection_type::{S3AddressingStyle, S3Definition};
use wamn_storage::{
    client,
    store::{ObjectError, ObjectErrorType, ObjectPath, Objects},
};
use zeroize::Zeroizing;

use super::{Outcome, Query, Reader, Refusal, Request};
use crate::Configuration;

#[derive(Debug, Deserialize)]
#[serde(tag = "provider", rename_all = "lowercase", deny_unknown_fields)]
pub enum LogStore {
    S3 {
        bucket: String,
        endpoint: Url,
        region: String,
        addressing_style: S3AddressingStyle,
        credential_file: PathBuf,
    },
    Gcs {
        bucket: String,
    },
}

impl LogStore {
    async fn open(&self, timeout: Duration) -> Result<Objects, Refusal> {
        let client = match self {
            Self::S3 {
                bucket,
                endpoint,
                region,
                addressing_style,
                credential_file,
            } => {
                let secret =
                    Zeroizing::new(fs::read_to_string(credential_file).await.map_err(|error| {
                        match error.kind() {
                            std::io::ErrorKind::NotFound => Refusal::NoStore,
                            _ => Refusal::StoreOther,
                        }
                    })?);
                let definition = S3Definition {
                    endpoint: endpoint.clone(),
                    region: region.clone(),
                    addressing_style: *addressing_style,
                };
                client::s3(
                    &definition,
                    bucket,
                    &secret,
                    timeout,
                    wamn_http::object_store_address_rule(endpoint, Some(endpoint)),
                )
            }
            Self::Gcs { bucket } => client::gcs(bucket, timeout),
        };
        client.map(|c| c.store).map_err(|_| Refusal::StoreOther)
    }
}

impl From<ObjectError> for Refusal {
    fn from(error: ObjectError) -> Self {
        match error.type_() {
            ObjectErrorType::AccessDenied => Self::AccessDenied,
            ObjectErrorType::NotFound => Self::NotFound,
            _ => Self::StoreOther,
        }
    }
}

fn hour_prefix(prefix: &str, hour: DateTime<Utc>) -> String {
    format!("{prefix}hour={}", hour.format("%Y-%m-%dT%H"))
}

impl Reader {
    /// Control supplies the organization for both the object prefixes and SQL.
    pub async fn read_archive(
        &self,
        root: &Path,
        config: &Configuration,
        query: &Query<'_>,
    ) -> Outcome {
        self.read_counted(
            root,
            config.org.as_str(),
            config.log_store.as_ref(),
            query,
            &mut 0,
        )
        .await
    }

    pub(crate) async fn read_counted(
        &self,
        root: &Path,
        org: &str,
        store: Option<&LogStore>,
        query: &Query<'_>,
        file_count: &mut usize,
    ) -> Outcome {
        let Some(store) = store else {
            return Outcome::Refused(Refusal::NoStore);
        };
        if query.end - query.start > self.settings.max_range {
            return Outcome::Refused(Refusal::RangeLimit);
        }
        let request = match self.admit(root) {
            Ok(request) => request,
            Err(reason) => return Outcome::Refused(reason),
        };
        let deadline = request.deadline;
        match timeout_at(
            deadline,
            self.stage(&request, store, org, query, file_count),
        )
        .await
        {
            Err(_) => Outcome::Refused(Refusal::Deadline),
            Ok(_) if Instant::now() >= deadline => Outcome::Refused(Refusal::Deadline),
            Ok(Err(reason)) => Outcome::Refused(reason),
            Ok(Ok(false)) => Outcome::Rows(Vec::new()),
            Ok(Ok(true)) => self.run(request, query, org).await,
        }
    }

    async fn stage(
        &self,
        request: &Request,
        store: &LogStore,
        org: &str,
        query: &Query<'_>,
        file_count: &mut usize,
    ) -> Result<bool, Refusal> {
        let days: BTreeSet<_> = query
            .retention
            .range(query.lowest..)
            .map(|(_, &days)| days)
            .filter(|&days| query.now - TimeDelta::days(i64::from(days)) < query.end)
            .collect();
        if days.is_empty() || query.start >= query.end {
            return Ok(false);
        }
        let store = store.open(self.settings.deadline).await?;
        let mut files = Vec::new();
        let mut remaining = self.settings.stored_bytes;
        let last_instant = query.end - TimeDelta::nanoseconds(1);
        for days in days {
            let start = query.start.max(query.now - TimeDelta::days(days.into()));
            let prefix = format!("logs/retention={days}d/apps/org={org}/");
            let offset = hour_prefix(&prefix, start);
            let lower = format!("{offset}/");
            let upper = format!(
                "{}/",
                hour_prefix(&prefix, last_instant + TimeDelta::hours(1))
            );
            let mut list = store.list(
                Some(&ObjectPath::new(&prefix)?),
                Some(&ObjectPath::new(&offset)?),
            );
            while let Some(meta) = list.try_next().await? {
                let key = meta.location.as_ref();
                if key >= upper.as_str() {
                    break;
                }
                if key < lower.as_str() {
                    continue;
                }
                if files.len() >= self.settings.max_files {
                    return Err(Refusal::FileLimit);
                }
                remaining = remaining.checked_sub(meta.size).ok_or(Refusal::ByteLimit)?;
                files.push((ObjectPath::from(meta.location), meta.size));
                *file_count = files.len();
            }
        }
        if files.is_empty() {
            return Ok(false);
        }
        stream::iter(files.into_iter().enumerate().map(Ok))
            .try_for_each_concurrent(self.settings.downloads.get(), |(index, (key, size))| {
                download(&store, key, size, request.file(index))
            })
            .await?;
        Ok(true)
    }
}

async fn download(
    store: &Objects,
    key: ObjectPath,
    mut remaining: u64,
    path: PathBuf,
) -> Result<(), Refusal> {
    let mut body = store.get(&key).await?.into_stream();
    let mut file = fs::File::create(path)
        .await
        .map_err(|_| Refusal::ChildFailure)?;
    while let Some(bytes) = body.try_next().await.map_err(ObjectError::from)? {
        // Listed sizes already fit together. Each file may spend only its own share.
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .ok_or(Refusal::ByteLimit)?;
        file.write_all(&bytes)
            .await
            .map_err(|_| Refusal::ChildFailure)?;
    }
    if remaining != 0 {
        return Err(Refusal::UnreadableObject);
    }
    file.flush().await.map_err(|_| Refusal::ChildFailure)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_reader_key_refuses_as_no_store() {
        let directory = tempfile::tempdir().unwrap();
        let store = LogStore::S3 {
            bucket: "logs".into(),
            endpoint: Url::parse("https://store.invalid").unwrap(),
            region: "us-east-1".into(),
            addressing_style: S3AddressingStyle::default(),
            credential_file: directory.path().join("reader"),
        };
        assert!(matches!(
            store.open(Duration::from_secs(1)).await,
            Err(Refusal::NoStore)
        ));
    }
}
