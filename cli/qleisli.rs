use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};

use qleisli::edition::Edition;
use qleisli::frontend::diagnostic::{Diagnostic as SourceDiagnostic, SourceLocation};
use qleisli::frontend::parser::parse_module;
use qleisli::frontend::project::{ModuleOrigin, Project, SourceModule, SourcePolicy, bundled_std};
use qleisli::interchange::native::{AcceptedProgram, CoefficientParadigm, Kernel};
use qleisli::sim::{SimulationLimits, run_closed};

use crate::abi::{Registry, Role};
use crate::batch::{Diagnostic, Job, Position, RegisterLimits};
use crate::ir::{Operation, TypedIr};
use crate::modules::Modules;

// Above 11 qubits the register helpers exceed the project expansion budget.
// Wider QFTs need phases outside the multiples of 1/8 supported by Raw.
pub(crate) const REGISTER_LIMITS: RegisterLimits = RegisterLimits {
    preparation: 11,
    qft: 3,
};

const REGISTER: &str = include_str!("../src/register.qli");
const PROJECT_ROOT: &str = "<qsh>";

pub(crate) struct VerifiedJob {
    program: AcceptedProgram,
    position: Position,
}

pub(crate) fn verify_batch(
    jobs: Vec<Job>,
    modules: &Modules,
) -> Result<Vec<VerifiedJob>, Diagnostic> {
    let Some(first) = jobs.first() else {
        return Ok(Vec::new());
    };
    let kernel = Kernel::selected(Edition::E2026)
        .map_err(|error| Diagnostic {
            position: first.run_position,
            message: format!("Qleisli {}: {}", error.code, error.message),
        })?
        .with_coefficient_paradigm(CoefficientParadigm::RInfinity);

    jobs.into_iter()
        .map(|job| verify(job, &kernel, modules))
        .collect()
}

fn verify(job: Job, kernel: &Kernel, modules: &Modules) -> Result<VerifiedJob, Diagnostic> {
    let source = lower(&job.ir, modules.registry());
    let root = Path::new(PROJECT_ROOT);
    let main_path = root.join("main.qli");
    let report = |error| source_error(error, &job, &source, &main_path, modules);
    let project = linked_project(root, &main_path, &source, modules).map_err(report)?;
    let program = project
        .compile_with_related(kernel)
        .map_err(|failure| report(failure.diagnostic))?;

    Ok(VerifiedJob {
        program,
        position: job.run_position,
    })
}

fn linked_project(
    root: &Path,
    main_path: &Path,
    source: &LoweredSource,
    modules: &Modules,
) -> Result<Project, SourceDiagnostic> {
    let std = bundled_std()?;
    let local = [
        ("main", main_path.to_owned(), source.text.as_str()),
        ("register", root.join("register.qli"), REGISTER),
    ];
    let registered = modules
        .sources()
        .enumerate()
        .filter(|_| !source.wrappers.is_empty())
        .map(|(index, (name, module))| (name, module_path(root, index), module.text.as_ref()));
    // Link by the case-sensitive Qleisli name. The virtual paths only identify
    // diagnostics, including when multiple registrations share one source file.
    let bundled = std.modules().map(|(name, text)| {
        let path = Path::new("<bundled>").join(format!("{}.qli", name.replace("::", "/")));
        ((name, path, text), ModuleOrigin::Bundled)
    });
    let inputs = local
        .into_iter()
        .chain(registered)
        .map(|input| (input, ModuleOrigin::Local))
        .chain(bundled);

    let mut total_bytes = 0;
    let mut copied_identifiers = 0;
    let mut copied_bytes = 0;
    let mut project_modules = BTreeMap::new();
    for ((name, path, text), origin) in inputs {
        total_bytes += text.len() as u64;
        if let SourcePolicy::Bounded {
            source_bytes,
            project_bytes,
        } = SourcePolicy::default()
        {
            let message = if text.len() as u64 > source_bytes {
                Some(format!("source exceeds {source_bytes}-byte file limit"))
            } else if total_bytes > project_bytes {
                Some(format!(
                    "project exceeds {project_bytes}-byte aggregate limit"
                ))
            } else {
                None
            };
            if let Some(message) = message {
                return Err(SourceDiagnostic {
                    code: "limit",
                    message,
                    primary: None,
                    counterexample: None,
                    boundary: None,
                });
            }
        }
        let ast = parse_module(text).map_err(|error| SourceDiagnostic {
            code: "parse",
            message: format!("parse error: {}", error.message),
            primary: SourceLocation::from_span(&path, text, error.span),
            counterexample: None,
            boundary: None,
        })?;
        // Qleisli limits grouped import expansion while parsing each source.
        // Bound retained copies across the whole in-memory project as well.
        let mut import_spans = HashSet::new();
        for ident in ast.uses.iter().flat_map(|usage| &usage.path) {
            if import_spans.insert(ident.span) {
                continue;
            }
            copied_identifiers += 1;
            copied_bytes += ident.text.len();
            if copied_identifiers > 65_536 || copied_bytes > 1_048_576 {
                return Err(SourceDiagnostic {
                    code: "limit",
                    message: "project grouped import expansion exceeds its budget".into(),
                    primary: SourceLocation::from_span(&path, text, ident.span),
                    counterexample: None,
                    boundary: None,
                });
            }
        }
        project_modules.insert(
            name.to_owned(),
            SourceModule {
                name: name.to_owned(),
                path,
                source: text.to_owned(),
                ast,
                imports: BTreeMap::new(),
                origin,
            },
        );
    }
    Ok(Project::from_modules(
        root.to_owned(),
        project_modules,
        Edition::E2026,
    ))
}

