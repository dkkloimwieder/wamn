#![cfg(target_os = "linux")]

use std::io::{self, Write};
use std::process::Command;
use std::time::{Duration, Instant};

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

#[test]
fn missing_settings_exits_with_stalled_stderr() -> anyhow::Result<()> {
    let (_reader, mut writer) = io::pipe()?;
    let flags = fcntl_getfl(&writer)?;
    fcntl_setfl(&writer, flags | OFlags::NONBLOCK)?;
    loop {
        match writer.write(&[0; 4096]) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(error.into()),
        }
    }
    fcntl_setfl(&writer, flags)?;

    let settings = std::env::temp_dir()
        .join(format!("wamn-cdc-reader-missing-{}", std::process::id()))
        .join("settings.json");
    let mut child = Command::new(env!("CARGO_BIN_EXE_wamn-cdc-reader"))
        .arg("--settings")
        .arg(settings)
        .args(["--probe-port", "0"])
        .env("RUST_LOG", "error")
        .stderr(writer)
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            assert!(!status.success());
            return Ok(());
        }
        if start.elapsed() >= Duration::from_secs(30) {
            child.kill()?;
            child.wait()?;
            panic!("CDC reader did not exit with stalled stderr");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
