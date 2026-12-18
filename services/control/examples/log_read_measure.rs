//! Measure the reader with one full connection event and 50 MiB of compressed events.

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
use duckdb::{archive, event, fixture, full, query};
use serde_json::Value;
use wamn_control::log_read::{Outcome, Reader};

fn spill_bytes(work: &Path) -> u64 {
    fs::read_dir(work)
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
        "#!/bin/sh\nexec /usr/bin/time -f %M -o ../../rss ../../duckdb \"$@\"\n",
    )?;
    fs::set_permissions(&settings.binary, fs::Permissions::from_mode(0o700))?;
    let reader = Reader::new(settings);
    for large in [false, true] {
        let mut files = Vec::new();
        let mut compressed = 0;
        let mut q = if large {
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
        q.row_limit = 1;
        let mut peak = 0;
        let start = Instant::now();
        let read = reader.read(&work, &q, &files);
        tokio::pin!(read);
        let outcome = loop {
            tokio::select! {
                outcome = &mut read => break outcome,
                () = tokio::time::sleep(Duration::from_millis(2)) => peak = peak.max(spill_bytes(&work)),
            }
        };
        let elapsed = start.elapsed();
        let rss: u64 = serde_json::from_slice(&fs::read(dir.path().join("rss"))?)?;
        println!(
            "compressed={compressed} elapsed={elapsed:?} peak_rss_kib={rss} peak_spill_bytes={peak}"
        );
        ensure!(
            matches!(outcome, Outcome::Rows(ref rows) if !rows.is_empty()),
            "{outcome:?}"
        );
    }
    Ok(())
}
