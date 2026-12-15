//! The unified registry of compiler-supplied modules.
//!
//! A module is one entity whether its declarations are assembled in Rust
//! (`RLC.prim`, `RLC.base`, `RLC.Internal.ST`) or parsed from embedded text.
//! This table is the ONLY list of such modules: name, source, importability and
//! whether the module receives the implicit `Prelude` import (Haskell 2010
//! §5.6.1) are stated together here.

use crate::mode::Mode;
use crate::types::ty::{
    prelude_sections, ARROW, BUILTIN_FOREIGN_DECLS, DATA_ARRAY, DATA_FOLDABLE, DATA_IX,
    RILL_CLASSES, RLC_CLASSES,
};

/// Where a compiler-supplied module's declarations come from.
#[derive(Debug, Clone, Copy)]
pub enum BuiltinSource {
    /// Assembled in Rust by `Compiler::new` / the `ST` family constructors.
    Rust,
    /// One or more embedded source sections, concatenated in order.
    Text(&'static [&'static str]),
}

/// One compiler-supplied module.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinModule {
    /// The module name as an `import` spells it.
    pub name: &'static str,
    /// Where its declarations come from.
    pub source: BuiltinSource,
    /// Whether a program may name this module in an `import` declaration.
    pub importable: bool,
    /// Whether the module receives `import Prelude` implicitly (§5.6.1).
    pub implicit_prelude: bool,
    /// Whether every compilation unit imports this module implicitly.
    pub implicit_for_units: bool,
}

impl BuiltinModule {
    /// The module's text, when it has one.
    pub fn text(&self) -> Option<String> {
        match self.source {
            BuiltinSource::Rust => None,
            BuiltinSource::Text(parts) => Some(parts.concat()),
        }
    }
}

/// Every compiler-supplied module for `mode`, in a deterministic order.
///
/// The order is only a tie-breaker for the dependency graph; compilation itself
/// follows strongly connected components computed from the modules' `import`
/// declarations (see `TypeEnv::compile_builtin_text_modules`).
pub fn builtin_modules(mode: Mode) -> Vec<BuiltinModule> {
    vec![
        BuiltinModule {
            name: crate::types::ty::UNLIFTED_MODULE,
            source: BuiltinSource::Rust,
            importable: false,
            implicit_prelude: false,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: crate::types::ty::INTERNAL_ST_MODULE,
            source: BuiltinSource::Rust,
            importable: false,
            implicit_prelude: false,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: crate::types::ty::COMPILER_MODULE,
            source: BuiltinSource::Rust,
            importable: false,
            implicit_prelude: false,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: "RLC.Classes",
            source: BuiltinSource::Text(&[RLC_CLASSES]),
            importable: false,
            implicit_prelude: false,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: "Data.Foldable",
            source: BuiltinSource::Text(&[DATA_FOLDABLE]),
            importable: true,
            implicit_prelude: false,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: "Prelude",
            source: BuiltinSource::Text(prelude_sections(mode)),
            importable: true,
            implicit_prelude: false,
            implicit_for_units: true,
        },
        BuiltinModule {
            name: "Rill.Classes",
            source: BuiltinSource::Text(&[RILL_CLASSES]),
            importable: true,
            implicit_prelude: true,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: "Rill",
            source: BuiltinSource::Text(&[BUILTIN_FOREIGN_DECLS]),
            importable: true,
            implicit_prelude: true,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: "Data.Array",
            source: BuiltinSource::Text(&[DATA_ARRAY]),
            importable: true,
            implicit_prelude: true,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: "Data.Ix",
            source: BuiltinSource::Text(&[DATA_IX]),
            importable: true,
            implicit_prelude: true,
            implicit_for_units: false,
        },
        BuiltinModule {
            name: "Control.Arrow",
            source: BuiltinSource::Text(&[ARROW]),
            importable: true,
            implicit_prelude: true,
            implicit_for_units: false,
        },
    ]
}