fn module_path(root: &Path, index: usize) -> PathBuf {
    root.join(format!("module-{index}.qli"))
}

impl VerifiedJob {
    pub(crate) fn position(&self) -> Position {
        self.position
    }

    pub(crate) fn run(self) -> Result<String, Diagnostic> {
        let distribution =
            run_closed(&self.program, SimulationLimits::default()).map_err(|error| Diagnostic {
                position: self.position,
                message: format!("`qrun` failed: {error}"),
            })?;
        let mut output = String::new();
        for (bits, probability) in distribution {
            let label: String = bits
                .into_iter()
                .map(|bit| if bit { '1' } else { '0' })
                .collect();
            writeln!(output, "{label}: {probability:.12e}").expect("writing to a String");
        }
        Ok(output)
    }
}

struct LoweredSource {
    text: String,
    first_instruction_line: usize,
    wrappers: Vec<(Range<usize>, usize)>,
}

fn source_error(
    error: SourceDiagnostic,
    job: &Job,
    source: &LoweredSource,
    main_path: &Path,
    modules: &Modules,
) -> Diagnostic {
    let mut position = job.run_position;
    let mut message = format!("Qleisli {}: {}", error.code, error.message);
    if let Some(location) = error.primary {
        if location.path == main_path {
            let index = source
                .wrappers
                .iter()
                .find(|(lines, _)| lines.contains(&location.line))
                .map(|(_, index)| *index)
                .or_else(|| location.line.checked_sub(source.first_instruction_line));
            if let Some(mapped) = index.and_then(|index| job.instruction_positions.get(index)) {
                position = *mapped;
            }
        } else if let Some(root) = main_path.parent() {
            if let Some((index, (_, module))) = modules
                .sources()
                .enumerate()
                .find(|(index, _)| location.path == module_path(root, *index))
            {
                position = module_position(job, index);
                write!(
                    message,
                    " ({}:{}:{})",
                    module.path.display(),
                    location.line,
                    location.column
                )
                .expect("writing to a String");
            }
        }
    }
    Diagnostic { position, message }
}

fn module_position(job: &Job, module: usize) -> Position {
    let mut calls = job
        .ir
        .instructions()
        .iter()
        .zip(&job.instruction_positions)
        .filter_map(|(step, &position)| match step.operation() {
            Operation::Call(call) if call.id().module() == module => Some(position),
            _ => None,
        });
    match (calls.next(), calls.next()) {
        (Some(position), None) => position,
        _ => job.run_position,
    }
}

