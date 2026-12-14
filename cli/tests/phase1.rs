#![cfg(unix)]

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

const QFT_JOB: &str = "qprepare 2 | qft | qmeasure | qrun\n";

fn write_batch(directory: &TempDir, source: &str) -> PathBuf {
    let path = directory.path().join("batch file.qsh");
    fs::write(&path, source).unwrap();
    path
}

fn stub(directory: &TempDir, body: &str) -> PathBuf {
    let path = directory.path().join("mock checker");
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn qsh(batch: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qsh"));
    command.arg(batch);
    command
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn invalid_later_pipeline_prevents_every_backend_invocation() {
    let directory = tempdir().unwrap();
    let checker = stub(&directory, "touch \"$INVOCATIONS\"");
    let invocations = directory.path().join("invocations");
    for (later, column, message) in [
        (
            "qprepare 2 | qmeasure | qft | qrun",
            25,
            "`qft` expects a quantum register",
        ),
        (
            "qprepare 4 | qft | qmeasure | qrun",
            14,
            "`qft` supports at most 3 qubits",
        ),
        (
            "qft | qmeasure | qrun",
            1,
            "a pipeline must start with `qprepare N`",
        ),
        (
            "qprepare 2 | qprepare 2 | qmeasure | qrun",
            14,
            "`qprepare` creates a register and must be first",
        ),
        (
            "qprepare 2 | qrun",
            14,
            "`qrun` requires a preceding `qmeasure`",
        ),
        (
            "qprepare 2 | qmeasure | qmeasure | qrun",
            25,
            "the quantum register is already measured",
        ),
        (
            "qprepare 2 | qmeasure | qrun | qft",
            32,
            "`qrun` must be the last command in a pipeline",
        ),
    ] {
        let batch = write_batch(&directory, &format!("{QFT_JOB}{later}\n"));
        let output = qsh(&batch)
            .env("QLEISLI_KERNEL", &checker)
            .env("INVOCATIONS", &invocations)
            .output()
            .unwrap();

        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!invocations.exists());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(&format!("{}:2:{column}:", batch.display())));
        assert!(error.contains(message));
    }
}

#[test]
fn comment_only_batch_needs_no_checker() {
    let directory = tempdir().unwrap();
    let batch = write_batch(&directory, "# comment\r\n\r\n # another comment\n");
    let output = qsh(&batch).env_remove("QLEISLI_KERNEL").output().unwrap();
    success(&output);
    assert!(output.stdout.is_empty());
}

#[test]
fn invalid_register_widths_fail_during_preflight() {
    let directory = tempdir().unwrap();
    for width in ["0", "12", "-1", "+1", "18446744073709551616"] {
        let batch = write_batch(&directory, &format!("qprepare {width} | qmeasure | qrun"));
        let output = qsh(&batch).env_remove("QLEISLI_KERNEL").output().unwrap();
        assert!(!output.status.success(), "width {width}");
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(":1:1: `qprepare` requires a decimal qubit count"));
    }
}

#[test]
#[ignore = "requires Qleisli 0.3.1's native checker"]
fn a_native_failure_in_the_second_pipeline_suppresses_all_output() {
    let directory = tempdir().unwrap();
    let real_checker = env::var_os("QLEISLI_KERNEL").expect("matching native checker");
    let checker = stub(
        &directory,
        "printf '.\\n' >> \"$CALLS\"\n\
         if [ -n \"${MAX_CALLS:-}\" ] && [ \"$(wc -l < \"$CALLS\")\" -gt \"$MAX_CALLS\" ]; then\n\
             exit 1\n\
         fi\n\
         exec \"$REAL_CHECKER\" \"$@\"",
    );
    let calls = directory.path().join("calls");
    let run_with_checker = |batch: &Path| {
        let mut command = qsh(batch);
        command
            .env("QLEISLI_KERNEL", &checker)
            .env("CALLS", &calls)
            .env("REAL_CHECKER", &real_checker)
            .env_remove("MAX_CALLS");
        command
    };
    let batch = write_batch(&directory, QFT_JOB);
    success(&run_with_checker(&batch).output().unwrap());
    let first_job_calls = fs::read_to_string(&calls).unwrap().lines().count();
    assert!(first_job_calls > 0);
    fs::write(&calls, "").unwrap();

    let batch = write_batch(
        &directory,
        &format!("{QFT_JOB}qprepare 1 | qmeasure | qrun\n"),
    );
    let output = run_with_checker(&batch)
        .env("MAX_CALLS", first_job_calls.to_string())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(fs::read_to_string(&calls).unwrap().lines().count() > first_job_calls);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains(&format!("{}:2:25: Qleisli ", batch.display())),
        "{error}"
    );
}

#[test]
#[ignore = "requires Qleisli 0.3.1 and its native checker"]
fn executes_the_supported_register_widths_at_their_limits() {
    let directory = tempdir().unwrap();
    let batch = write_batch(
        &directory,
        "qprepare 3 | qft | qmeasure | qrun\nqprepare 11 | qmeasure | qrun\n",
    );
    let output = qsh(&batch).output().unwrap();
    success(&output);

    let distribution = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<_> = distribution.lines().collect();
    assert_eq!(rows.len(), 9);
    for (label, row) in rows[..8].iter().enumerate() {
        let (bits, probability) = row.split_once(": ").unwrap();
        assert_eq!(bits, format!("{label:03b}"));
        assert!((probability.parse::<f64>().unwrap() - 0.125).abs() < 1e-10);
    }
    assert_eq!(rows[8], "00000000000: 1.000000000000e0");
}

#[test]
#[ignore = "requires Qleisli 0.3.1 and its native checker"]
fn probability_distribution_matches_direct_qleisli_run() {
    let directory = tempdir().unwrap();
    let batch = write_batch(&directory, QFT_JOB);
    let output = qsh(&batch).output().unwrap();
    success(&output);

    let project = tempdir().unwrap();
    let sources = project.path().join("src");
    fs::create_dir(&sources).unwrap();
    fs::write(
        project.path().join("Qlirgo.toml"),
        include_str!("../../Qlirgo.toml"),
    )
    .unwrap();
    fs::write(
        sources.join("register.qli"),
        include_str!("../../src/register.qli"),
    )
    .unwrap();
    fs::write(
        sources.join("main.qli"),
        "use register::{measure_all, prepare_zero};\n\
         use std::transform::qft;\n\
         observe fn main() -> Bits<2> {\n\
             measure_all[2](qft[2](prepare_zero[2]()))\n\
         }\n",
    )
    .unwrap();
    let direct = Command::new(env::var_os("QLEISLI").unwrap_or_else(|| "qleisli".into()))
        .arg("run")
        .arg(project.path())
        .arg("--qrate")
        .output()
        .unwrap();
    success(&direct);
    assert_eq!(output.stdout, direct.stdout);

    let distribution = String::from_utf8(output.stdout).unwrap();
    let rows = distribution.lines().collect::<Vec<_>>();
    assert_eq!(rows.len(), 4);
    for (row, bits) in rows.iter().zip(["00", "01", "10", "11"]) {
        let (outcome, probability) = row.split_once(": ").unwrap();
        assert_eq!(outcome, bits);
        assert!((probability.parse::<f64>().unwrap() - 0.25).abs() < 1e-10);
    }
}
