//! End-to-end coverage for `run_init_wizard` (src/config/init.rs), which had
//! zero unit and zero end-to-end coverage: it reads directly from real stdin
//! via `std::io::stdin()`, so the only way to exercise it without a
//! production refactor is to drive the actual compiled binary with piped
//! stdin and inspect the config file it writes.

use std::io::Write;
use std::process::{Command, Stdio};

fn run_init_with_input(config_path: &std::path::Path, input: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pr-pal"))
        .args(["--config", config_path.to_str().unwrap(), "init"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn pr-pal init");

    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(input.as_bytes())
        .expect("failed to write to child stdin");

    child.wait_with_output().expect("failed to wait on child")
}

#[test]
fn init_wizard_accepts_defaults_and_writes_expected_config() {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let config_path = dir.path().join("config.yaml");

    // Answers, one per prompt, in order:
    // 1. "Configure scoring?" -> "n" (accept scoring defaults)
    // 2. "GitHub search query" -> "" (accept default query)
    // 3. "Add another query?" -> "" (default no, stop after one query)
    // 4. "Where should the config be saved?" -> "" (accept the --config path)
    let input = "n\n\n\n\n";

    let output = run_init_with_input(&config_path, input);
    assert!(
        output.status.success(),
        "init wizard exited non-zero: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        config_path.exists(),
        "expected config file to be written to {}",
        config_path.display()
    );

    let written = std::fs::read_to_string(&config_path).expect("failed to read written config");

    // Default scoring config values (ScoringConfig::default()).
    assert!(
        written.contains("base_score: 100"),
        "missing default base_score in:\n{written}"
    );
    assert!(
        written.contains("+1 per 1h"),
        "missing default age factor in:\n{written}"
    );
    assert!(
        written.contains("+10 per 1"),
        "missing default approvals factor in:\n{written}"
    );

    // Default query accepted via empty input.
    assert!(
        written.contains("review-requested:@me review:required is:open"),
        "missing default query in:\n{written}"
    );

    // Top-level config defaults written by run_init_wizard.
    assert!(
        written.contains("auto_refresh_interval: 300"),
        "missing default auto_refresh_interval in:\n{written}"
    );
    assert!(
        written.contains("theme: auto"),
        "missing default theme in:\n{written}"
    );
}

#[test]
fn init_wizard_declines_overwrite_of_existing_config() {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let config_path = dir.path().join("config.yaml");
    std::fs::write(&config_path, "sentinel: original\n").expect("failed to seed config");

    // Answers:
    // 1. "Configure scoring?" -> "n"
    // 2. "GitHub search query" -> "" (default)
    // 3. "Add another query?" -> "" (no)
    // 4. "Where should the config be saved?" -> "" (accept --config path, which already exists)
    // 5. "Overwrite?" -> "" (default no -> abort without writing)
    let input = "n\n\n\n\n\n";

    let output = run_init_with_input(&config_path, input);
    assert!(
        output.status.success(),
        "init wizard exited non-zero: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Aborted."),
        "expected abort message in stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let still_there =
        std::fs::read_to_string(&config_path).expect("config file should still exist");
    assert_eq!(
        still_there, "sentinel: original\n",
        "declining the overwrite must leave the existing config untouched"
    );
}
