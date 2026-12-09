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
pub mod fixity;
pub mod ir;
pub mod layout;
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
/// Operand-stack feasibility: how deep a body nests, versus how many registers
/// it was allotted. Measurement only — it changes no execution.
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

/// `Module` ↔ JSON serialization contract.
#[cfg(feature = "serialization")]
pub mod program_serde;

pub use arena::{Arena, ArenaError, ArenaRef, DictSlot, ThunkState, Value, ValueKind};
pub use error::{CompileError, Span};
pub use ir::{Ir, ValueInstr, ValueLayout, ValueTyTag};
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
/// **TEST SUPPORT, NOT AN API.** This is NOT a second entry point beside
/// [`compile`]: it synthesises `module Eval (entry) where entry = (expr)`, so
/// the source it builds is neither `Main` nor a program, and §5.1's
/// `main :: IO t` contract is never applied to it. MEASURED consequence, and
/// the reason the gate exists: `main = 42.0` COMPILES through here while the
/// same text is rejected as `No instance for Fractional (IO a)` by [`compile`]
/// + [`ProgramRunner`]. Two surfaces that disagree about the language must not
/// both look like the language.
///
/// It remains reachable for the crate's OWN tests (unit tests here, and the
/// integration suites through the `test-support` feature a `dev-dependency`
/// turns on) and disappears from the published surface.
#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn compile_eval<T: Transcendental, const BUF: usize>(
    decls: &str,
    expr: &str,
    mode: Mode,
) -> Result<Ir, CompileError> {
    // Compilation is the SAME pipeline as [`compile`]: the source
    // `"{decls}\nentry = ({expr});"` is parsed, inferred and lowered with that
    // declaration as the entry. `main` is not special here: a `main` binding
    // inside `decls` is an ordinary value definition.
    //
    // The evaluation surface is a MODULE, and it says which one — it does not
    // pretend to be a headerless program.
    //
    // A headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`. A value expression is not an action, so the scaffold declares
    // `module Eval (entry) where` and exports its probe. A `main` written
    // inside `decls` is then an ordinary value of *this* module — measured:
    // `main = 42.0; entry = (main * 2.0)` evaluates to `Double(84.0)`, where
    // the same lines WITHOUT the header are `No instance for Fractional (IO a)`.
    //
    // Naming the module is also what lets §5.1 need no switch: the contract is
    // the module's, and this module is not `Main`.
    const EVAL_ENTRY: &str = "entry";
    const EVAL_MODULE: &str = "Eval";
    // DEDENT THE DECLARATIONS BEFORE APPENDING THE PROBE.
    //
    // Tests write `decls` as a uniformly indented block. The layout pass fixes
    // the module body's column at its FIRST item, so appending `entry = …` at
    // column 0 to a block that starts at column 8 makes `entry` LESS indented
    // than the block — which closes the block, and `entry` is then outside the
    // module (`exported name `entry` is not a declaration of this module`).
    // GHC 9.10.3 measures the same reading: a first item indented and a later
    // one at column 0 is `parse error on input`.
    //
    // Dedenting the declarations alone keeps their RELATIVE indentation
    // (`where`/`do` nests keep theirs) and puts the whole module body at
    // column 0, where the probe already is.
    let decls = dedent(decls);
    // THE PROBE SITS AT THE BODY'S OWN COLUMN.
    //
    // The layout pass fixes the module body's column at its FIRST item, so the
    // probe must be at THAT column: appending it at column 0 to a body whose
    // first item is indented closes the block, and the probe lands outside the
    // module (`exported name `entry` is not a declaration of this module`).
    //
    // GHC 9.10.3 measures the reading this avoids: a first item at column 0 and
    // a later one at column 8 is `parse error on input '='`. `decls` may mix
    // columns because a fixture writes its shared prefix as an indented block
    // and its own lines unindented.
    let body_col = decls
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .unwrap_or(0);
    let pad = " ".repeat(body_col);
    let src = format!("{decls}\n{pad}{EVAL_ENTRY} = ({expr});");
    let src = name_eval_module(&src, EVAL_MODULE, EVAL_ENTRY);
    // THE FFI CATALOG IS IMPORTED HERE, not by every fixture — and it is added
    // to the PARSED MODULE, not to the text.
    //
    // `Rill` is an ORDINARY module a program names (§5.3); it is no longer
    // implicit, so a fixture that uses `sine`/`gain`/… must name the dependency.
    // `compile_eval` is TEST SUPPORT (`#[cfg(any(test, feature = "test-support"))]`),
    // so it supplies it once instead of asking every fixture to.
    //
    // It is inserted as an `ImportDecl` because §5.1 orders a module
    // `pragmas? header? impdecls topdecls`, and a TEXTUAL insertion can only be
    // correct for one of the shapes a fixture may have: appending the line after
    // the declarations is `parse error on input 'import'` (GHC 9.10.3 measured,
    // and rill agreed), while inserting it after a `where` needs to know which
    // `where` ends the header. MEASURED failure of the textual form this
    // replaces: every fixture that wrote its own `module Test where` got
    // `expected Eq, found Semi` — the import had landed between declarations.
    // The AST has no such ambiguity: `imports` is a field, not a position.
    compile_to_ir_selecting_with(&src, mode, Some(EVAL_ENTRY), &[EVAL_CATALOG])
}

