//! # rill-lang
//!
//! A Faust-style functional streaming DSL. Compilation is **explicit**: a
//! source program lowers to a pure-code [`Ir`], and a [`WorldState`] holds every
//! piece of runtime state. A world is seated for an IR
//! ([`WorldState::seat`]) and executed by the `(ir, world)` executor.
//!
//! Values are evaluated with [`compile_eval`] + [`test_eval`]; the
//! `main : IO ()` executor is [`compile`] → [`ProgramRunner`]. Runs are
//! repeatable: each [`test_eval`] or [`ProgramRunner::run`] re-seats the world
//! and captures the run's terminal value into [`WorldState::result`], so a
//! `set_param` between runs is observed by the next one. See the crate guide
//! for language details.

#![deny(unsafe_code)]
#![warn(missing_docs)]

pub mod arena;
pub mod ast;
pub mod backend;
/// Element-wise in-place buffer math as scalar loops (LLVM auto-vectorizes).
pub mod buffer_math;
pub mod builtin;
/// Built-in multi-IO signal processors (mixer, EQ, dry/wet).
pub mod builtins;
/// The single desugaring pass: the parser's equation surface (guards,
/// argument patterns, `where`, standalone signatures) to core AST nodes.
pub mod desugar;
pub mod error;
/// FFI factory registry: foreign-declared builtins' Rust implementations.
pub mod ffi;
pub mod ir;
pub mod lexer;
pub mod lower;
pub mod mode;
pub mod parser;
pub mod prelude;
pub mod program;
pub mod program_runner;
pub mod reduce;
pub mod register;
pub mod render;
pub mod serde_def;
/// The `Send` boundary form of a pure value (STM / actor messages).
pub mod shared_value;
/// Software transactional memory: `TVar`, the transaction log, and the store.
pub mod stm;
pub mod types;

#[cfg(feature = "debug")]
pub mod debug;

/// Dictionary planning: the `(class, type)` pairs a program needs and their
/// build order (design §3.7 step 2).
pub mod dicts;

/// The one `(class, method) → kernel` table (design §3.9), shared by lowering
/// and dictionary construction.
pub mod kernels;

/// `Module` ↔ JSON serialization contract.
#[cfg(feature = "serialization")]
pub mod program_serde;

pub use arena::{Arena, ArenaError, ArenaRef, DictSlot, KernelId, ThunkState, Value, ValueKind};
pub use error::{CompileError, Span};
pub use ir::{Ir, ValueFunc, ValueInstr, ValueLayout, ValueTyTag};
pub use program::{WorldConfig, WorldState};
pub use program_runner::{run_on_stack, ProgramRunner};
pub use serde_def::{compile_def, RillLangDef};

pub use builtin::BuiltinKind;

use rill_core::math::Transcendental;

use crate::mode::Mode;

/// Compile a `module Main` source into an [`Ir`] — pure code, no world.
///
/// `mode` is the API default; a `{-# MODE … #-}` pragma in the source wins.
/// Nothing about a world is decided here: the foreign factory registry, the
/// sample rate and the arena policy all belong to whoever BUILDS a world
/// ([`ProgramRunner::new`](crate::ProgramRunner::new) and friends), so this
/// function needs none of them.
///
/// The IR carries the module's declarations and its EXPORTS (Haskell 2010 §5.1:
/// `module Main` exports its `main`). Nothing is checked about `main` here — a
/// source with no `main` is a valid MODULE, and only a runner decides that it
/// cannot be run. The entry contract lives in
/// [`ProgramRunner::new`](crate::ProgramRunner::new), which is where a program
/// is actually executed; [`ProgramRunner::from_source`](crate::ProgramRunner::from_source)
/// is the one call that does both.
///
/// Compiling does not execute the program. To run one:
///
/// ```
/// use rill_lang::{ffi::ForeignRegistry, ProgramRunner, WorldConfig};
///
/// let mut runner = ProgramRunner::<f32, 256>::from_source(
///     r#"main = do { write (Just "hi") stdout; return () };"#,
///     WorldConfig {
///         ffi: Some(ForeignRegistry::new()),
///         ..Default::default()
///     },
/// )
/// .unwrap();
/// runner.run().unwrap();
/// assert_eq!(runner.stdout(), ["hi"]);
/// ```
pub fn compile(src: &str, mode: Mode) -> Result<Ir, CompileError> {
    compile_to_ir(src, mode)
}

