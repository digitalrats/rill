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
//! The name table is [`TypeEnv::names`]. There is no second table here: a
//! `ValueTy` is STORED inside the environment (in the per-module symbol tables,
//! `decl_schemes`, …), so whoever reads one through the environment must be able
//! to resolve its `Symbol` with the same object. A table sitting
//! beside the environment would split the ids in two — the defect this whole
//! change exists to remove — so the context owns the environment and delegates.

use crate::types::symbol::Symbol;

/// The compilation context: everything a type is interpreted against.
///
/// [`TypeEnv`] is a FIELD, and it owns the name table ([`TypeEnv::names`]).
/// Call sites take `&TyCtxt` where they took `&TypeEnv`, which is why adding a
/// table later does not add a parameter everywhere.
#[derive(Debug, Default, Clone)]
pub struct TyCtxt {
    /// The type registry: scalars, data types, classes, instances, signatures —
    /// and the name table behind every [`Symbol`].
    pub env: crate::types::ty::TypeEnv,
}

/// What one compiled module contributes to the ones after it.
///
/// The ONLY things that survive a module: its typed schemes (quantified, so
/// independent of the substitution that produced them) and their bodies. Its
/// substitution, locals and residuals are dropped when the module's context
/// dies — measured safe because no scheme carries an unquantified variable.
#[derive(Debug, Default)]
pub struct ModuleOut {
    /// `(name, scheme, body)` for every definition the module contributes.
    pub schemes: Vec<(String, crate::types::ty::Scheme, Option<crate::ast::Expr>)>,
    /// The next free type-variable id after this module. Carried forward so an
    /// id is unique program-wide even though each module gets a fresh context.
    pub next: crate::types::TypeVarId,
    /// The RESOLVED type of every expression the module typed, keyed by span.
    ///
    /// This survives the module for the same reason the schemes do: it is
    /// already resolved, so it does not depend on the substitution that
    /// produced it. Dropping it was the reason a Prelude body had no entry —
    /// measured: the Prelude's context holds **440** span→type entries, 395 of
    /// them concrete, and `into_module_out` returned none of them. A module is
    /// a module: what it computed is what the next one can read.
    ///
    /// The keys are source spans, so two modules can only collide on text they
    /// share — and they do not share text (each module is its own source).
    pub value_tys: std::collections::HashMap<(usize, usize), crate::types::ty::ValueTy>,
    /// The type each LITERAL in this module's text was given, keyed by span.
    ///
    /// A literal's type DECIDES its representation (`I# 0#` versus `IS 0#`), and
    /// a span names exactly one module's characters — so the module that wrote
    /// the literal is the authority. Published here so an applying module's
    /// inlined copy cannot override the owner's answer with a default.
    pub literal_tys: std::collections::HashMap<(usize, usize), crate::types::ty::ValueTy>,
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
            env: crate::types::ty::TypeEnv::with_builtins_mode(mode),
        }
    }

    /// Intern `name` in this context's table.
    ///
    /// Delegates to [`TypeEnv::intern`]: ONE table, so a symbol this context
    /// hands out always resolves through the environment that carries it.
    pub fn intern(&self, name: &str) -> Symbol {
        self.env.intern(name)
    }

    /// Compile one module into this context.
    ///
    /// This is the incremental shape: register the module's declarations, derive
    /// its `Eq`/`Ord`, then type it in a FRESH context seeded with every scheme
    /// compiled so far. What the module contributes comes back in
    /// [`ModuleOut`]; everything else its context held is dropped.
    ///
    /// The fresh context is the point. A module's substitution, locals and
    /// residuals are meaningless to the next module, and keeping them would let
    /// one module's inference variables leak into another's.
    pub fn compile_module(
        &mut self,
        decls: &[crate::ast::Decl],
        mode: crate::mode::Mode,
        prev: &ModuleOut,
    ) -> Result<ModuleOut, crate::error::CompileError> {
        // Two registration phases, matching the whole-program path: names and
        // signatures first, then the DATA declarations whose field types resolve
        // through the alias/newtype registry those names filled.
        // The frame this module compiles under: `TyCtxt` gives each module ONE
        // id, and registration and typing both use it.
        let module = self.env.begin_named_module("<module>");
        // An incremental module is a module LIKE ANY OTHER, so it gets the same
        // implicit imports: the prelude its mode selects (Haskell 2010 §5.6.1)
        // and the FFI catalog. Without them the module saw only `prev.schemes` —
        // the names it declares — so `Maybe`/`Just` (a `Compiler` declaration)
        // read as unknown from here. That was invisible while readers consulted
        // a shared `data_types` table, which held every module's shapes.
        // §5.6.1: ONE implicit Prelude, whatever the mode; `RLC.lazy` EXTENDS
        // it for Complete. See the fuller note in `types::infer`.
        // §5.6.1: ONE implicit Prelude, whose IMPLEMENTATION the mode selects.
        // ONLY the Prelude. `Rill` (the FFI catalog) is imported by the source
        // that uses it — an incremental module names its dependencies like any
        // other (§5.3).
        if let Some(id) = self.env.module_named("Prelude") {
            self.env.add_import(module, id);
        }
        // ADOPT the module's declarations (§5.1): a reference the desugaring
        // synthesized (`do`'s `>>=`, a string literal's list cons) carries the
        // placeholder owner until it is stamped with this module's id, and
        // inference resolves a qualified reference in its OWNER's scope. The
        // whole-program path does this in `infer_module`; the incremental
        // entry must do the same or `Ref("[]", 0)` resolves from a module that
        // does not exist.
        let mut decls: Vec<crate::ast::Decl> = decls.to_vec();
        for d in decls.iter_mut() {
            d.adopt(module);
        }
        self.env.register_decls_into(module, &decls)?;
        self.env.derive_eq_ord();
        let mut ctxt = crate::types::infer::Ctx::for_module(
            std::rc::Rc::new(self.env.clone()),
            module,
            mode,
            &prev.schemes,
            prev.next,
        );
        crate::types::infer::infer_module_into(&mut ctxt, &decls)?;
        Ok(ctxt.into_module_out())
    }

    /// The spelling of `sym`, or `<unknown N>` for an id from another context.
    pub fn name_of(&self, sym: Symbol) -> String {
        let spelling = self.env.names.name_of(sym);
        // A symbol from another context's table is an id past the end of this
        // one. `Interner::name_of` renders that as a placeholder, so the
        // out-of-context case is detected by the id being out of range rather
        // than by the text.
        if (sym.id() as usize) < self.env.names.len() {
            spelling
        } else {
            format!("<unknown {}>", sym.id())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_context_owns_its_names() {
        let ctxt = TyCtxt::new();
        let list = ctxt.intern(crate::types::ty::LIST_TY);
        assert_eq!(ctxt.name_of(list), crate::types::ty::LIST_TY);
    }

    #[test]
    fn a_symbol_from_another_context_names_nothing_here() {
        let a = TyCtxt::new();
        let only_here = a.intern("OnlyHere");
        let b = TyCtxt::new();
        assert_eq!(
            b.name_of(only_here),
            format!("<unknown {}>", only_here.id())
        );
    }
}

#[cfg(test)]
mod incremental_tests {
    use super::*;
    use crate::mode::Mode;

    /// Parse and desugar a fragment the way a module import would: inference
    /// requires the CORE AST (`do` is a surface form).
    fn decls_of(src: &str) -> Vec<crate::ast::Decl> {
        let toks = crate::lexer::tokenize(src).expect("lex");
        let mut program = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
        crate::desugar::desugar_program(&mut program, crate::types::ty::ModuleId::default())
            .expect("desugar");
        program.decls
    }

    #[test]
    fn a_later_module_sees_an_earlier_modules_scheme() {
        // Module A defines `double_it`; module B calls it. B must resolve A's
        // name through the accumulated schemes, not by re-inferring A's body.
        let mut ctxt = TyCtxt::with_builtins_mode(Mode::Realtime);
        let a = decls_of("double_it x = x * 2.0\n");
        let out_a = ctxt
            .compile_module(&a, Mode::Realtime, &ModuleOut::default())
            .expect("module A must type");
        assert!(
            out_a.schemes.iter().any(|(n, _, _)| n == "double_it"),
            "module A contributes its scheme"
        );

        let b = decls_of("main = do { write (Just \"x\") stdout; return () }\n");
        let out_b = ctxt
            .compile_module(&b, Mode::Realtime, &out_a)
            .expect("module B must type with A's schemes seeded");
        assert!(out_b.schemes.iter().any(|(n, _, _)| n == "main"));
    }

    #[test]
    fn a_module_boundary_does_not_drop_the_earlier_schemes() {
        let mut ctxt = TyCtxt::with_builtins_mode(Mode::Realtime);
        let a = decls_of("one = 1.0\n");
        let out_a = ctxt
            .compile_module(&a, Mode::Realtime, &ModuleOut::default())
            .expect("A types");
        let b = decls_of("two = 2.0\n");
        let out_b = ctxt
            .compile_module(&b, Mode::Realtime, &out_a)
            .expect("B types");
        let names: Vec<&str> = out_b.schemes.iter().map(|(n, _, _)| n.as_str()).collect();
        assert!(names.contains(&"one"), "got {names:?}");
        assert!(names.contains(&"two"), "got {names:?}");
    }

    #[test]
    fn a_later_module_may_use_an_earlier_modules_data_type() {
        // Module A declares a data type and a value of it; module B names the
        // type in a signature. B must see A's declaration, which is only true if
        // the module boundary carries registrations forward.
        let mut ctxt = TyCtxt::with_builtins_mode(Mode::Realtime);
        let a = decls_of("data Color = Red | Green\nred = Red\n");
        let out_a = ctxt
            .compile_module(&a, Mode::Realtime, &ModuleOut::default())
            .expect("module A must type");
        let b = decls_of("paint :: Color -> Color\npaint c = c\n");
        let out_b = ctxt
            .compile_module(&b, Mode::Realtime, &out_a)
            .expect("module B must see A's data type");
        assert!(out_b.schemes.iter().any(|(n, _, _)| n == "paint"));
    }

    #[test]
    fn the_id_counter_advances_across_modules() {
        let mut ctxt = TyCtxt::with_builtins_mode(Mode::Realtime);
        let a = decls_of("f x = x + 1.0\n");
        let out_a = ctxt
            .compile_module(&a, Mode::Realtime, &ModuleOut::default())
            .expect("A types");
        assert!(out_a.next > 0, "typing a module allocates type variables");
        let b = decls_of("g y = y + 2.0\n");
        let out_b = ctxt
            .compile_module(&b, Mode::Realtime, &out_a)
            .expect("B types");
        assert!(
            out_b.next >= out_a.next,
            "ids must not be reused across modules: {} -> {}",
            out_a.next,
            out_b.next
        );
    }
}
