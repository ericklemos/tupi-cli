use std::path::Path;
use std::process::{Command, Output, Stdio};

use tupi_domain::memory::feedback_path;

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tupi"))
        .args(args)
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("USERPROFILE", root)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn pull_exports_every_session_in_order_and_empties_the_log() {
    let root = tempfile::tempdir().unwrap();
    let path = feedback_path(root.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let log: String = (0..25)
        .map(|n| format!("{{\"text\":\"atrito {n}\",\"session\":\"s{}\"}}\n", n % 2))
        .collect();
    std::fs::write(&path, &log).unwrap();

    let first = run(root.path(), &["feedback", "pull"]);
    assert!(first.status.success(), "{:?}", first.stderr);
    assert_eq!(first.stdout, log.as_bytes());
    assert!(std::fs::read(&path).unwrap().is_empty());

    let second = run(root.path(), &["feedback", "pull"]);
    assert!(second.status.success(), "{:?}", second.stderr);
    assert!(second.stdout.is_empty());
}

#[test]
fn pull_without_a_log_is_silent_and_does_not_create_one() {
    let root = tempfile::tempdir().unwrap();
    let output = run(root.path(), &["feedback", "pull"]);
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(output.stdout.is_empty());
    assert!(!feedback_path(root.path()).exists());
    assert!(!root.path().join(".tupi").exists());
}

#[test]
fn global_help_describes_the_feedback_command_and_its_cleanup() {
    let root = tempfile::tempdir().unwrap();
    for arg in ["help", "--help", "-h"] {
        let output = run(root.path(), &[arg]);
        assert!(output.status.success(), "{:?}", output.stderr);
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(
            help.lines()
                .any(|line| { line.contains("tupi feedback pull") && line.contains("limpa") })
        );
    }
}

#[test]
fn invalid_feedback_arguments_do_not_drain_the_log() {
    let root = tempfile::tempdir().unwrap();
    let path = feedback_path(root.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let log = b"{\"text\":\"atrito\"}\n";
    std::fs::write(&path, log).unwrap();

    let output = run(root.path(), &["feedback", "pull", "--unknown"]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("tupi feedback pull"));
    assert_eq!(std::fs::read(&path).unwrap(), log);
}

#[test]
fn pull_rejects_appending_stdout_to_the_log_itself() {
    let root = tempfile::tempdir().unwrap();
    let path = feedback_path(root.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Sem newline: mesmo uma implementação sem guarda não fica presa no
    // loop durante o teste, pois o stdout mantém a linha parcial no buffer.
    let log = b"{\"text\":\"atrito\"}";
    std::fs::write(&path, log).unwrap();
    let stdout = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_tupi"))
        .args(["feedback", "pull"])
        .current_dir(root.path())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("stdout"));
    assert_eq!(std::fs::read(&path).unwrap(), log);
}
