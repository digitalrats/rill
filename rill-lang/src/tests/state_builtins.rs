//! Task 5: `State#` as an explicit state value, with no ambient state.
//!
//! The public ST/IO/STM/stream operations are ordinary library declarations
//! over hidden `State#`-taking leaf builtins. These tests pin the declaration
//! shapes, the forged/foreign state-handle faults, the world/region split, and
//! the STG execution of state operations without a callback protocol.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value;
use crate::backend::registry::{invoke, ProgramView};
use crate::backend::stg::prim::{alloc_double, un_double};
use crate::backend::stg::runtime::PrimResult;
use crate::mode::Mode;
use crate::program::{StateKind, WorldConfig, WORLD_TOKEN};
use crate::vm::Vm;
use common::*;

fn contains_state_hash(te: &crate::ast::TypeExpr) -> bool {
    use crate::ast::TypeExpr::*;
    match te {
        TName(n) => n == "State#",
        TApp(head, args) => head == "State#" || args.iter().any(contains_state_hash),
        TFunc(args, ret) => args.iter().any(contains_state_hash) || contains_state_hash(ret),
        TForall(_, inner) | TConstrained(_, inner) => contains_state_hash(inner),
        TUnboxedTuple1(a) => contains_state_hash(a),
        TUnboxedTuple2(a, b) => contains_state_hash(a) || contains_state_hash(b),
        TUnboxedTuple3(a, b, c) => {
            contains_state_hash(a) || contains_state_hash(b) || contains_state_hash(c)
        }
    }
}

#[test]
fn state_builtin_signatures_use_state_hash() {
    let env = crate::types::ty::TypeEnv::with_builtins_mode(Mode::Complete);
    let compiler = env
        .module_named(crate::types::ty::COMPILER_MODULE)
        .expect("RLC.base exists");
    for sym in [
        "__io_enter",
        "__io_exit",
        "__new_state",
        "__close_state",
        "__new_st_ref",
        "__read_st_ref",
        "__write_st_ref",
        "__new_array",
        "__read_array",
        "__write_array",
        "__unsafe_freeze_array",
        "__unsafe_thaw_array",
        "__new_st_buffer",
        "__buffer_fill_in_place",
        "__new_tvar",
        "__read_tvar",
        "__write_tvar",
        "__stm_begin_attempt",
        "__stm_end_attempt",
        "__stream_new_input",
    ] {
        let (_, decl) = env
            .value_decl(sym, compiler)
            .unwrap_or_else(|| panic!("`{sym}` must be a compiler declaration"));
        let sig = decl
            .sig()
            .unwrap_or_else(|| panic!("`{sym}` must carry a declared signature"));
        assert!(
            contains_state_hash(sig),
            "`{sym}` signature must name State#: {sig:?}"
        );
    }

    for sym in ["__index_array", "__sizeof_array", "__sizeof_mutable_array"] {
        let (_, decl) = env
            .value_decl(sym, compiler)
            .unwrap_or_else(|| panic!("`{sym}` must be a compiler declaration"));
        assert!(
            decl.sig().is_some(),
            "`{sym}` must carry a declared signature"
        );
    }

    // The public surface is ordinary library code, not a second signature
    // store: each wrapper is a text declaration with a signature.
    let prelude = env.module_named("Prelude").expect("Prelude exists");
    for name in [
        "runST",
        "newSTRef",
        "readSTRef",
        "writeSTRef",
        "modifySTRef",
        "atomically",
        "orElse",
        "forkIO",
        "fromList",
        "toList",
        "write",
        "read",
    ] {
        let (_, decl) = env
            .value_decl(name, prelude)
            .unwrap_or_else(|| panic!("`{name}` must be a Prelude declaration"));
        assert!(
            matches!(decl, crate::ast::Decl::Eval { .. }),
            "`{name}` must be an ordinary source definition"
        );
        assert!(
            decl.sig().is_some(),
            "`{name}` must carry its signature on the declaration"
        );
    }
    let data_array = env.module_named("Data.Array").expect("Data.Array exists");
    for name in [
        "array",
        "listArray",
        "bounds",
        "elems",
        "assocs",
        "indices",
        "accumArray",
        "ixmap",
        "update",
        "accum",
        "newArray",
        "newListArray",
        "readArray",
        "writeArray",
        "modifyArray",
        "runSTArray",
    ] {
        let (_, decl) = env
            .value_decl(name, data_array)
            .unwrap_or_else(|| panic!("`{name}` must be a Data.Array declaration"));
        assert!(
            matches!(decl, crate::ast::Decl::Eval { .. }),
            "`{name}` must be an ordinary source definition"
        );
        assert!(
            decl.sig().is_some(),
            "`{name}` must carry its signature on the declaration"
        );
    }
}

fn value_of<T: rill_core::math::Transcendental, const BUF: usize>(
    out: PrimResult,
    vm: &Vm<T, BUF>,
) -> crate::arena::ArenaRef {
    match out {
        PrimResult::Value(r) => r,
        _ => panic!("expected a value from the registry leaf"),
    }
}

fn user_fault(out: PrimResult) -> String {
    match out {
        PrimResult::Fault(crate::ir::Fault::User { message }) => message,
        _ => panic!("expected a user fault from the registry leaf"),
    }
}

