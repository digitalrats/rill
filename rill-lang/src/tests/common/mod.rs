//! Shared world/eval helpers for the rill-lang integration tests.
//!
//! **This module is TEST INFRASTRUCTURE, not part of the crate's API.** Every
//! item here exists so a suite can write one line instead of the three-step
//! public sequence (`compile_eval` → build a `WorldState` → `test_eval`), and
//! the third step's configuration (a 44.1 kHz rate, a caller-supplied factory
//! registry) is what these helpers add. A consumer outside the test suite calls
//! the three public functions directly.
//!
//! Each helper compiles a value expression with
//! [`compile_eval`](crate::compile_eval), seats a fresh world for the
//! resulting IR (the foreign factory registry is owned by the world), and runs
//! the entry once with [`test_eval`](crate::test_eval) — the value surface
//! these suites assert on. The world is seeded at 44.1 kHz, the rate the
//! pre-world `test_eval` surface used by default, so signal-aware expressions
//! keep the coefficients they were written against.
//!
//! A helper returns `Result<WorldState, CompileError>` rather than a bare
//! world: the suites assert both successful runs (`.unwrap()`) and rejected
//! sources (`.is_err()`), and the error type is the compile/run error the
//! caller already matches on.
//!
//! Each integration-test binary compiles this module whole, so a given suite
//! sees helpers it never calls; the module is therefore declared
//! `pub mod common;` in every test file, which keeps its items reachable (and
//! the test binaries free of dead-code warnings) without a lint allow.

use crate::arena::{Value32 as Value, Value32};
use crate::error::CompileError;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use crate::program::WorldConfig;
use crate::{compile_eval, test_eval};

pub(crate) use crate::vm::Vm as WorldState;

/// The default world sample rate for these suites.
pub const RATE: f32 = 44_100.0;

/// Compile `expr` against `decls` with an empty foreign registry, run it once
/// in a fresh world, and return that world.
///
/// THE MODE IS THE LANGUAGE'S, not the hard-real-time restriction.
///
/// These helpers used to pass `Mode::Realtime`, which made the specialised
/// mode the default of every suite: `Realtime` bans recursion, so a test of
/// `length`, `foldl` or `mappend` over a list exercised a mode whose own
/// contract says those are inexpressible. `Mode::default()` is `Complete`
/// (Haskell 2010) — the mode a test that does not SAY a mode means.
///
/// A test that is about the RT contract passes `Mode::Realtime` explicitly,
/// through [`eval_mode`]; there is no way to get it by accident.
pub fn eval(decls: &str, expr: &str) -> Result<WorldState<f32, 256>, CompileError> {
    eval_mode::<256>(decls, expr, ForeignRegistry::new(), Mode::default())
}

/// [`eval`] with EXPLICIT IMPORT DECLARATIONS prepended to `decls`.
///
/// The imports are a PARAMETER, never an implicit default: §5.3 makes an import
/// the statement of a dependency, and a helper that added one silently would
/// recreate the defect `implicit_imports` caused — a name available without
/// saying where it came from.
///
/// MEASURED, and the reason this exists: the array surface moved to
/// `Data.Array` (Haskell 2010 Part II, chapter 14), so a suite that calls
/// `arrayBounds` or `listArray` must write `import Data.Array` — the same text
/// a program writes. `compile_eval` builds `module Eval (entry) where` and
/// appends `entry = (expr)`, and an `import` at the FRONT of `decls` lands right
/// after that header, where §5.1 permits it.
pub fn eval_importing(
    imports: &[&str],
    decls: &str,
    expr: &str,
) -> Result<WorldState<f32, 256>, CompileError> {
    eval(&with_imports(imports, decls), expr)
}

/// Put the imports AFTER any leading `{-# MODE … #-}` pragma.
///
/// A pragma is only legal BEFORE a module header or, in a headerless file, before
/// every declaration — so writing the imports first made the pragma a top-level
/// DEFINITION and the parser reported `expected definition name, found Pragma`
/// (measured on `array_storage::array_from_list_accepts_a_cons_built_list`).
/// §5.1 orders a module `pragmas? header? impdecls topdecls`.
fn with_imports(imports: &[&str], decls: &str) -> String {
    let mut out = String::new();
    let mut rest = decls;
    // A leading block comment or pragma stays put; the scan skips comment lines.
    loop {
        let trimmed = rest.trim_start();
        let skipped_ws = rest.len() - trimmed.len();
        if trimmed.starts_with("{-#") {
            if let Some(end) = trimmed.find("#-}") {
                out.push_str(&rest[..skipped_ws + end + 3]);
                out.push('\n');
                rest = &trimmed[end + 3..];
                continue;
            }
        }
        break;
    }
    // §5.1 orders a module `pragmas? header? impdecls topdecls`, so a HEADER
    // the fixture wrote comes before the imports too.
    let trimmed = rest.trim_start();
    if trimmed.starts_with("module ") {
        if let Some(i) = trimmed.find("where") {
            let skipped_ws = rest.len() - trimmed.len();
            let end = skipped_ws + i + "where".len();
            out.push_str(&rest[..end]);
            out.push('\n');
            rest = &rest[end..];
        }
    }
    for m in imports {
        out.push_str("import ");
        out.push_str(m);
        out.push('\n');
    }
    out.push_str(rest);
    out
}

