//! Measure the reader with a full event, a 50 MiB scan and a full response.

#[path = "../tests/common/duckdb.rs"]
mod duckdb;

use std::{
    fs::{self, File},
    io::Read as _,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use duckdb::{ORG, archive, event, fixture, full, query};
use serde_json::Value;
use wamn_control::log_read::{LOG_READ_DIR, Outcome, Reader};

fn spill_bytes(work: &Path) -> u64 {
    fs::read_dir(work.join(LOG_READ_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|dir| {
            fs::read_dir(dir.path().join("spill"))
                .into_iter()
                .flatten()
                .flatten()
        })
        .filter_map(|file| file.metadata().ok())
        .map(|meta| meta.len())
        .sum()
}

#[tokio::main]
async fn main() -> Result<()> {
    let (dir, mut settings) = fixture()?;
    let work = dir.path().join("work");
    settings.binary = dir.path().join("measure");
    fs::write(
        &settings.binary,
        "#!/bin/sh\nexec /usr/bin/time -f %M -o \"${0%/*}/rss\" \"${0%/*}/duckdb\" \"$@\"\n",
    )?;
    fs::set_permissions(&settings.binary, fs::Permissions::from_mode(0o700))?;
    let reader = Reader::new(settings);
    for case in ["full_event", "scan", "full_response"] {
        let mut files = Vec::new();
        let mut compressed = 0;
        let mut q = if case == "full_response" {
            let mut q = query();
            q.row_limit = reader.settings.max_rows;
            let count = q.row_limit as usize;
            let per_file = count / reader.settings.max_files;
            // One separator per row and one extra byte for the array brackets.
            let available = reader.settings.response_bytes - count - 1;
            let mut batch = Vec::new();
            for index in 0..count {
                let mut row = event();
                let size = available / count + usize::from(index < available % count);
                row["request_body"] =
                    Value::String("x".repeat(size - serde_json::to_vec(&row)?.len()));
                batch.push(row);
                if batch.len() == per_file {
                    let file = archive(&dir, &batch)?;
                    compressed += file.metadata()?.len();
                    files.push(file);
                    batch.clear();
                }
            }
            q
        } else if case == "scan" {
            let mut random = File::open("/dev/urandom")?;
            let mut bytes = vec![0; 768 << 10];
            while compressed < 50 << 20 {
                let mut row = event();
                for key in ["request_body", "response_body"] {
                    random.read_exact(&mut bytes)?;
                    row[key] = Value::String(STANDARD.encode(&bytes));
                }
                let file = archive(&dir, &[row])?;
                compressed += file.metadata()?.len();
                files.push(file);
            }
            query()
        } else {
            let (row, q) = full()?;
            let file = archive(&dir, &[row])?;
            compressed = file.metadata()?.len();
            files.push(file);
            q
        };
        if case != "full_response" {
            q.row_limit = 1;
        }
        let mut peak = 0;
        let start = Instant::now();
        let read = reader.read(&work, &q, ORG, &files);
        tokio::pin!(read);
        let outcome = loop {
            tokio::select! {
                outcome = &mut read => break outcome,
                () = tokio::time::sleep(Duration::from_millis(2)) => peak = peak.max(spill_bytes(&work)),
            }
        };
        let elapsed = start.elapsed();
        let rss: u64 = serde_json::from_slice(&fs::read(dir.path().join("rss"))?)?;
        let Outcome::Rows(rows) = outcome else {
            anyhow::bail!("{outcome:?}")
        };
        let mut encoded = 1;
        for row in &rows {
            encoded += serde_json::to_vec(row)?.len() + 1;
        }
        println!(
            "{case} files={} rows={} encoded_bytes={encoded} compressed={compressed} elapsed={elapsed:?} child_peak_rss_kib={rss} peak_spill_bytes={peak}",
            files.len(),
            rows.len()
        );
        ensure!(!rows.is_empty());
        if case == "full_response" {
            ensure!(files.len() == reader.settings.max_files && rows.len() == q.row_limit as usize);
            ensure!(encoded == reader.settings.response_bytes);
        }
    }
    Ok(())
}
