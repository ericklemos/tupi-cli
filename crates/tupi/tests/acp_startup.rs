#[cfg(unix)]
#[test]
fn acp_startup_discovery_selection_and_local_commands() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/acp_startup.py");
    let result = std::process::Command::new("python3")
        .arg(fixture)
        .arg(env!("CARGO_BIN_EXE_tupi"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
