//! Select complete org archives before downloading any object.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::{TimeDelta, Timelike as _};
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
                let secret = Zeroizing::new(
                    fs::read_to_string(credential_file)
                        .await
                        .map_err(|_| Refusal::StoreOther)?,
                );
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

impl Reader {
    /// Control supplies the organization for both the object prefixes and SQL.
    pub async fn read_archive(
        &self,
        root: &Path,
        config: &Configuration,
        query: &Query<'_>,
    ) -> Outcome {
        let Some(store) = &config.log_store else {
            return Outcome::Refused(Refusal::NoStore);
        };
        if query.end - query.start > self.settings.max_range {
            return Outcome::Refused(Refusal::RangeLimit);
        }
        let request = match self.admit(root) {
            Ok(request) => request,
            Err(reason) => return Outcome::Refused(reason),
        };
        let org = config.org.as_str();
        let deadline = request.deadline;
        match timeout_at(deadline, self.stage(&request, store, org, query)).await {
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
        let mut hour = query
            .start
            .date_naive()
            .and_hms_opt(query.start.hour(), 0, 0)
            .unwrap()
            .and_utc();
        while hour < query.end {
            for days in &days {
                let prefix = ObjectPath::new(&format!(
                    "logs/retention={days}d/apps/org={org}/hour={}/",
                    hour.format("%Y-%m-%dT%H")
                ))?;
                let mut list = store.list(Some(&prefix));
                while let Some(meta) = list.try_next().await? {
                    if files.len() >= self.settings.max_files {
                        return Err(Refusal::FileLimit);
                    }
                    remaining = remaining.checked_sub(meta.size).ok_or(Refusal::ByteLimit)?;
                    files.push((ObjectPath::from(meta.location), meta.size));
                }
            }
            hour += TimeDelta::hours(1);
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
