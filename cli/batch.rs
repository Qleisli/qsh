use crate::abi::{Registry, Symbol, decimal_width};
use crate::ir::{Operation, Port, TypedIr, Validator};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Position {
    pub(crate) line: usize,
    pub(crate) column: usize,
}

#[derive(Debug)]
pub(crate) struct Diagnostic {
    pub(crate) position: Position,
    pub(crate) message: String,
}

#[derive(Debug)]
pub(crate) struct Job {
    pub(crate) ir: TypedIr,
    pub(crate) instruction_positions: Vec<Position>,
    pub(crate) run_position: Position,
}

#[derive(Clone, Copy)]
pub(crate) struct RegisterLimits {
    pub(crate) preparation: u32,
    pub(crate) qft: u32,
}

enum Command<'a> {
    Operation(Operation),
    Call(Symbol<'a>, Option<&'a str>),
    Run,
}

pub(crate) struct ParsedBatch<'a> {
    pipelines: Vec<ParsedPipeline<'a>>,
    pub(crate) first_call: Option<Position>,
}

struct ParsedPipeline<'a> {
    commands: Vec<(Command<'a>, Position)>,
    end: Position,
}

enum Pipeline {
    Open(Validator),
    Closed(TypedIr, Position),
}

pub(crate) fn parse(source: &str, limits: RegisterLimits) -> Result<ParsedBatch<'_>, Diagnostic> {
    let mut pipelines = Vec::new();
    let mut first_call = None;
    for (index, line) in source.lines().enumerate() {
        let code = line.split_once('#').map_or(line, |(code, _)| code);
        if code.trim().is_empty() {
            continue;
        }
        let line = index + 1;
        let mut commands = Vec::new();
        let mut column = 1;
        for segment in code.split('|') {
            let command = segment.trim_start();
            let leading = &segment[..segment.len() - command.len()];
            let position = Position {
                line,
                column: column + leading.chars().count(),
            };
            let command = parse_command(command, limits.preparation)
                .map_err(|message| Diagnostic { position, message })?;
            if matches!(command, Command::Call(_, _)) {
                first_call.get_or_insert(position);
            }
            commands.push((command, position));
            column += segment.chars().count() + 1;
        }
        pipelines.push(ParsedPipeline {
            commands,
            end: Position {
                line,
                column: code.trim_end().chars().count() + 1,
            },
        });
    }
    Ok(ParsedBatch {
        pipelines,
        first_call,
    })
}

impl ParsedBatch<'_> {
    pub(crate) fn validate(
        self,
        registry: &Registry,
        limits: RegisterLimits,
    ) -> Result<Vec<Job>, Diagnostic> {
        self.pipelines
            .into_iter()
            .map(|pipeline| pipeline.validate(registry, limits))
            .collect()
    }
}

impl ParsedPipeline<'_> {
    fn validate(self, registry: &Registry, limits: RegisterLimits) -> Result<Job, Diagnostic> {
        let mut pipeline = Pipeline::Open(Validator::default());
        let mut instruction_positions = Vec::new();
        for (command, position) in self.commands {
            let error = |message| Diagnostic { position, message };
            let Pipeline::Open(mut validator) = pipeline else {
                return Err(error(
                    "`qrun` must be the last command in a pipeline".into(),
                ));
            };
            let (op, symbol) = match command {
                Command::Operation(op) => (op, None),
                Command::Call(symbol, argument) => (
                    Operation::Call(registry.bind(symbol, argument).map_err(error)?),
                    Some(symbol),
                ),
                Command::Run => {
                    pipeline = Pipeline::Closed(
                        validator
                            .finish()
                            .map_err(|cause| error(cause.to_string()))?,
                        position,
                    );
                    continue;
                }
            };
            let instruction = validator.push(op).map_err(|cause| {
                error(match symbol {
                    Some(symbol) => format!("`{symbol}`: {cause}"),
                    None => cause.to_string(),
                })
            })?;
            if op == Operation::Qft && instruction.width() > limits.qft {
                return Err(error(format!(
                    "`qft` supports at most {} qubits with `qleisli run`; got {}",
                    limits.qft,
                    instruction.width()
                )));
            }
            instruction_positions.push(position);
            pipeline = Pipeline::Open(validator);
        }

        let message = match pipeline {
            Pipeline::Closed(ir, run_position) => {
                return Ok(Job {
                    ir,
                    instruction_positions,
                    run_position,
                });
            }
            Pipeline::Open(validator) => match validator.output() {
                Port::Empty => {
                    "expected a pipeline starting with a preparation, such as `qprepare N`"
                }
                Port::Quantum(_) => {
                    "expected a measurement followed by `qrun` to finish the pipeline"
                }
                Port::Classical(_) => "expected `qrun` after measurement",
            },
        };
        Err(Diagnostic {
            position: self.end,
            message: message.into(),
        })
    }
}

fn parse_command(command: &str, max_width: u32) -> Result<Command<'_>, String> {
    let mut words = command.split_whitespace();
    let name = words.next().ok_or("expected a command")?;
    let argument = words.next();
    match (name, argument) {
        ("qprepare", Some(width)) if words.next().is_none() => {
            let qubits = decimal_width(width)
                .filter(|n| n.get() <= max_width)
                .ok_or_else(|| {
                    format!("`qprepare` requires a decimal qubit count from 1 to {max_width}")
                })?;
            Ok(Command::Operation(Operation::PrepareZero(qubits)))
        }
        ("qprepare", _) => Err("expected `qprepare N` with one qubit count".into()),
        ("qft", None) => Ok(Command::Operation(Operation::Qft)),
        ("qmeasure", None) => Ok(Command::Operation(Operation::MeasureZAll)),
        ("qrun", None) => Ok(Command::Run),
        ("qft" | "qmeasure" | "qrun", Some(_)) => Err(format!("`{name}` takes no arguments")),
        _ if name.contains("::") => {
            let symbol = Symbol::parse(name)?;
            if words.next().is_some() {
                return Err(format!("`{symbol}` takes at most one qubit count"));
            }
            Ok(Command::Call(symbol, argument))
        }
        _ => Err(format!("unknown command {name:?}")),
    }
}