fn lower(ir: &TypedIr, registry: &Registry) -> LoweredSource {
    let mut text = String::from("use register::{measure_all, prepare_zero};\n");
    if ir
        .instructions()
        .iter()
        .any(|step| step.operation() == Operation::Qft)
    {
        text.push_str("use std::transform::qft;\n");
    }
    let mut wrappers = Vec::new();
    let mut next_line = text.lines().count() + 1;
    for (index, step) in ir.instructions().iter().enumerate() {
        if let Operation::Call(call) = step.operation() {
            let before = text.len();
            let n = step.width();
            let effect = call.effect().keyword();
            let target = registry.symbol(call.id());
            let quantum = format!("Q<Bits<{n}>>");
            let (parameters, arguments) = match call.role() {
                Role::Prepare => (String::new(), ""),
                Role::Transform | Role::Measure => (format!("register: {quantum}"), "register"),
            };
            let result = match call.role() {
                Role::Measure => format!("Bits<{n}>"),
                Role::Prepare | Role::Transform => quantum,
            };
            writeln!(text, "\n{effect} fn qsh_call_{index}({parameters}) -> {result} {{\n    {target}[{n}]({arguments})\n}}").expect("writing to a String");
            let end = next_line + text[before..].lines().count();
            wrappers.push((next_line + 1..end, index));
            next_line = end;
        }
    }
    let effect = ir.effect().keyword();
    writeln!(
        text,
        "\n{effect} fn main() -> Bits<{}> {{",
        ir.result_width()
    )
    .expect("writing to a String");
    let first_instruction_line = text.lines().count() + 1;
    for (index, step) in ir.instructions().iter().enumerate() {
        let n = step.width();
        match step.operation() {
            Operation::PrepareZero(_) => writeln!(text, "    let register = prepare_zero[{n}]();"),
            Operation::Qft => writeln!(text, "    let register = qft[{n}](register);"),
            Operation::MeasureZAll => writeln!(text, "    measure_all[{n}](register)"),
            Operation::Call(call) => match call.role() {
                Role::Prepare => writeln!(text, "    let register = qsh_call_{index}();"),
                Role::Transform => writeln!(text, "    let register = qsh_call_{index}(register);"),
                Role::Measure => writeln!(text, "    qsh_call_{index}(register)"),
            },
        }
        .expect("writing to a String");
    }
    text.push_str("}\n");
    LoweredSource {
        text,
        first_instruction_line,
        wrappers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(source: &str, registry: &Registry) -> Vec<Job> {
        crate::batch::parse(source, REGISTER_LIMITS)
            .unwrap()
            .validate(registry, REGISTER_LIMITS)
            .unwrap()
    }

    #[test]
    fn lowers_operations_and_tracks_their_original_columns() {
        let registry = Registry::default();
        let jobs = compile(
            "# first job\r\n qprepare 2|qft | qft|qmeasure|qrun # twice\r\n\r\nqprepare 1 | qmeasure | qrun",
            &registry,
        );
        let first = lower(&jobs[0].ir, &registry);
        let instructions = first
            .text
            .lines()
            .skip(first.first_instruction_line - 1)
            .take(4)
            .map(str::trim)
            .collect::<Vec<_>>();
        assert_eq!(
            instructions,
            [
                "let register = prepare_zero[2]();",
                "let register = qft[2](register);",
                "let register = qft[2](register);",
                "measure_all[2](register)",
            ]
        );
        assert!(first.text.contains("use std::transform::qft;"));
        assert_eq!(
            jobs[0].instruction_positions,
            [
                Position { line: 2, column: 2 },
                Position {
                    line: 2,
                    column: 13
                },
                Position {
                    line: 2,
                    column: 19
                },
                Position {
                    line: 2,
                    column: 23
                },
            ]
        );
        let second = lower(&jobs[1].ir, &registry);
        assert!(second.text.contains("measure_all[1](register)"));
        assert!(!second.text.contains("qft"));
    }

    #[test]
    fn maps_native_error_locations_to_the_batch() {
        use qleisli::frontend::diagnostic::SourceLocation;

        let modules = Modules::default();
        let jobs = compile("\nqprepare 2 | qft | qmeasure | qrun", modules.registry());
        let job = &jobs[0];
        let source = lower(&job.ir, modules.registry());
        let main_path = Path::new("project/src/main.qli");
        let error_at = |path: &Path| SourceDiagnostic {
            code: "type",
            message: "operation failed".into(),
            primary: Some(SourceLocation {
                path: path.to_owned(),
                span: Default::default(),
                line: source.first_instruction_line + 1,
                column: 5,
            }),
            counterexample: None,
            boundary: None,
        };
        let mapped = source_error(error_at(main_path), job, &source, main_path, &modules);
        assert_eq!(
            mapped.position,
            Position {
                line: 2,
                column: 14
            }
        );
        let bundled = source_error(
            error_at(Path::new("std/transform.qli")),
            job,
            &source,
            main_path,
            &modules,
        );
        assert_eq!(bundled.position, job.run_position);
    }
}