#[test]
fn st_effect_without_state_rejected_or_forged_faults() {
    // Calling an ST operation without its State# argument is a type error.
    let err = crate::compile_eval::<f32, 256>(
        "{-# MODE complete #-}\nprobe = runST (newSTRef 1.0 2.0);",
        "probe",
        Mode::Complete,
    );
    assert!(err.is_err(), "over-applying newSTRef must be a type error");

    // Drive the hidden leaves directly to exercise ownership checks that the
    // rank-N type system normally makes unreachable from source.
    let ir = crate::compile_eval::<f32, 256>("", "1.0", Mode::Complete).expect("compile");
    let mut vm = Vm::<f32, 256>::new(WorldConfig::default());
    vm.seat(&ir).expect("seat");
    let unit = vm
        .heap
        .arena
        .alloc(Value::Sum(0, Vec::new()))
        .expect("alloc unit");
    let state_a = value_of(
        invoke("__new_state", ProgramView::Legacy(&ir), &mut vm, &[unit]),
        &vm,
    );
    let init = alloc_double(&mut vm, 1.0).expect("alloc init");
    let pair = value_of(
        invoke(
            "__new_st_ref",
            ProgramView::Legacy(&ir),
            &mut vm,
            &[init, state_a],
        ),
        &vm,
    );
    let handle = match vm.heap.arena.get(pair).cloned() {
        Some(Value::UnboxedTuple2(_, h)) => h,
        other => panic!("new_st_ref must return an unboxed pair, got {other:?}"),
    };
    let state_b = value_of(
        invoke("__new_state", ProgramView::Legacy(&ir), &mut vm, &[unit]),
        &vm,
    );
    let msg = user_fault(invoke(
        "__read_st_ref",
        ProgramView::Legacy(&ir),
        &mut vm,
        &[handle, state_b],
    ));
    assert!(
        msg.contains("does not belong to this region"),
        "a foreign state token must fault cleanly, got: {msg}"
    );

    let world = vm
        .heap
        .arena
        .alloc(Value::Opaque(WORLD_TOKEN))
        .expect("alloc world token");
    let msg = user_fault(invoke(
        "__read_st_ref",
        ProgramView::Legacy(&ir),
        &mut vm,
        &[handle, world],
    ));
    assert!(
        msg.contains("names a world, not a region"),
        "a world token passed as a region token must fault cleanly, got: {msg}"
    );
}

#[test]
fn world_owns_region_and_nested_io_regions() {
    let mut runner = crate::program_runner::ProgramRunner::<f32, 256>::from_source(
        r#"main = do {
            x <- return (1.0 :: Double);
            y <- return (x + 1.0);
            z <- return (y + 1.0);
            write (Just (show (z :: Double))) stdout;
            return ()
        };"#,
        WorldConfig {
            ffi: Some(crate::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    runner.run().expect("run");
    assert_eq!(runner.stdout(), ["3.0"]);
    let (next, open) = runner.region_counters();
    assert!(
        next > 2,
        "nested IO actions must open child regions on demand (next={next})"
    );
    assert_eq!(open, 0, "every child region is closed on exit");
    let vm = runner.vm();
    assert!(
        matches!(vm.heap.states.first(), Some(StateKind::World)),
        "the world moniker is the world entry of the state table"
    );
    assert!(
        vm.heap.states[1..]
            .iter()
            .all(|kind| matches!(kind, StateKind::Closed)),
        "region state handles are closed when their regions exit"
    );
    assert!(
        vm.heap.world_region_stack.is_empty(),
        "the world region stack is empty after the run"
    );
}

#[test]
fn stg_state_operations_use_frames_no_callbacks() {
    use crate::backend::stg::materialize::{double_payload, materialize};
    use crate::test_runner::TestRunner;

    let mut runner = TestRunner::<f32, 256>::from_source(
        "",
        "runST (do { r <- newSTRef 0.0; modifySTRef r (\\x -> x + 1.0); readSTRef r })",
        Mode::Complete,
        WorldConfig::default(),
    )
    .expect("compile");
    let v = runner.eval("entry").expect("eval");
    let m = runner.materialize(v).expect("materialize");
    assert_eq!(double_payload(&m), Some(1.0));

    let mut runner = TestRunner::<f32, 256>::from_source(
        "import Data.Array\n",
        "runST (do { a <- newArray ((0 :: Int, 1 :: Int)) 0.0; writeArray a 1 5.0; readArray a 1 })",
        Mode::Complete,
        WorldConfig::default(),
    )
    .expect("compile");
    let v = runner.eval("entry").expect("eval");
    let m = runner.materialize(v).expect("materialize");
    assert_eq!(double_payload(&m), Some(5.0));
}

#[test]
fn io_stream_stm_via_statetaking_builtins() {
    let mut runner = crate::program_runner::ProgramRunner::<f32, 256>::from_source(
        r#"emit xs = case xs of {
            [] -> return ();
            (y : ys) -> do { write (Just y) stdout; emit ys }
        };
        main = do {
            inp <- fromList ("a" : "b" : []);
            p <- peek inp;
            case p of { Nothing -> return (); Just x -> write (Just x) stdout };
            unRead "z" inp;
            ys <- toList inp;
            emit ys;
            s1 <- fromList ("1" : []);
            s2 <- fromList ("2" : []);
            both <- appendInputStream s1 s2;
            zs <- toList both;
            emit zs;
            out <- makeOutputStream (\m -> case m of {
                Nothing -> write (Just "EOF") stdout;
                Just x -> write (Just x) stdout
            });
            in1 <- fromList ("x" : []);
            supply in1 out;
            write (Just "mid") out;
            in2 <- fromList ("y" : []);
            connect in2 out;
            ni <- nullInput;
            r <- read ni;
            case r of { Nothing -> write (Just "empty") stdout; Just _ -> return () };
            no <- nullOutput;
            write (Just "discard") no;
            write Nothing no;
            return ()
        };"#,
        WorldConfig {
            ffi: Some(crate::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    runner.run().expect("run");
    assert_eq!(
        runner.stdout(),
        ["a", "z", "a", "b", "1", "2", "x", "mid", "y", "EOF", "empty"]
    );
    assert_eq!(runner.region_counters().1, 0);
}
