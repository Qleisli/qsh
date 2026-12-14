use std::fmt;
use std::num::NonZeroU32;

use crate::abi::{Call, Effect, Role};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Operation {
    PrepareZero(NonZeroU32),
    Qft,
    MeasureZAll,
    Call(Call),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Port {
    Empty,
    Quantum(NonZeroU32),
    Classical(NonZeroU32),
}

impl Port {
    fn width(self) -> Option<NonZeroU32> {
        match self {
            Self::Empty => None,
            Self::Quantum(n) | Self::Classical(n) => Some(n),
        }
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("no input"),
            Self::Quantum(n) => write!(f, "Q<Bits<{n}>>"),
            Self::Classical(n) => write!(f, "Bits<{n}>"),
        }
    }
}

impl Operation {
    fn effect(self) -> Effect {
        match self {
            Self::PrepareZero(_) => Effect::Isometry,
            Self::Qft => Effect::Unitary,
            Self::MeasureZAll => Effect::Observe,
            Self::Call(call) => call.effect(),
        }
    }

    fn role(self) -> Role {
        match self {
            Self::PrepareZero(_) => Role::Prepare,
            Self::Qft => Role::Transform,
            Self::MeasureZAll => Role::Measure,
            Self::Call(call) => call.role(),
        }
    }

    fn preparation_width(self) -> NonZeroU32 {
        match self {
            Self::PrepareZero(n) => n,
            Self::Call(call) => call
                .preparation_width()
                .expect("a preparation takes a width"),
            _ => unreachable!("only preparations take a width"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Instruction {
    operation: Operation,
    input: Port,
    output: Port,
}

impl Instruction {
    pub(crate) fn operation(&self) -> Operation {
        self.operation
    }

    pub(crate) fn width(&self) -> u32 {
        self.input
            .width()
            .or_else(|| self.output.width())
            .expect("a typed instruction uses a register")
            .get()
    }
}

/// A closed, typed circuit that returns a classical register.
#[derive(Debug)]
pub(crate) struct TypedIr {
    instructions: Vec<Instruction>,
    result_width: NonZeroU32,
}

impl TypedIr {
    pub(crate) fn instructions(&self) -> &[Instruction] {
        &self.instructions
    }

    pub(crate) fn result_width(&self) -> u32 {
        self.result_width.get()
    }

    pub(crate) fn effect(&self) -> Effect {
        self.instructions
            .iter()
            .map(|instruction| instruction.operation.effect())
            .max()
            .expect("a typed circuit has preparation and measurement")
    }
}

#[derive(Debug)]
pub(crate) enum ConnectionError {
    MissingPreparation,
    RepeatedPreparation {
        command: &'static str,
    },
    TransformAfterMeasurement {
        command: &'static str,
        width: NonZeroU32,
    },
    RepeatedMeasurement,
    MissingMeasurement,
    IncompatibleWidth {
        width: u32,
        min: u32,
        max: u32,
    },
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingPreparation => {
                f.write_str("a pipeline must start with `qprepare N` or a module preparation")
            }
            Self::RepeatedPreparation { command } => {
                write!(f, "`{command}` creates a register and must be first")
            }
            Self::TransformAfterMeasurement { command, width } => write!(
                f,
                "`{command}` expects a quantum register ({}), but measurement produces classical bits ({})",
                Port::Quantum(*width),
                Port::Classical(*width)
            ),
            Self::RepeatedMeasurement => f.write_str("the quantum register is already measured"),
            Self::MissingMeasurement => {
                f.write_str("`qrun` requires a preceding `qmeasure` or a module measurement")
            }
            Self::IncompatibleWidth { width, min, max } => write!(
                f,
                "qubit count {width} is outside the ABI range {min}..={max}"
            ),
        }
    }
}

#[derive(Default)]
pub(crate) struct Validator {
    instructions: Vec<Instruction>,
}

impl Validator {
    pub(crate) fn output(&self) -> Port {
        self.instructions
            .last()
            .map_or(Port::Empty, |step| step.output)
    }

    pub(crate) fn push(&mut self, operation: Operation) -> Result<&Instruction, ConnectionError> {
        let input = self.output();
        let output = match (operation.role(), input) {
            (Role::Prepare, Port::Empty) => Port::Quantum(operation.preparation_width()),
            (Role::Prepare, _) => {
                let command = if matches!(operation, Operation::PrepareZero(_)) {
                    "qprepare"
                } else {
                    "prepare"
                };
                return Err(ConnectionError::RepeatedPreparation { command });
            }
            (_, Port::Empty) => return Err(ConnectionError::MissingPreparation),
            (Role::Transform, Port::Quantum(n)) => Port::Quantum(n),
            (Role::Measure, Port::Quantum(n)) => Port::Classical(n),
            (Role::Transform, Port::Classical(width)) => {
                let command = if operation == Operation::Qft {
                    "qft"
                } else {
                    "transform"
                };
                return Err(ConnectionError::TransformAfterMeasurement { command, width });
            }
            (Role::Measure, Port::Classical(_)) => {
                return Err(ConnectionError::RepeatedMeasurement);
            }
        };
        if let Operation::Call(call) = operation {
            let width = output.width().expect("operation returns a register").get();
            let allowed = call.widths();
            if !allowed.contains(&width) {
                return Err(ConnectionError::IncompatibleWidth {
                    width,
                    min: *allowed.start(),
                    max: *allowed.end(),
                });
            }
        }
        self.instructions.push(Instruction {
            operation,
            input,
            output,
        });
        Ok(self.instructions.last().expect("just pushed"))
    }

    pub(crate) fn finish(self) -> Result<TypedIr, ConnectionError> {
        match self.output() {
            Port::Empty => Err(ConnectionError::MissingPreparation),
            Port::Quantum(_) => Err(ConnectionError::MissingMeasurement),
            Port::Classical(result_width) => Ok(TypedIr {
                instructions: self.instructions,
                result_width,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_ports_and_joins_operation_effects() {
        let width = NonZeroU32::new(2).unwrap();
        let mut validator = Validator::default();
        let operations = [
            Operation::PrepareZero(width),
            Operation::Qft,
            Operation::MeasureZAll,
        ];
        for op in operations {
            validator.push(op).unwrap();
        }
        let ir = validator.finish().unwrap();
        let ports: Vec<_> = ir
            .instructions()
            .iter()
            .map(|step| (step.input, step.output))
            .collect();
        assert_eq!(
            ports,
            [
                (Port::Empty, Port::Quantum(width)),
                (Port::Quantum(width), Port::Quantum(width)),
                (Port::Quantum(width), Port::Classical(width)),
            ]
        );
        assert_eq!(
            operations.map(Operation::effect),
            [Effect::Isometry, Effect::Unitary, Effect::Observe]
        );
        assert_eq!(ir.result_width(), 2);
        assert_eq!(ir.effect(), Effect::Observe);
    }
}
