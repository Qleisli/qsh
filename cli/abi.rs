use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;
use std::ops::RangeInclusive;

use qleisli::frontend::lexer::{TokenKind, lex};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    Prepare,
    Transform,
    Measure,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Effect {
    Unitary,
    Isometry,
    Observe,
}

impl Effect {
    pub(crate) fn keyword(self) -> &'static str {
        match self {
            Self::Unitary => "unitary",
            Self::Isometry => "isometry",
            Self::Observe => "observe",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct ExportDeclaration {
    name: String,
    role: Role,
    effect: Effect,
    min_qubits: u32,
    max_qubits: u32,
}

pub(crate) struct ModuleDeclaration {
    pub(crate) name: String,
    pub(crate) exports: Vec<ExportDeclaration>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Symbol<'a> {
    module: &'a str,
    function: &'a str,
}

impl<'a> Symbol<'a> {
    pub(crate) fn parse(name: &'a str) -> Result<Self, String> {
        if let Some((module, function)) = name.split_once("::") {
            if identifier(module) && identifier(function) {
                return Ok(Self { module, function });
            }
        }
        Err(format!(
            "invalid qualified command {name:?}; expected `module::function`"
        ))
    }
}

impl fmt::Display for Symbol<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}::{}", self.module, self.function)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ExportId {
    module: usize,
    function: usize,
}

impl ExportId {
    pub(crate) fn module(self) -> usize {
        self.module
    }
}

/// A resolved export with its argument checked, still subject to port and width checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Call {
    id: ExportId,
    role: Role,
    effect: Effect,
    preparation_width: Option<NonZeroU32>,
    min_qubits: u32,
    max_qubits: u32,
}

impl Call {
    pub(crate) fn id(self) -> ExportId {
        self.id
    }

    pub(crate) fn role(self) -> Role {
        self.role
    }

    pub(crate) fn effect(self) -> Effect {
        self.effect
    }

    pub(crate) fn preparation_width(self) -> Option<NonZeroU32> {
        self.preparation_width
    }

    pub(crate) fn widths(&self) -> RangeInclusive<u32> {
        self.min_qubits..=self.max_qubits
    }
}

#[derive(Default)]
pub(crate) struct Registry {
    modules: Vec<ModuleDeclaration>,
}

impl Registry {
    pub(crate) fn new(
        version: u32,
        modules: Vec<ModuleDeclaration>,
        max_width: u32,
    ) -> Result<Self, String> {
        if version != 1 {
            return Err(format!(
                "unsupported quantum ABI version {version}; expected 1"
            ));
        }

        let mut seen_modules = BTreeSet::new();
        for module in &modules {
            let name = module.name.as_str();
            if !identifier(name) {
                return Err(format!("invalid module name {name:?}"));
            }
            if matches!(name, "std" | "main" | "register") {
                return Err(format!("reserved module name {name:?}"));
            }
            if !seen_modules.insert(name) {
                return Err(format!("duplicate module {name:?}"));
            }

            let mut seen_exports = BTreeSet::new();
            for export in &module.exports {
                let symbol = Symbol {
                    module: name,
                    function: &export.name,
                };
                if !identifier(&export.name) {
                    return Err(format!(
                        "invalid export name {:?} in module {name:?}",
                        export.name
                    ));
                }
                if !seen_exports.insert(export.name.as_str()) {
                    return Err(format!("duplicate export `{symbol}`"));
                }
                let valid_effect = matches!(
                    (export.role, export.effect),
                    (Role::Prepare, Effect::Isometry)
                        | (Role::Transform, Effect::Unitary | Effect::Isometry)
                        | (Role::Measure, Effect::Observe)
                );
                if !valid_effect {
                    return Err(format!(
                        "invalid effect `{}` for {:?} export `{symbol}`",
                        export.effect.keyword(),
                        export.role
                    ));
                }
                if export.min_qubits == 0
                    || export.min_qubits > export.max_qubits
                    || export.max_qubits > max_width
                {
                    return Err(format!(
                        "invalid width range for `{symbol}`; expected 1 <= min-qubits <= max-qubits <= {max_width}"
                    ));
                }
            }
        }
        Ok(Self { modules })
    }

    pub(crate) fn bind(&self, symbol: Symbol<'_>, argument: Option<&str>) -> Result<Call, String> {
        let (module, declaration) = self
            .modules
            .iter()
            .enumerate()
            .find(|(_, declaration)| declaration.name == symbol.module)
            .ok_or_else(|| format!("unknown module `{}` in `{symbol}`", symbol.module))?;
        let (function, export) = declaration
            .exports
            .iter()
            .enumerate()
            .find(|(_, export)| export.name == symbol.function)
            .ok_or_else(|| format!("unknown export `{symbol}`"))?;
        let preparation_width = match (export.role, argument) {
            (Role::Prepare, Some(argument)) => Some(
                decimal_width(argument)
                    .ok_or_else(|| format!("`{symbol}` requires a positive decimal qubit count"))?,
            ),
            (Role::Prepare, None) => {
                return Err(format!("expected `{symbol} N` with one qubit count"));
            }
            (_, Some(_)) => return Err(format!("`{symbol}` takes no arguments")),
            (_, None) => None,
        };
        Ok(Call {
            id: ExportId { module, function },
            role: export.role,
            effect: export.effect,
            preparation_width,
            min_qubits: export.min_qubits,
            max_qubits: export.max_qubits,
        })
    }

    pub(crate) fn symbol(&self, id: ExportId) -> Symbol<'_> {
        let module = &self.modules[id.module];
        Symbol {
            module: &module.name,
            function: &module.exports[id.function].name,
        }
    }

    pub(crate) fn module_names(&self) -> impl Iterator<Item = &str> {
        self.modules.iter().map(|module| module.name.as_str())
    }
}

pub(crate) fn decimal_width(text: &str) -> Option<NonZeroU32> {
    text.parse::<NonZeroU32>()
        .ok()
        .filter(|_| text.bytes().all(|byte| byte.is_ascii_digit()))
}

fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_' && name.len() > 1)
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && lex(name).is_ok_and(|tokens| {
            matches!(tokens.as_slice(), [word, end]
            if matches!(&word.kind, TokenKind::Ident(value) if value == name)
                && end.kind == TokenKind::Eof)
        })
}