/// [`eval_importing`] under an explicit MODE and block size.
pub fn eval_importing_mode<const BUF: usize>(
    imports: &[&str],
    decls: &str,
    expr: &str,
    ffi: ForeignRegistry<f32>,
    mode: Mode,
) -> Result<WorldState<f32, BUF>, CompileError> {
    crate::tests::common::eval_mode::<BUF>(&with_imports(imports, decls), expr, ffi, mode)
}

/// [`eval_importing`] WITH a foreign registry — the pair of [`eval_with`].
pub fn eval_importing_with(
    imports: &[&str],
    decls: &str,
    expr: &str,
    ffi: ForeignRegistry<f32>,
) -> Result<WorldState<f32, 256>, CompileError> {
    eval_with(&with_imports(imports, decls), expr, ffi)
}

/// [`eval`] for an expression that CALLS registered builtins: the registry is
/// moved into the fresh world, because a built-in instance is created by
/// execution against the world's own factory table.
///
/// The name says what the CALL does (evaluate, with a registry), not which
/// subsystem the expression happens to use: an expression that calls nothing
/// passes `ForeignRegistry::new()` and is otherwise identical to [`eval`].
pub fn eval_with(
    decls: &str,
    expr: &str,
    ffi: ForeignRegistry<f32>,
) -> Result<WorldState<f32, 256>, CompileError> {
    // The LANGUAGE's mode; see [`eval`].
    eval_mode::<256>(decls, expr, ffi, Mode::default())
}

/// Like [`eval_with`], under an explicit evaluation mode and block size.
pub fn eval_mode<const BUF: usize>(
    decls: &str,
    expr: &str,
    ffi: ForeignRegistry<f32>,
    mode: Mode,
) -> Result<WorldState<f32, BUF>, CompileError> {
    let ir = compile_eval::<f32, BUF>(decls, expr, mode)?;
    let mut world = WorldState::<f32, BUF>::new(WorldConfig {
        ffi: Some(ffi),
        params: rill_core::Params::new(RATE),
        ..Default::default()
    });
    test_eval(&ir, &mut world)?;
    Ok(world)
}

/// A field's VALUE, FORCING a lazy field first.
///
/// A `Sum` field is a REF to an arena cell (the record owns its fields), and in
/// `Complete` that cell may hold an unevaluated `Value::Callable` — a suspended
/// application, which is exactly what laziness means: `(bounds a, elems a)`
/// returns a pair whose FIELDS are thunks until something demands them.
/// MEASURED: that expression yields `Sum(0, [8, 17])` where BOTH slots hold
/// `Callable` fragments. A test that wants a field's VALUE must FORCE it, the
/// same way the program does by using the field; reading the cell directly is a
/// demand the program never made, and it observes a thunk, not a wrong answer.
pub fn field_ref(
    world: &mut WorldState<f32, 256>,
    ir: &crate::ir::Ir,
    r: crate::arena::ArenaRef,
) -> crate::arena::ArenaRef {
    let mut drops = std::mem::take(&mut world.machine.drops_scratch);
    let head = crate::backend::interp::force(ir, world, r, &mut drops);
    world.machine.drops_scratch = drops;
    head
}

pub fn field_value(
    world: &mut WorldState<f32, 256>,
    ir: &crate::ir::Ir,
    r: crate::arena::ArenaRef,
) -> crate::arena::Value32 {
    let mut drops = std::mem::take(&mut world.machine.drops_scratch);
    let head = crate::backend::interp::force(ir, world, r, &mut drops);
    let v = world
        .arena()
        .get(head)
        .cloned()
        .expect("forced field is live");
    world.machine.drops_scratch = drops;
    v
}