/// Compile a value expression against a set of definitions into an [`Ir`].
///
/// This is the compile half of the value-evaluation surface: `expr` is compiled
/// as a fresh entry definition in the context of `decls`. The compiled IR is
/// then run against a caller-owned world with [`test_eval`].
///
/// Compilation is the SAME pipeline as [`compile`]: the source
/// `"{decls}\nentry = ({expr});"` is parsed, inferred and lowered with that
/// declaration as the entry. `main` is not special here:
/// a `main` binding inside `decls` is an ordinary value definition, so
/// `compile_eval::<f32, 256>("main = 42.0", "main * 2.0", …)` evaluates to
/// `Double(84.0)`.
///
/// The scalar type `T` and block size `BUF` name the world the expression is
/// meant to be run in; the emitted IR is scalar-type and block-size agnostic.
pub fn compile_eval<T: Transcendental, const BUF: usize>(
    decls: &str,
    expr: &str,
    mode: Mode,
) -> Result<Ir, CompileError> {
    // The entry of an evaluated expression is `entry` — the name a scaffold
    // uses when it wants a VALUE rather than a program. `main` is reserved for
    // Haskell 2010 §5.1's program entry, whose type MUST be `IO t`; a value
    // expression is not one, so calling it `main` would make every evaluation
    // an entry-contract violation.
    const EVAL_ENTRY: &str = "entry";
    let src = format!("{decls}\n{EVAL_ENTRY} = ({expr});");
    compile_to_ir_entry(&src, mode, EVAL_ENTRY)
}

/// Seat `world` for `ir` and execute the entry fragment once.
///
/// The world assembles its structural tables from the IR's exact layout
/// ([`WorldState::seat`]), resolving every built-in against the registry the
/// world owns and seeding the declared parameter defaults where the world's bag
/// has no value yet. Execution then walks the program's top-level value track
/// once, capturing the result into [`WorldState::result`]; whole-buffer values
/// are copied with [`WorldState::copy_buffer`].
///
/// A run latching a [`ProcessError`](rill_core::traits::ProcessError) (a
/// collection/arena capacity overflow, or a malformed `IO` program) surfaces as
/// `CompileError::Unsupported`.
///
/// ```
/// use rill_lang::{compile_eval, test_eval, ffi::ForeignRegistry, mode::Mode};
/// use rill_lang::program::{WorldConfig, WorldState};
///
/// let ir = compile_eval::<f32, 256>("", "1.0 + 2.0", Mode::Strict).unwrap();
/// let mut world = WorldState::<f32, 256>::new(WorldConfig {
///     ffi: Some(ForeignRegistry::new()),
///     ..Default::default()
/// });
/// test_eval(&ir, &mut world).unwrap();
/// let r = world.result().unwrap();
/// assert_eq!(
///     world.arena().get(r).unwrap(),
///     &rill_lang::arena::Value::Double(3.0)
/// );
/// ```
pub fn test_eval<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
) -> Result<(), CompileError> {
    world.seat(ir)?;
    // The VALUE entry is `entry`, not `main`: Haskell 2010 §5.1 reserves `main`
    // for a program's `IO t` action, and an evaluated expression is not one.
    // `compile_eval` appends exactly this declaration, so asking for it by name
    // is the honest request — `Ir` deliberately does not rank its exports.
    crate::backend::interp::exec_entry(ir, world, "entry")
        .map_err(|e| CompileError::Unsupported(format!("eval run failed: {e}")))
}

/// Resolve the effective evaluation mode for a parsed program: the file's
/// `{-# MODE ... #-}` pragma wins; the API-supplied mode is the default only
/// when the file carries no pragma.
fn apply_api_mode(program: &mut crate::ast::Module, api_mode: Mode) {
    if !program.mode_explicit {
        program.mode = api_mode;
    }
}

/// The shared source-compile pipeline: tokenize → parse → resource extraction
/// → mode resolution → desugar → infer → reduce → lower. The effective mode
/// (pragma or API key) is threaded onto the
/// [`TypedProgram`](types::infer::TypedProgram).
///
/// `entry` names the definition whose value is the program's single result
/// (the executable path uses `"main"`; [`compile_eval`] uses an internal
/// marker).
fn compile_to_ir(src: &str, mode: Mode) -> Result<Ir, CompileError> {
    compile_to_ir_entry(src, mode, "main")
}

