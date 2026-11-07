//! The compilation context: everything a type needs in order to be understood.
//!
//! A [`ValueTy`](crate::types::ty::ValueTy) names constructors and (once the
//! arena lands) indexes a list of arguments, so understanding one requires two
//! tables: the name table that gives a
//! [`Symbol`](crate::types::symbol::Symbol) its spelling, and the arena that
//! gives a list id its elements. Both live HERE, owned by the compilation, and
//! die with it.
//!
//! # Why a context and not a global
//!
//! A process-global table is wrong for an embeddable language: two compilations
//! would share it, and it would never shrink. It is also wrong for diagnostics,
//! because a `Symbol` cannot print itself — it needs the table that issued it.
//!
//! # Why not a lifetime
//!
//! `ValueTy<'a>` borrowing the arena is self-referential the moment the arena
//! lives in the same structure as the maps that store `ValueTy`: moving that
//! structure invalidates every borrow. A context passed alongside — GHC's
//! `TyCtxt` — avoids both the lifetime and the global.
//!
//! # Shape today
//!
//! Only `names` is populated. `arena` arrives with the copyable-`ValueTy` step;
//! the type is here already so the call sites that will need it are written
//! against a real context rather than a future one.

use crate::types::symbol::{Interner, Symbol};

/// The tables a type is interpreted against.
///
/// [`TypeEnv`] is a FIELD, not a sibling: the environment is one of the tables a
/// type is read against, so the context OWNS it. Call sites take `&TyCtxt` where
/// they took `&TypeEnv`, which is why adding a table later does not add a
/// parameter everywhere.
#[derive(Debug, Default, Clone)]
pub struct TyCtxt {
    /// The name table behind every [`Symbol`].
    pub names: Interner,
    /// The type registry: scalars, data types, classes, instances, signatures.
    pub env: crate::types::ty::TypeEnv,
}

impl TyCtxt {
    /// An empty context.
    pub fn new() -> TyCtxt {
        TyCtxt::default()
    }

    /// A context with the compiler's registry and the implicit imports for
    /// `mode` already loaded.
    pub fn with_builtins_mode(mode: crate::mode::Mode) -> TyCtxt {
        TyCtxt {
            names: Interner::default(),
            env: crate::types::ty::TypeEnv::with_builtins_mode(mode),
        }
    }

    /// Intern `name` in this context's table.
    pub fn intern(&mut self, name: &str) -> Symbol {
        self.names.intern(name)
    }

    /// The spelling of `sym`, or `<unknown N>` for an id from another context.
    pub fn name_of(&self, sym: Symbol) -> String {
        self.names
            .name_of(sym)
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("<unknown {}>", sym.id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_context_owns_its_names() {
        let mut ctxt = TyCtxt::new();
        let list = ctxt.intern("List");
        assert_eq!(ctxt.name_of(list), "List");
    }

    #[test]
    fn a_symbol_from_another_context_names_nothing_here() {
        let mut a = TyCtxt::new();
        let only_here = a.intern("OnlyHere");
        let b = TyCtxt::new();
        assert_eq!(
            b.name_of(only_here),
            format!("<unknown {}>", only_here.id())
        );
    }
}
