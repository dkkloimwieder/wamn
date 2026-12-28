use std::path::Path;

pub fn command(config: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_wamn-edge"))
        .arg("--config")
        .arg(config)
        .args(args)
        .output()
        .unwrap()
}

pub fn output(config: &Path, args: &[&str]) -> String {
    let response = command(config, args);
    assert!(
        response.status.success(),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    String::from_utf8(response.stdout).unwrap()
}
