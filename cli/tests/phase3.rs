#![cfg(unix)]

use std::env;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

const MANIFEST: &str = include_str!("../../examples/phase3/Qsh.toml");
const FOURIER: &str = include_str!("../../examples/phase3/modules/fourier.qli");
const MODULE_JOB: &str = include_str!("../../examples/phase3/qft.qsh");
const BUILTIN_JOB: &str = include_str!("../../examples/qft.qsh");

fn project() -> TempDir {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("modules")).unwrap();
    fs::write(dir.path().join("Qsh.toml"), MANIFEST).unwrap();
    fs::write(dir.path().join("modules/fourier.qli"), FOURIER).unwrap();
    dir
}

fn batch(root: &Path, lines: &str) -> PathBuf {
    let path = root.join("job file.qsh");
    fs::write(&path, lines).unwrap();
    path
}

fn qsh(path: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qsh"));
    cmd.arg(path);
    cmd
}

fn success(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn failure(output: Output) -> String {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn bad_calls_fail_preflight_before_the_checker() {
    let dir = project();
    let checker = dir.path().join("must not run");
    let marker = dir.path().join("checker invoked");
    fs::write(&checker, "#!/bin/sh\ntouch \"$MARKER\"\nexit 1\n").unwrap();
    fs::set_permissions(&checker, fs::Permissions::from_mode(0o700)).unwrap();
    for (call, diagnostic) in [
        (
            "qprepare 2 | unknown::forward | qmeasure | qrun",
            "unknown module `unknown`",
        ),
        (
            "qprepare 2 | fourier::private | qmeasure | qrun",
            "unknown export `fourier::private`",
        ),
        (
            "qprepare 4 | fourier::forward | qmeasure | qrun",
            "outside the ABI range 1..=3",
        ),
        (
            "qprepare 2 | qmeasure | fourier::forward | qrun",
            "expects a quantum register",
        ),
        (
            "qprepare 2 | fourier::forward 2 | qmeasure | qrun",
            "takes no arguments",
        ),
        (
            "qprepare 2 | fourier::forward::other | qmeasure | qrun",
            "invalid qualified command",
        ),
    ] {
        let path = batch(dir.path(), &format!("{BUILTIN_JOB}{call}\n"));
        let error = failure(
            qsh(&path)
                .env("QLEISLI_KERNEL", &checker)
                .env("MARKER", &marker)
                .output()
                .unwrap(),
        );
        assert!(error.contains(&format!("{}:2:", path.display())), "{error}");
        assert!(error.contains(diagnostic), "{error}");
        assert!(!marker.exists());
    }
}

#[test]
fn rejects_invalid_manifests_and_paths() {
    let dir = project();
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("fourier.qli"), FOURIER).unwrap();
    symlink(
        outside.path().join("fourier.qli"),
        dir.path().join("modules/outside.qli"),
    )
    .unwrap();
    let path = batch(dir.path(), MODULE_JOB);
    for (manifest, diagnostic) in [
        (
            MANIFEST.replace("abi-version = 1", "abi-version = 2"),
            "unsupported quantum ABI version 2",
        ),
        (
            MANIFEST.replace("name = \"fourier\"", "name = \"register\""),
            "reserved module name",
        ),
        (
            format!(
                "{MANIFEST}\n[[modules]]\nname = \"fourier\"\nsource = \"modules/fourier.qli\"\n"
            ),
            "duplicate module",
        ),
        (
            format!(
                "{MANIFEST}\n[[modules.exports]]\nname = \"forward\"\nrole = \"transform\"\neffect = \"unitary\"\nmin-qubits = 1\nmax-qubits = 3\n"
            ),
            "duplicate export `fourier::forward`",
        ),
        (
            MANIFEST.replace("effect = \"unitary\"", "effect = \"observe\""),
            "invalid effect",
        ),
        (
            MANIFEST.replace("max-qubits = 3", "max-qubits = 12"),
            "invalid width range",
        ),
        (
            MANIFEST.replace("modules/fourier.qli", "../fourier.qli"),
            "without parent traversal",
        ),
        (
            MANIFEST.replace("modules/fourier.qli", "modules/outside.qli"),
            "outside the Qsh.toml directory",
        ),
    ] {
        fs::write(dir.path().join("Qsh.toml"), manifest).unwrap();
        let error = failure(qsh(&path).env_remove("QLEISLI_KERNEL").output().unwrap());
        assert!(error.contains(diagnostic), "{error}");
    }
    fs::remove_file(dir.path().join("Qsh.toml")).unwrap();
    let error = failure(qsh(&path).env_remove("QLEISLI_KERNEL").output().unwrap());
    assert!(
        error.contains(&format!("{}:1:14:", path.display())),
        "{error}"
    );
    assert!(error.contains("Qsh.toml"), "{error}");
}

#[test]
#[ignore = "requires Qleisli 0.3.1's native checker"]
fn module_preparation_transform_and_measurement_match_builtin_output() {
    let dir = project();
    fs::rename(
        dir.path().join("modules/fourier.qli"),
        dir.path().join("modules/implementation.qli"),
    )
    .unwrap();
    let manifest = MANIFEST
        .replace("modules/fourier.qli", "modules/implementation.qli")
        .replace("effect = \"unitary\"", "effect = \"isometry\"");
    fs::write(
        dir.path().join("Qsh.toml"),
        format!(
            "{manifest}\n{}",
            r#"
[[modules]]
name = "state"
source = "modules/state.qli"
[[modules.exports]]
name = "zeros"
role = "prepare"
effect = "isometry"
min-qubits = 1
max-qubits = 3

[[modules]]
name = "readout"
source = "modules/readout.qli"
[[modules.exports]]
name = "all_z"
role = "measure"
effect = "observe"
min-qubits = 1
max-qubits = 3

[[modules]]
name = "helpers"
source = "modules/helpers.qli"
"#
        ),
    )
    .unwrap();
    fs::write(
        dir.path().join("modules/state.qli"),
        "pub isometry fn zeros[const n: Nat]() -> Q<Bits<n>> { helpers::zeros[n]() }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("modules/helpers.qli"),
        "pub isometry fn zeros[const n: Nat]() -> Q<Bits<n>> { register::prepare_zero[n]() }\n",
    )
    .unwrap();
    fs::write(dir.path().join("modules/readout.qli"), "pub observe fn all_z[const n: Nat](q: Q<Bits<n>>) -> Bits<n> { register::measure_all[n](q) }\n").unwrap();

    let calls: String = (1..=3)
        .map(|n| format!("state::zeros {n} | fourier::forward | readout::all_z | qrun\n"))
        .collect();
    let linked_batch = batch(dir.path(), &calls);
    let outside = tempdir().unwrap();
    let symlinked_batch = outside.path().join("linked.qsh");
    symlink(linked_batch, &symlinked_batch).unwrap();
    let linked = success(qsh(&symlinked_batch).output().unwrap());

    let calls: String = (1..=3)
        .map(|n| format!("qprepare {n} | qft | qmeasure | qrun\n"))
        .collect();
    let direct = success(qsh(&batch(outside.path(), &calls)).output().unwrap());
    assert_eq!(linked, direct);
}

#[test]
#[ignore = "requires Qleisli 0.3.1's native checker"]
fn linker_rejects_bad_module_contracts_before_earlier_rows_run() {
    let dir = project();
    let source = dir.path().join("modules/fourier.qli");
    let path = batch(dir.path(), &format!("{BUILTIN_JOB}{MODULE_JOB}"));
    for (body, diagnostic) in [
        (FOURIER.replace("pub unitary", "unitary"), "is not public"),
        (
            FOURIER.replace("pub unitary", "pub isometry"),
            "This call requires `Unitary`",
        ),
        (
            FOURIER.replace("requires n >= 1", "requires n >= 3"),
            "callee natural premise is not implied",
        ),
        (
            FOURIER
                .replace("Bits<n>", "Bits<3>")
                .replace("qft[n]", "qft[3]"),
            "type or tuple/size shape mismatch",
        ),
        ("invalid Qleisli source\n".to_owned(), "fourier.qli:1:"),
    ] {
        fs::write(&source, body).unwrap();
        let error = failure(qsh(&path).output().unwrap());
        assert!(
            error.contains(&format!("{}:2:14:", path.display())),
            "{error}"
        );
        assert!(error.contains(diagnostic), "{error}");
    }
}

#[test]
#[ignore = "requires Qleisli 0.3.1's native checker"]
fn later_rows_link_the_captured_source_even_if_the_original_changes() {
    let dir = project();
    let checker = dir.path().join("editing checker");
    let source = dir.path().join("modules/fourier.qli");
    let real_checker = env::var_os("QLEISLI_KERNEL").expect("matching native checker");
    fs::write(&checker, "#!/bin/sh\nset -eu\nprintf 'changed source\\n' > \"$MODULE_SOURCE\"\nexec \"$REAL_CHECKER\" \"$@\"\n").unwrap();
    fs::set_permissions(&checker, fs::Permissions::from_mode(0o700)).unwrap();
    let expected = success(
        qsh(&batch(dir.path(), &format!("{BUILTIN_JOB}{BUILTIN_JOB}")))
            .output()
            .unwrap(),
    );
    let path = batch(dir.path(), &format!("{MODULE_JOB}{MODULE_JOB}"));
    let linked = success(
        qsh(&path)
            .env("QLEISLI_KERNEL", &checker)
            .env("REAL_CHECKER", real_checker)
            .env("MODULE_SOURCE", &source)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read_to_string(source).unwrap(), "changed source\n");
    assert_eq!(linked, expected);
}

#[test]
#[ignore = "requires Qleisli 0.3.1's native checker"]
fn links_case_sensitive_names_independently_of_the_filesystem() {
    let dir = project();
    let exports = MANIFEST.split_once("[[modules]]").unwrap().1;
    let upper = exports
        .replace("\"fourier\"", "\"Fourier\"")
        .replace("fourier.qli", "identity.qli");
    let register_alias = upper.replace("\"Fourier\"", "\"Register\"");
    fs::write(
        dir.path().join("Qsh.toml"),
        format!("{MANIFEST}\n[[modules]]{upper}\n[[modules]]{register_alias}"),
    )
    .unwrap();
    fs::write(
        dir.path().join("modules/identity.qli"),
        "pub unitary fn forward[const n: Nat](q: Q<Bits<n>>) -> Q<Bits<n>> { q }\n",
    )
    .unwrap();
    let linked = success(
        qsh(&batch(
            dir.path(),
            &format!(
                "{MODULE_JOB}qprepare 2 | Fourier::forward | Register::forward | qmeasure | qrun\n"
            ),
        ))
        // Exercises in-memory linking even on a case-sensitive filesystem.
        .env("TMPDIR", dir.path().join("modules/identity.qli"))
        .output()
        .unwrap(),
    );
    let direct = success(
        qsh(&batch(
            dir.path(),
            &format!("{BUILTIN_JOB}qprepare 2 | qmeasure | qrun\n"),
        ))
        .output()
        .unwrap(),
    );
    assert_eq!(linked, direct);
}

#[test]
#[ignore = "requires Qleisli 0.3.1's native checker"]
fn ambiguous_module_body_error_points_to_qrun_and_the_qli_location() {
    let dir = project();
    let manifest = MANIFEST
        .replace("name = \"fourier\"", "name = \"gates\"")
        .replace("name = \"forward\"", "name = \"identity\"");
    let export = manifest.split_once("[[modules.exports]]").unwrap().1;
    let fine_phase = export.replace("name = \"identity\"", "name = \"fine_phase\"");
    fs::write(
        dir.path().join("Qsh.toml"),
        format!("{manifest}\n[[modules.exports]]{fine_phase}"),
    )
    .unwrap();
    let source = dir.path().join("modules/fourier.qli");
    fs::write(
        &source,
        r#"pub unitary fn identity[const n: Nat](q: Q<Bits<n>>) -> Q<Bits<n>> { q }

pub unitary fn fine_phase[const n: Nat](q: Q<Bits<n>>) -> Q<Bits<n>> requires n >= 1 {
    let (bit, rest) = take_bit[n, 0](q);
    put_bit[n, 0](phase[1, 4](bit), rest)
}
"#,
    )
    .unwrap();
    let pipeline = "qprepare 2 | gates::identity | gates::fine_phase | qmeasure | qrun";
    let path = batch(dir.path(), &format!("{BUILTIN_JOB}{pipeline}\n"));
    let column = pipeline.find("qrun").unwrap() + 1;
    let error = failure(qsh(&path).output().unwrap());
    assert!(
        error.starts_with(&format!("{}:2:{column}:", path.display())),
        "{error}"
    );
    assert!(error.contains("Raw"), "{error}");
    let source = source.canonicalize().unwrap();
    assert!(
        error.contains(&format!("({}:5:19)", source.display())),
        "{error}"
    );
}