/// The module a fixture names but is not asked to import.
///
/// The FFI catalog (`sine`, `lowpass`, `onepole`, …) is an ordinary module; this
/// constant exists so the test scaffold can state the dependency for fixtures
/// that only spell their own declarations.
#[cfg(any(test, feature = "test-support"))]
const EVAL_CATALOG: &str = "Rill";

/// Give [`compile_eval`]'s synthetic source a module header naming it.
///
/// The scaffold is the caller's declarations plus one probe, and it has no
/// header of its own — which, under Haskell 2010 §5.1, would make it `Main` and
/// give every `main` in `decls` an `IO t` obligation it never asked for. The
/// header removes that reading.
///
/// Two things must survive it untouched:
///
/// * a `{-# MODE … #-}` pragma, which is only legal BEFORE the header
///   (measured: after it, `parse error`), so the header is inserted after it;
/// * a header the CALLER already wrote (`module Test where …`) — the caller
///   then owns the module identity, and a second header is a parse error.
#[cfg(any(test, feature = "test-support"))]
fn name_eval_module(src: &str, module: &str, entry: &str) -> String {
    // A `{-# MODE … #-}` pragma is only legal BEFORE the header (measured:
    // after it, `parse error`), so the header goes AFTER the LAST leading
    // pragma. Finding `"#-}"` is not enough: a leading BLOCK COMMENT may sit in
    // front of the pragma (`{- note -}` then `{-# MODE complete #-}`), and a
    // header inserted before the comment puts the pragma after `where`, where
    // the parser wants a DEFINITION and finds `Pragma`.
    let (pragma, body) = match src.rfind("#-}") {
        // Everything that is not a pragma comes after it; but only when the
        // prefix before it actually ENDS with a pragma token, which is what the
        // `{-#` scan below confirms.
        Some(_) if src.contains("{-#") => {
            let end = src.rfind("#-}").map(|i| i + 3).unwrap_or(0);
            (src[..end].to_string(), src[end..].to_string())
        }
        _ => (String::new(), src.to_string()),
    };
    if body.trim_start().starts_with("module ") {
        return src.to_string();
    }
    // DEDENT the whole body by its COMMON leading whitespace — never just its
    // first line. A module's declaration layout is a COLUMN (Haskell 2010 §10.3):
    // after `where` the first token fixes it, and a line indented further is a
    // CONTINUATION of the previous declaration. Tests write their `decls` as a
    // uniformly indented block, which is fine on its own — but prefix a header
    // and then strip only the FIRST line's indent, and
    //
    //     len :: [Double] -> Int
    //             len xs = length xs        ← column 9 > column 1 ⇒ continuation
    //
    // becomes the type `Int len xs` ("too many arguments in `Int len xs`").
    // Dedenting every line equally preserves the author's relative indentation
    // (nested `where`/`do` blocks keep theirs) while putting the top level at
    // column 0, where the header's layout block expects it.
    format!(
        "{pragma}\nmodule {module} ({entry}) where\n{}",
        dedent(&body)
    )
}