/// Like [`compile_to_ir`], with an explicit entry name.
///
/// The entry def supplies the program's value result (lowering): the whole
/// pipeline treats `main` and [`compile_eval`]'s internal marker identically.
/// `main` is used for the executable path; the marker evaluates a plain value
/// expression as an ordinary binding.
fn compile_to_ir_entry(src: &str, mode: Mode, entry: &str) -> Result<Ir, CompileError> {
    // The requested name IS the module's export — `main` for a program (its
    // only export, Haskell 2010 §5.1), the appended probe for the value
    // surface. A module that does NOT declare it is still a legal module (GHC
    // 9.10.3: `module Foo where x = 1.0` compiles), so the name is exported
    // only when the module actually declares it. Demanding its presence here
    // would be the COMPILER enforcing an execution requirement: "this module
    // cannot be run" belongs to the runner
    // ([`ProgramRunner::new`](crate::ProgramRunner::new)), exactly like the
    // `main :: IO t` type rule next to it.
    let tokens = lexer::tokenize(src)?;
    let program = parser::parse(&tokens, src.as_bytes())?;
    let mut program = program;
    apply_api_mode(&mut program, mode);
    // The ONE place the parser's equation surface becomes core AST nodes:
    // guard alternatives and equation sets become `Expr::Match`, argument
    // patterns a chain of matches over the formal parameters, `where` an
    // `Expr::Let` around the body, and standalone signatures are attached to
    // their bindings. Inference and lowering therefore never see the surface
    // forms — System FC makes `case` the only branching form, so the type
    // checker needs no knowledge of them.
    desugar::desugar_program(&mut program)?;
    let mut typed = types::infer::infer_program_with_entry(&program, program.mode)?;
    typed.program = reduce::reduce_with_cafs_mode(&typed.program, &typed.cafs, typed.mode);
    // The reducer rewrites the MERGED list, so the module's own declarations
    // must be taken from the reduced program or lowering would see the
    // pre-reduction bodies (a different, partially-applied shape). Measured:
    // `at a i = a ! i; g = at; main = … g …` lowers only from the reduced form
    // and raised "`main` has no standalone lowering" from the stale one.
    typed.main_decls = typed
        .main_decls
        .iter()
        .filter_map(|d| {
            typed
                .program
                .decls
                .iter()
                .find(|p| {
                    p.name() == d.name() && std::mem::discriminant(*p) == std::mem::discriminant(d)
                })
                .cloned()
        })
        .collect();
    let exports: Vec<String> = typed
        .program
        .decls
        .iter()
        .filter(|d| matches!(d, crate::ast::Decl::Eval { .. }) && d.name() == entry)
        .map(|d| d.name().to_string())
        .collect();
    lower::lower_with_cafs_mode_exports(&typed, &typed.cafs, typed.mode, &exports)
}

#[cfg(test)]
mod ir_tests {
    use super::*;

    #[test]
    fn public_compile_rejects_recursive_caf() {
        // a = a -> graceful CompileError, not stack overflow
        let res = compile_to_ir("a = a; main = a", crate::mode::Mode::Strict);
        assert!(res.is_err());
    }

