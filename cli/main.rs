mod abi;
mod batch;
mod ir;
mod modules;
mod qleisli;

use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "Usage: qsh <batch-file>";

fn main() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let Some(path) = arguments.next() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if arguments.next().is_some() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    if path == "--help" || path == "-h" {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    match run_batch(Path::new(&path)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run_batch(path: &Path) -> Result<(), String> {
    let filename = path.display();
    let input = modules::BatchInput::open(path).map_err(|error| format!("{filename}: {error}"))?;
    let diagnostic = |error: batch::Diagnostic| {
        let batch::Position { line, column } = error.position;
        format!("{filename}:{line}:{column}: {}", error.message)
    };
    let batch = batch::parse(&input.text, qleisli::REGISTER_LIMITS).map_err(diagnostic)?;
    let modules = match batch.first_call {
        Some(position) => modules::Modules::load(&input, qleisli::REGISTER_LIMITS.preparation)
            .map_err(|message| diagnostic(batch::Diagnostic { position, message }))?,
        None => modules::Modules::default(),
    };
    let jobs = batch
        .validate(modules.registry(), qleisli::REGISTER_LIMITS)
        .map_err(diagnostic)?;
    let verified = qleisli::verify_batch(jobs, &modules).map_err(diagnostic)?;

    let mut stdout = io::stdout().lock();
    for job in verified {
        let position = job.position();
        let output = job.run().map_err(diagnostic)?;
        stdout.write_all(output.as_bytes()).map_err(|error| {
            diagnostic(batch::Diagnostic {
                position,
                message: format!("cannot write `qrun` output: {error}"),
            })
        })?;
    }
    Ok(())
}