/// The two field VALUES of a `Tuple2`, FORCING each field to WHNF.
///
/// In Complete mode a tuple produced by a lazy list operation (`assocs`,
/// `map`) carries suspended applications in its fields; a test that wants the
/// field's VALUE must demand it, exactly as the program would.
pub fn pair_values_forced(world: &mut WorldState<f32, 256>, v: &Value32) -> (Value32, Value32) {
    let fields = match v {
        Value::Sum(_, fields) if fields.len() == 2 => (fields[0], fields[1]),
        other => panic!("expected a Tuple2 record, got {other:?}"),
    };
    let a = world.test_force(fields.0);
    let b = world.test_force(fields.1);
    (
        world.arena().get(a).expect("first resolves").clone(),
        world.arena().get(b).expect("second resolves").clone(),
    )
}

/// The run result value of `world` (a clone of the arena slot).
pub fn out_value(world: &WorldState<f32, 256>) -> Value32 {
    let r = world.result().expect("the program produced no result");
    world
        .arena()
        .get(r)
        .expect("the result ref must be live")
        .clone()
}

/// The `Double#` payload of a LIFTED `Double`, through the constructor.
///
/// `data Double = D# Double#`, so a lifted result is `Sum(D#, [Double#])` and
/// the number is behind ONE projection — GHC's `unD#`. A test that matches
/// `Value::DoubleHash` directly asserts the payload in a lifted position, which
/// is the representation the language does not have; measured, every numeric
/// assertion broke when `Int`/`Double` became real constructors.
pub fn un_double(world: &WorldState<f32, 256>, v: &Value32) -> Option<f64> {
    match v {
        Value::DoubleHash(f) => Some(*f),
        Value::Sum(_, fields) => fields
            .first()
            .and_then(|r| world.arena().get(*r))
            .and_then(|p| match p {
                Value::DoubleHash(f) => Some(*f),
                _ => None,
            }),
        _ => None,
    }
}

/// Assert a value is the LIFTED `Double` `want` — `Sum(D#, [Double#])`.
///
/// The assertion form of `un_double`, so a test states the NUMBER rather than
/// pinning which arena variant carries it.
pub fn assert_double(world: &WorldState<f32, 256>, v: &Value32, want: f64) {
    match un_double(world, v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected a Double, got {v:?}"),
    }
}

/// Assert a value is the LIFTED `Int` `want` — `Sum(I#, [Int#])`.
pub fn assert_int(world: &WorldState<f32, 256>, v: &Value32, want: i64) {
    match un_int(world, v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected an Int, got {v:?}"),
    }
}

/// The `Int#` payload of a lifted `Int` — GHC's `unI#`.
pub fn un_int(world: &WorldState<f32, 256>, v: &Value32) -> Option<i64> {
    match v {
        Value::IntHash(i) => Some(*i),
        Value::Sum(_, fields) => fields
            .first()
            .and_then(|r| world.arena().get(*r))
            .and_then(|p| match p {
                Value::IntHash(i) => Some(*i),
                _ => None,
            }),
        _ => None,
    }
}

/// The run result as HOST TEXT.
///
/// `String` is `[Char]` (§6.1.2), so the value is a chain of `C# Char#`
/// cells; this is the ONE conversion a test needs. Asserting the arena VARIANT
/// instead would pin the implementation rather than the language.
pub fn out_text(world: &mut WorldState<f32, 256>) -> String {
    let r = world.result().expect("the program produced no result");
    world
        .test_text_of(r)
        .expect("the result is not a String (a [Char] cons chain)")
}

/// Copy the run result buffer into `dst`; `false` when the result is not a
/// whole-buffer value.
pub fn buffers(world: &WorldState<f32, 256>, dst: &mut [f32]) -> bool {
    match world.result() {
        Some(r) => world.copy_buffer(r, dst),
        None => false,
    }
}