    #[test]
    fn closed_caf_compiles() {
        // A closed CAF (`osc`, 0 parameters) referenced from the value model
        // compiles. The value itself is an ordinary first-class value: `sine`
        // produces a `FixedBuffer Double`, so `osc * 1.0` is the Buffer's
        // `Num` instance applied to a whole buffer, exactly like `1.0 * 1.0`.
        //
        // `Ir::builtins` is NOT the question this asserts: that catalogue holds
        // the FFI block specs (a foreign function reached as a first-class
        // arrow, `BuiltinKind::Block`), and a built-in generator like `sine` is
        // lowered to its own value block instead — measured, `ir.builtins` is
        // empty for this program while the expression still evaluates. The
        // observable contract is that the program COMPILES and RESOLVES to a
        // single value, so the assertion is on the declared track.
        let ir = compile_to_ir(
            "module Test where\nosc = sine 440.0 1.0 0.0; entry = osc * 1.0;",
            crate::mode::Mode::Strict,
        )
        .unwrap();
        assert!(
            ir.decls.iter().any(|d| d.name == "osc"),
            "the closed CAF must have a lowered track: {:?}",
            ir.decls.iter().map(|d| d.name.clone()).collect::<Vec<_>>()
        );
        assert!(
            ir.decls.iter().any(|d| d.name == "entry"),
            "the entry must have a lowered track: {:?}",
            ir.decls.iter().map(|d| d.name.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn lang_chiptune_ir_structure() {
        let src = r"module Test where
entry = lofi 8 44100 0.75 1.0 1 0 1 (ay38910 1750000.0 1.0);";
        let tokens = lexer::tokenize(src).unwrap();
        let program = parser::parse(&tokens, src.as_bytes()).unwrap();
        let mut typed = types::infer::infer_program_with(&program, program.mode).unwrap();
        typed.program = reduce::reduce(&typed.program);
        let ir = lower::lower_with(&typed).unwrap();
        // The entry lowers to the `IO t` ACTION it denotes; `result_reg` names
        // that action's register, and the runner DISCARDS the action's payload
        // (`t` is free — Haskell 2010 §5.1). So a program produces no result
        // value of its own, only the action, and the registers are where that
        // action and its operands live.
        assert!(
            ir.num_value_regs > 0,
            "the entry's IO action must have been lowered"
        );
        // Each block call is instantiated in a callable fragment of the value
        // track (the block arguments are curried closures), so the foreign
        // call lives in one of the program's fragments rather than the main
        // value block.
        assert!(
            ir.entry_track()
                .map(|t| t.value_blocks.as_slice())
                .unwrap_or(&[])
                .iter()
                .chain(ir.fragments.iter().flat_map(|f| &f.value_blocks))
                .flat_map(|b| &b.instrs)
                .any(|i| matches!(i, ir::ValueInstr::ValueCallForeign { .. })),
            "the block calls must instantiate their foreign builtins"
        );
        assert_eq!(
            ir.builtins
                .iter()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>(),
            vec!["ay38910", "lofi"]
        );
    }

    #[test]
    fn complete_mode_is_carried_to_typed_program() {
        let tokens =
            lexer::tokenize("{-# MODE complete #-}\nmodule Test where\nentry = 1.0").unwrap();
        let program = parser::parse(
            &tokens,
            "{-# MODE complete #-}\nmodule Test where\nentry = 1.0".as_bytes(),
        )
        .unwrap();
        let typed = types::infer::infer_module(&program, crate::mode::Mode::Complete).unwrap();
        assert_eq!(typed.mode, crate::mode::Mode::Complete);
    }

    #[test]
    fn api_mode_is_default_when_no_pragma() {
        let tokens = lexer::tokenize("main = 1.0").unwrap();
        let mut program = parser::parse(&tokens, "main = 1.0".as_bytes()).unwrap();
        apply_api_mode(&mut program, crate::mode::Mode::Complete);
        assert_eq!(program.mode, crate::mode::Mode::Complete);
        assert!(!program.mode_explicit);
    }

    #[test]
    fn pragma_wins_over_api_mode() {
        let tokens = lexer::tokenize("{-# MODE complete #-}\nmain = 1.0").unwrap();
        let mut program =
            parser::parse(&tokens, "{-# MODE complete #-}\nmain = 1.0".as_bytes()).unwrap();
        assert!(program.mode_explicit);
        apply_api_mode(&mut program, crate::mode::Mode::Strict);
        assert_eq!(program.mode, crate::mode::Mode::Complete);
    }

    #[test]
    fn complete_mode_compiles() {
        // The subject is the MODE, so the module must be one a scalar `main`
        // is legal in: a headerless file is `Main`, whose `main` owes `IO t`
        // (GHC 9.10.3 measures `main = 1.0` there as `No instance for
        // 'Fractional (IO t0)'`). Naming the module keeps the mode the only
        // variable under test.
        let res = compile_to_ir(
            "module Test where\nentry = 1.0",
            crate::mode::Mode::Complete,
        );
        assert!(res.is_ok());
    }

    #[test]
    fn pragma_flows_through_compile_pipeline() {
        let res = compile_to_ir(
            "{-# MODE complete #-}\nmodule Test where\nentry = 1.0",
            crate::mode::Mode::Strict,
        );
        assert!(res.is_ok());
    }
}