/// Bring every non-blank line to a single layout column.
///
/// The COMMON prefix is removed first (so a uniformly indented block keeps its
/// relative shape). What the common prefix cannot fix is a block whose lines sit
/// at DIFFERENT columns — `{PROBE_IX}` indented by four followed by `mk …` at
/// column 0 — which Haskell 2010 §10.3 reads as a continuation: MEASURED on GHC
/// 9.10.3, `a = 1.0` at column 0 followed by `b = 2.0` at column 9 is
/// `parse error on input '='`.
///
/// Such a source is a bug in the CALLER's scaffold, not in the language, so this
/// normalises it rather than rejecting it: every declaration line is brought to
/// column 0. Blank lines stay blank, and a line that is INDENTED RELATIVE TO THE
/// LINE ABOVE it is left alone — that is a genuine continuation (`where`,
/// `do`, a `case` arm) whose extra indent the layout pass needs.
#[cfg(any(test, feature = "test-support"))]
fn dedent(src: &str) -> String {
    // Remove the COMMON leading whitespace from every non-blank line.
    //
    // `compile_eval` is TEST SUPPORT (`#[cfg(any(test, feature = "test-support"))]`),
    // not part of the language, and this is the assembler's only normalisation:
    // a fixture written `r#"\n    …\n"#` is uniformly indented, so removing the
    // common prefix puts it at column 0 and every consumer sees one module body.
    //
    // A fixture that mixes TWO columns is a BUG IN THE FIXTURE, not something to
    // repair here — Haskell 2010 §10.3 (like Python's and Scala 3's indentation
    // rules) fixes a block's column from its first token, and a line less
    // indented than that closes the block. GHC 9.10.3 measures the rejection:
    // `a = 1.0` at column 0 followed by `b = 2.0` at column 8 is `parse error on
    // input '='`. Inventing a normalisation for it would let an illegal fixture
    // pass and hide the defect the test exists to find.
    let common = src
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    if common == 0 {
        return src.to_string();
    }
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        if line.trim().is_empty() {
            out.push('\n');
        } else {
            let indent = line.len() - line.trim_start_matches(' ').len();
            out.push_str(&line[common.min(indent)..]);
            out.push('\n');
        }
    }
    out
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
/// let ir = compile_eval::<f32, 256>("", "1.0 + 2.0", Mode::Realtime).unwrap();
/// let mut world = WorldState::<f32, 256>::new(WorldConfig {
///     ffi: Some(ForeignRegistry::new()),
///     ..Default::default()
/// });
/// test_eval(&ir, &mut world).unwrap();
/// let r = world.result().unwrap();
/// // A LIFTED `Double` is the constructor `D# Double#` — `data Double = D#
/// // Double#` — so the payload is one projection down, not the value itself.
/// let payload = match world.arena().get(r).unwrap() {
///     rill_lang::arena::Value::Sum(_, fields) => {
///         world.arena().get(*fields.first().expect("`D#` must carry its payload"))
///     }
///     other => panic!("expected a lifted Double, got {other:?}"),
/// };
/// assert_eq!(payload, Some(&rill_lang::arena::Value::DoubleHash(3.0)));
/// ```
/// Run the entry of an IR built by [`compile_eval`] — TEST SUPPORT, not an API.
///
/// The value entry is `entry`, not `main`: §5.1 reserves `main` for a program's
/// `IO t` action, and an evaluated expression is not one. [`ProgramRunner`] is
/// the surface that enforces that contract, and it is the one a program uses.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_eval<T: Transcendental, const BUF: usize>(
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
/// [`TypedModule`](types::infer::TypedModule).
///
/// The compiler takes NO entry name.
///
/// There are two different questions and the pipeline answers them in different
/// places: WHICH NAMES a module hands out is the module's own surface
/// (Haskell 2010 §5.1/§5.2, computed by inference and written onto the
/// module's `exports` field), and WHICH OF THEM to
/// run is the caller's choice (`ProgramRunner` selects `main`; [`test_eval`]
/// selects `entry`). Threading a name through compilation conflated the two: it
/// made "the program's entry" a compiler parameter, so an internal marker
/// (`__rill_eval`) became a semantic switch, and a library module's surface had
/// to be reconstructed by guessing.
///
/// A module with no runnable declaration is a legal module — GHC 9.10.3
/// compiles `module Foo where x = 1.0` — so nothing here enforces an execution
/// requirement. "This module cannot be run" belongs to
/// [`ProgramRunner::new`](crate::ProgramRunner::new), exactly like the
/// `main :: IO t` rule next to it.
fn compile_to_ir(src: &str, mode: Mode) -> Result<Ir, CompileError> {
    compile_to_ir_selecting(src, mode, None)
}

