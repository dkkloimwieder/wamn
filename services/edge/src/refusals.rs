//! `wamn-edge samples`: list and resolve refused samples while the edge is
//! stopped.
//!
//! The platform refused these samples, and the forward never sends them again.
//! An operator reads the platform's reason, acts on the platform or the
//! device, and closes each sample with an operator decision.
//! A resolved sample is never forwarded.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::LazyLock;

use crate::samples::OperatorDecision;
use crate::store::EdgeStore;
use anyhow::{Context as _, bail};

use crate::samples::SampleStore;

/// How to call the samples commands.
pub static USAGE: LazyLock<String> = LazyLock::new(|| {
    let decisions = OperatorDecision::ALL
        .map(OperatorDecision::as_str)
        .join("|");
    format!(
        "usage: wamn-edge [--config <path>] samples list, or wamn-edge \
         [--config <path>] samples resolve <sample_key> <{decisions}>"
    )
});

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
            [command, sample_key, basis] if command == "resolve" => {
                let basis: OperatorDecision = basis.parse()?;
                samples.resolve(sample_key, basis).await?;
                Ok(format!("resolved sample {sample_key} by {basis}\n"))
            }
            _ => bail!(USAGE.as_str()),
        }
    }
    .await;
    closed.wait().await.and(result)
}
