//! `wamn-edge samples`: list and resolve refused samples while the edge is
//! stopped.
//!
//! The forward stores each refused sample with its last error. An operator can
//! read the error and resolve the refusal.
//! Resolution deletes the sample and its claim.

use std::fmt::Write as _;
use std::path::Path;

use crate::samples::SampleStore;
use crate::store::EdgeStore;
use anyhow::{Context as _, bail};

/// How to call the samples commands.
pub const USAGE: &str = "usage: wamn-edge [--config <path>] samples list, or wamn-edge \
     [--config <path>] samples resolve <sample_key>";

/// Run one samples command over the run-state file at `db`, and return its
/// output.
///
/// # Errors
///
/// Fails when the arguments do not match [`USAGE`], when the edge holds the
/// file, when the store refuses the command, or when the store cannot close in time.
pub async fn run(args: &[String], db: &Path) -> anyhow::Result<String> {
    let store = EdgeStore::open(db).await.with_context(|| {
        format!(
            "open {}; stop the edge first, because a running edge holds the file",
            db.display()
        )
    })?;
    let closed = store.closed();
    let result = async {
        let samples = SampleStore::new(store);
        match args {
            [command] if command == "list" => {
                let mut output = String::new();
                for sample in samples.refused_samples().await? {
                    writeln!(
                        output,
                        "{}\t{}\t{}\t{}",
                        sample.sample_key, sample.captured_at, sample.attempts, sample.reason
                    )?;
                }
                Ok(output)
            }
            [command, sample_key] if command == "resolve" => {
                samples.resolve(sample_key).await?;
                Ok(format!("resolved sample {sample_key}\n"))
            }
            _ => bail!(USAGE),
        }
    }
    .await;
    closed.wait().await.and(result)
}