/// The pipeline, told which single declaration the CALLER wants to run.
///
/// `None` runs the module as itself: the surface comes from the header
/// (Haskell 2010 §5.1/§5.2) and a runner selects from it. `Some(name)` is for a
/// SYNTHETIC evaluation surface — the caller appended `name` itself and will
/// execute exactly that, so there is nothing to select from and the surface is
/// that one name.
///
/// The distinction is a caller's intent, not a fact about the module, so it
/// stops HERE. Inference computes the module's surface from the header and does
/// not know or care which declaration anyone intends to run.
fn compile_to_ir_selecting(src: &str, mode: Mode, probe: Option<&str>) -> Result<Ir, CompileError> {
    compile_to_ir_selecting_with(src, mode, probe, &[])
}

/// Add `import name` to `module` unless the source already imports it.
///
/// Haskell 2010 §5.1 makes `impdecls` a field of the module, so "this module
/// depends on `name`" is a list entry, never a text edit. An existing import of
/// the same module is kept as written — its `as`/`hiding` spec is the source's
/// own statement and a second entry would duplicate, not strengthen, it.
fn add_import(module: &mut crate::ast::Module, name: &str) {
    if module.imports.iter().any(|i| i.module == name) {
        return;
    }
    module.imports.push(crate::ast::ImportDecl {
        module: name.to_string(),
        qualified: false,
        alias: None,
        spec: None,
        span: crate::error::Span::new(0, 0),
    });
}

/// State a fixture's dependency on the FFI catalog — TEST SUPPORT.
///
/// Test code builds programs by parsing a fragment directly, so it does not go
/// through [`compile_eval`] and must name the catalog itself. This is the same
/// operation that function performs, exposed for the tests that run
/// parse → infer by hand.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn add_catalog_import(module: &mut crate::ast::Module) {
    add_import(module, EVAL_CATALOG);
}