/// An integral value as `i64`, whichever numeric track the compiler chose.
///
/// An unconstrained bounds literal defaults by `default (Integer, Double)`,
/// whose FIRST entry is `Integer` — so `listArray (Tuple2 0 2) xs` stores
/// `Integer` bounds, exactly as GHC 9.10.3 types
/// `listArray (0,2) [...]` as `Array Integer e` (measured). `Int` and
/// `Integer` are the SAME number on every bounds either can express, so a test
/// reading a bound must accept both tracks instead of pinning one.
/// The exact value of an `Integer` SUM, whichever constructor carries it.
///
/// `Integer = IS Int# | IP ByteArray# | IN ByteArray#` (GHC's declaration), so a
/// test that wants the NUMBER must decode the representation. This is the ONE
/// decoder in the test suite, so a change to the constructors lands in one place.
pub fn integer_value(prog: &WorldState<f32, 256>, v: &Value32) -> num_bigint::BigInt {
    // An `Int` is `Sum(I#, [Int#])` — tag 0 over an `Int#`, the SAME shape `IS`
    // has, so tag 0 covers both (measured on GHC 9.10.3: `Int` and `Integer`
    // share the tag and the payload and differ only in the static type). A
    // nested `Sum` here means the caller handed an already-lifted value whose
    // element is itself a sum, so unwrap one level first.
    match v {
        Value::Sum(tag, payload) => {
            let head = payload.first().and_then(|r| prog.arena().get(*r));
            match (tag, head) {
                (0, Some(Value::IntHash(i))) => num_bigint::BigInt::from(*i),
                (0, Some(Value::Sum(_, inner))) => inner
                    .first()
                    .and_then(|r| prog.arena().get(*r))
                    .and_then(|h| match h {
                        Value::IntHash(i) => Some(num_bigint::BigInt::from(*i)),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("expected an Int payload, got {v:?}")),
                (1 | 2, Some(Value::Bytes(b))) => {
                    let sign = if *tag == 2 {
                        num_bigint::Sign::Minus
                    } else {
                        num_bigint::Sign::Plus
                    };
                    num_bigint::BigInt::from_bytes_be(sign, b)
                }
                _ => panic!("expected an Integer, got Sum({tag}, {head:?})"),
            }
        }
        other => panic!("expected an Integer, got {other:?}"),
    }
}

pub fn integral(prog: &WorldState<f32, 256>, v: &Value32) -> i64 {
    match v {
        Value::IntHash(i) => *i,
        // `Integer` is a SUM now (`IS Int# | IP ByteArray# | IN ByteArray#`).
        // `IS(0, [Int#])` carries the value directly; `IP`/`IN` carry a byte
        // magnitude, which a bound that fits an `i64` never needs — but the
        // helper decodes it anyway so a wrong answer here is a clean panic
        // rather than a silent zero.
        Value::Sum(tag, payload) => {
            let head = payload.first().and_then(|r| prog.arena().get(*r));
            match (tag, head) {
                (0, Some(Value::IntHash(i))) => *i,
                (1 | 2, Some(Value::Bytes(b))) => {
                    let sign = if *tag == 2 {
                        num_bigint::Sign::Minus
                    } else {
                        num_bigint::Sign::Plus
                    };
                    i64::try_from(num_bigint::BigInt::from_bytes_be(sign, b))
                        .expect("a bound must fit an i64")
                }
                _ => panic!("expected an integral bound, got Sum({tag}, {head:?})"),
            }
        }
        other => panic!("expected an integral bound, got {other:?}"),
    }
}

/// The declared type NAME of the binding `expr` denotes, when it names one.
///
/// The value in the arena cannot distinguish `Int` from `Integer`: GHC declares
/// `I# :: Int# -> Int` and `IS :: Int# -> Integer`, so both are the SAME tag
/// over the SAME `Int#` payload (measured on GHC 9.10.3). A test that asks
/// about the TYPE must therefore read the scheme inference recorded, not the
/// runtime shape.
pub fn declared_ty_name(decls: &str, expr: &str) -> Option<String> {
    let name = "declared_ty_probe";
    let body = expr.trim();
    let src = format!("module Test where\n{decls}\n{name} = {body};");
    let toks = crate::lexer::tokenize(&src).ok()?;
    let prog = crate::parser::parse(&toks, src.as_bytes()).ok()?;
    let typed = crate::types::infer::infer_module(&prog, Mode::default()).ok()?;
    let scheme = typed.decl_schemes.get(name)?;
    match &scheme.ty.vty {
        crate::types::ty::ValueTy::Con(n, _, args) if args.is_empty() => {
            Some(n.as_str(&typed.type_env))
        }
        _ => None,
    }
}

/// The ELEMENT REFS of a list value.
///
/// A list is a `Cons` chain ending in `Nil` — the ONLY representation since the
/// flat list form was removed. Tests that walk a list go through here so a
/// future representation change touches one place.
///
/// Panics on a non-list, and on a chain longer than `arena.capacity()` (an
/// infinite list).
pub fn list_elems(
    world: &mut WorldState<f32, 256>,
    start: crate::arena::ArenaRef,
) -> Vec<crate::arena::ArenaRef> {
    world.test_list_elems(start)
}