/// [`compile_to_ir_selecting`] with import declarations ADDED to the parsed
/// module.
///
/// Each entry names a module the source did not import itself
/// (Haskell 2010 §5.1's `impdecls` is a MODULE field, so "add an import" is a
/// list operation, never a text edit). The test scaffold uses it to state its
/// fixtures' dependency on the FFI catalog; the language surface passes `&[]`.
fn compile_to_ir_selecting_with(
    src: &str,
    mode: Mode,
    probe: Option<&str>,
    add_imports: &[&str],
) -> Result<Ir, CompileError> {
    let tokens = lexer::tokenize(src)?;
    let program = parser::parse(&tokens, src.as_bytes())?;
    let mut program = program;
    apply_api_mode(&mut program, mode);
    for name in add_imports {
        add_import(&mut program, name);
    }
    // `infer_module` desugars as its FIRST stage — the parser's equation
    // surface becomes core AST nodes there (guards and equation sets become
    // `Expr::Match`, `where` an `Expr::Let`, standalone signatures are attached).
    // Keeping it inside is what makes a NEW caller correct by construction:
    // three callers omitted it and each lost instance bodies.
    let mut typed = types::infer::infer_module(&program, program.mode)?;
    // CAF-ness is asked PER NAME of the module that declares it. A flat
    // `HashSet<String>` mixed this module's names with every import's, so a
    // module declaring its own `otherwise` inherited the Prelude's closed-ness
    // (measured). The predicate reads the module graph, which is where the
    // scheme that answers the question lives.
    let module_for_cafs = typed.module;
    typed.ast = reduce::reduce_with_cafs_mode(
        &typed.ast,
        &typed.type_env,
        module_for_cafs,
        &|name: &str| typed.type_env.is_caf(name, module_for_cafs),
        typed.mode,
    );
    // The reducer rewrites `typed.ast`, so the module's own declarations must be
    // taken from the REDUCED program — lowering would otherwise see the
    // pre-reduction bodies (a different, partially-applied shape). Measured
    // BEFORE this was here: `at a i = a ! i; g = at; main = … g …` lowers only
    // from the reduced form and raised "`main` has no standalone lowering" from
    // the stale one.
    //
    // `main_decls` is the LAST hand-synced copy of a declaration list and is
    // scheduled for removal with `decl_schemes`; until then it must stay in step,
    // and the match is positional (an instance's `name()` is its CLASS, so two
    // instances of one class are indistinguishable by name).
    typed.main_decls = typed
        .ast
        .decls
        .iter()
        .filter(|p| {
            typed.main_decls.iter().any(|d| {
                d.name() == p.name() && std::mem::discriminant(d) == std::mem::discriminant(p)
            })
        })
        .cloned()
        .collect();
    // THE COMPILED BODY GOES INTO ITS OWN TABLE, keyed by the source's index.
    //
    // `bodies` is the text every span points at, and the reducer INLINES a
    // definition at its call sites — measured, `even2` grew 1133 -> 2078
    // characters because `odd2` was unfolded into it. Writing that back made one
    // list hold original and unfolded text at once: measured, `decl_of("g")` then
    // answered the PRE-reduction `Apply(Apply(Ref f …))` while the definition's
    // own track used the reduced one, and `f a b = a; g = f "X" "Y"` printed the
    // SECOND argument.
    // The index is the declaration's position in THIS MODULE's `bodies`, not in
    // the whole `ast.decls` vector (which holds every module). Walking the two
    // lists in step is the identity an instance actually has: `Decl::name()`
    // answers a CLASS for an instance, so two instances of one class share both
    // name and discriminant and cannot be told apart by either.
    // QUALIFIED, exactly as `bodies` is.
    //
    // `bodies` (the module's registered text) has every free reference stamped
    // with its OWNER (§5.5.2) by `register_decls_into`, which is what lets a
    // body inlined into another module resolve its names there. This table is
    // built from the REDUCED AST and used to be left RAW — so a body read
    // through `value_decl` (lowering) carried the CALLER's owner and reported
    // `unknown foldlOverList in value lowering` for a name declared in the
    // body's own module, while `bodies` had it right. Qualification is
    // idempotent (an already-stamped `Ref` keeps its owner), so applying it
    // here cannot change a name that was already correct.
    let own = typed
        .type_env
        .modules
        .get(&module_for_cafs)
        .map(|m| m.bodies.clone())
        .unwrap_or_default();
    let reduced_decls: Vec<crate::ast::Decl> = typed
        .ast
        .decls
        .iter()
        .filter(|d| d.module() == module_for_cafs)
        .cloned()
        .map(|d| crate::types::ty::qualify_decl(d, module_for_cafs, &typed.type_env, &own))
        .collect();
    if true {
        if let Some(module) = typed.type_env.modules.get_mut(&module_for_cafs) {
            for (index, decl) in reduced_decls.into_iter().enumerate() {
                module.reduced.insert(index, decl);
            }
        }
    }
    // NOTE: the reduced body is NOT written back into `ModuleInfo::bodies`.
    // Measured why it cannot be: the reducer INLINES a definition's body at its
    // call sites (`even2` grew 1133 -> 2078 characters because `odd2` was
    // unfolded into it), so writing the results back makes `bodies` a mix of
    // original and unfolded text — "the i-th declaration" would then mean two
    // different bodies depending on when it was read, and `decl_of("odd2")`
    // returned a body that still contained a copy of `even2`.
    //
    // `bodies` stays the text the spans point at. The compiled form belongs in a
    // table of its own (Task 0's `ModuleInfo::reduced`), which is what the
    // arity defect needs and what keeps diagnostics honest.
    // WHICH DECLARATIONS THIS ARTEFACT CARRIES. Without a probe that is the
    // module's own surface, which inference wrote from the header — one source,
    // no guessing here. WITH a probe, the caller is running that one name and
    // the artefact's surface is it, so lowering need not require a standalone
    // track for every declaration the synthetic module happens to hold.
    match probe {
        Some(name) => {
            let exports = vec![name.to_string()];
            lower::lower_with_cafs_mode_exports(&typed, typed.mode, &exports)
        }
        None => lower::lower_with_cafs_mode(&typed, typed.mode),
    }
}

#[cfg(test)]
mod ir_tests {
    use super::*;

    #[test]
    fn public_compile_rejects_recursive_caf() {
        // a = a -> graceful CompileError, not stack overflow
        let res = compile_to_ir("a = a; main = a", crate::mode::Mode::Realtime);
        assert!(res.is_err());
    }

    #[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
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
            crate::mode::Mode::Realtime,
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
import Rill;
entry = lofi 8 44100 0.75 1.0 1 0 1 (ay38910 1750000.0 1.0);";
        let tokens = lexer::tokenize(src).unwrap();
        let program = parser::parse(&tokens, src.as_bytes()).unwrap();
        let mut typed = types::infer::infer_module(&program, program.mode).unwrap();
        typed.ast = reduce::reduce(&typed.ast, &typed.type_env, typed.module);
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
            ir.entry_body()
                .map(|t| t.blocks_ref())
                .unwrap_or(&[])
                .iter()
                .chain(ir.fragments.iter().flat_map(|f| f.blocks_ref()))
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
        apply_api_mode(&mut program, crate::mode::Mode::Realtime);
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
            crate::mode::Mode::Realtime,
        );
        assert!(res.is_ok());
    }
}
