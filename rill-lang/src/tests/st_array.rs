//! Mutable `STArray` cells inside `runST`: the public `Data.Array` ST surface
//! (`newArray` / `newListArray` / `readArray` / `writeArray` / `modifyArray`)
//! and the `runSTArray` freeze to an immutable `Array`.
//!
//! The whole pipeline (infer → reduce → lower → interpreter) is driven through
//! `compile`/`test_eval`.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::{ArenaRef, Value32 as Value};
use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use crate::vm::Vm as WorldState;
use common::*;

/// Split `src` at the `probe = ` binding into `(decls, expr)` for the eval
/// surface: `main` is not special inside `test_eval`'s decls, so the entry
/// expression is passed separately (and its trailing `;` dropped).
fn split_main(src: &str) -> (&str, &str) {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    (decls, expr.trim().trim_end_matches(';'))
}

/// Compile `src`, run it once, and return the program and its single result.
fn run(src: &str) -> (WorldState<f32, 256>, Value) {
    let (prog, v, _ir) = run_with_ir(src);
    (prog, v)
}

/// [`run`] plus the `Ir`, which a test needs to FORCE a lazy field.
fn run_with_ir(src: &str) -> (WorldState<f32, 256>, Value, crate::ir::Ir) {
    let (decls, expr) = split_main(src);
    let ir = crate::compile_eval::<f32, 256>(&with_array_import(decls), expr, Mode::default())
        .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let mut prog = WorldState::<f32, 256>::new(crate::program::WorldConfig {
        ffi: Some(ForeignRegistry::<f32>::new()),
        ..Default::default()
    });
    crate::test_eval(&ir, &mut prog).unwrap_or_else(|e| panic!("eval failed: {e}\nsrc:\n{src}"));
    let v = output(&prog);
    (prog, v, ir)
}

/// `decls` with `import Data.Array` stated after any leading pragma/header.
fn with_array_import(decls: &str) -> String {
    let mut rest = decls;
    let mut out = String::new();
    loop {
        let trimmed = rest.trim_start();
        if !trimmed.starts_with("{-#") {
            break;
        }
        let Some(end) = trimmed.find("#-}") else {
            break;
        };
        out.push_str(&rest[..rest.len() - trimmed.len() + end + 3]);
        out.push('\n');
        rest = &trimmed[end + 3..];
    }
    out.push_str("import Data.Array\n");
    out.push_str(rest);
    out
}

/// Insert `import Data.Array` after a leading MODE pragma in a full program.
fn with_import(src: &str) -> String {
    if let Some(rest) = src.strip_prefix("{-# MODE complete #-}\n") {
        format!("{{-# MODE complete #-}}\nimport Data.Array\n{rest}")
    } else {
        format!("import Data.Array\n{src}")
    }
}

/// Assert a value is the LIFTED `Double` `want` — `Sum(D#, [Double#])`.
fn assert_double_at(prog: &WorldState<f32, 256>, v: &Value, want: f64) {
    match un_double(prog, v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected a Double, got {v:?}"),
    }
}

/// Assert a value is the LIFTED `Int` `want` — `Sum(I#, [Int#])`.
fn assert_int_at(prog: &WorldState<f32, 256>, v: &Value, want: i64) {
    match un_int(prog, v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected an Int, got {v:?}"),
    }
}

fn output(prog: &WorldState<f32, 256>) -> Value {
    let v = prog.result().expect("the run must produce a single result");
    prog.arena()
        .get(v)
        .expect("the result ref must resolve")
        .clone()
}

/// Run `src` expecting a clean latched runtime fault, and return its detail.
fn fault(src: &str) -> String {
    let (decls, expr) = split_main(src);
    let ffi = ForeignRegistry::<f32>::new();
    match eval_importing_with(&["Data.Array"], decls, expr, ffi) {
        Ok(_) => panic!("expected a runtime fault, but the program ran\nsrc:\n{src}"),
        Err(crate::CompileError::Unsupported(msg)) => msg,
        Err(other) => panic!("expected a latched processing fault, got {other:?}\nsrc:\n{src}"),
    }
}

/// The two field VALUES of a `Tuple2` record output, FORCING lazy fields.
fn pair_values(prog: &mut WorldState<f32, 256>, v: &Value) -> (Value, Value) {
    let fields = match v {
        Value::Sum(_, fields) if fields.len() == 2 => (fields[0], fields[1]),
        other => panic!("expected a Tuple2 record, got {other:?}"),
    };
    let a = prog.test_force(fields.0);
    let b = prog.test_force(fields.1);
    (
        prog.arena().get(a).expect("first resolves").clone(),
        prog.arena().get(b).expect("second resolves").clone(),
    )
}

/// The two field REFS of a `Tuple2` record value.
fn pair_refs(v: &Value) -> (ArenaRef, ArenaRef) {
    match v {
        Value::Sum(_, fields) if fields.len() == 2 => (fields[0], fields[1]),
        other => panic!("expected a Tuple2 record, got {other:?}"),
    }
}

/// The four GHC field refs `(l, u, n, arr#)` of an `Array` value.
fn array_field_refs(v: &Value) -> [ArenaRef; 4] {
    match v {
        Value::Sum(0, fields) if fields.len() == 4 => [fields[0], fields[1], fields[2], fields[3]],
        other => panic!("expected an Array constructor Sum(0, [l, u, n, arr#]), got {other:?}"),
    }
}

/// The stored bounds and `Array#` element refs of an immutable `Array` output.
fn array_parts(prog: &mut WorldState<f32, 256>, v: &Value) -> ((i64, i64), Vec<ArenaRef>) {
    let fields = array_field_refs(v);
    let read_int = |prog: &mut WorldState<f32, 256>, r: ArenaRef| -> i64 {
        let r = prog.test_force(r);
        let v = prog.arena().get(r).expect("Int field resolves").clone();
        integral(prog, &v)
    };
    let lo = read_int(prog, fields[0]);
    let hi = read_int(prog, fields[1]);
    let hash = prog.test_force(fields[3]);
    let elems = match prog.arena().get(hash) {
        Some(Value::ArrayHash { elems }) => elems.clone(),
        other => panic!("expected ArrayHash payload, got {other:?}"),
    };
    ((lo, hi), elems)
}

/// A three-element mutable array expression inside a region body: bounds
/// `0..=2`, all elements initialized to `init`.
fn new_array_0_to_2(init: &str) -> String {
    format!("newArray ((0 :: Int, 2 :: Int)) {init}")
}

#[test]
fn starray_read_write_modify_inside_a_region() {
    let new = new_array_0_to_2("0.0");
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = ( \
           runST (do {{ a <- {new}; writeArray a 1 42.0; readArray a 1 }}), \
           runST (do {{ a <- {new}; modifyArray a 2 (\\x -> x + 1.0); readArray a 2 }}) \
         );"
    );
    let (mut prog, v) = run(&src);
    let (written, modified) = pair_values(&mut prog, &v);
    assert_double_at(&prog, &written, 42.0);
    assert_double_at(&prog, &modified, 1.0);
}

#[test]
fn starray_bounds_and_elems_read_the_whole_cell() {
    // The frozen array keeps the bounds recorded at allocation; `elems` returns
    // every current element in flat order (the overwrite included).
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = (\\arr -> (bounds arr, elems arr)) (runSTArray (do {{ \
           a <- {}; \
           writeArray a 1 9.0; \
           return a \
         }}));",
        new_array_0_to_2("7.0")
    );
    let (mut prog, v) = run(&src);
    let (bounds_ref, elems_ref) = pair_refs(&v);
    let bounds_ref = prog.test_force(bounds_ref);
    let bounds = prog
        .arena()
        .get(bounds_ref)
        .expect("bounds resolve")
        .clone();
    let (lo, hi) = pair_values(&mut prog, &bounds);
    assert_eq!(integral(&prog, &lo), 0, "the lower bound reads back");
    assert_eq!(integral(&prog, &hi), 2, "the upper bound reads back");
    let elems_ref = prog.test_force(elems_ref);
    let elems = list_elems(&mut prog, elems_ref);
    let values: Vec<f64> = elems
        .iter()
        .map(|r| {
            let v = prog.arena().get(*r).expect("element resolves");
            un_double(&prog, v).unwrap_or_else(|| panic!("expected a Double element, got {v:?}"))
        })
        .collect();
    assert_eq!(values, vec![7.0, 9.0, 7.0]);
}

#[test]
fn runst_array_freezes_to_an_immutable_array() {
    // `runSTArray` runs the region and freezes the cell into an ordinary
    // `Array i e`: the result is usable after the region has closed and holds
    // the elements written inside it.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = runSTArray (do {{ \
           a <- {}; \
           writeArray a 1 5.0; \
           return a \
         }});",
        new_array_0_to_2("1.0")
    );
    let (mut prog, v) = run(&src);
    let (bounds, elems) = array_parts(&mut prog, &v);

    let values: Vec<f64> = elems
        .iter()
        .map(|r| {
            let v = prog.arena().get(*r).expect("element resolves");
            un_double(&prog, v).unwrap_or_else(|| panic!("expected a Double element, got {v:?}"))
        })
        .collect();
    assert_eq!(
        values,
        vec![1.0, 5.0, 1.0],
        "the frozen elements are intact"
    );
    assert_eq!(bounds, (0, 2), "the frozen array keeps its bounds");
}

#[test]
fn frozen_array_is_usable_after_the_region_closes() {
    // The frozen result feeds the immutable surface (`length`, `(!)`) exactly
    // like a `listArray` array — proof that the freeze produced a first-class
    // value, not a dangling handle.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = (\\arr -> (length (elems arr), arr ! 2)) (runSTArray (do {{ \
           a <- {}; \
           writeArray a 2 30.0; \
           return a \
         }}));",
        new_array_0_to_2("0.0")
    );
    let (mut prog, v, ir) = run_with_ir(&src);
    let (len_ref, last_ref) = pair_refs(&v);
    let len = common::field_value(&mut prog, &ir, len_ref);
    let last = common::field_value(&mut prog, &ir, last_ref);
    assert_int_at(&prog, &len, 3);
    assert_double_at(&prog, &last, 30.0);
}

#[test]
fn freeze_keeps_the_element_claims_balanced() {
    // After the region closes, each frozen element is owned by the array ALONE
    // — rc == 1. A leaked cell claim would read 2, and a double-free would have
    // taken the slot out from under the array.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = runSTArray (do {{ \
           a <- {}; \
           writeArray a 0 10.0; \
           writeArray a 1 20.0; \
           writeArray a 2 30.0; \
           return a \
         }});",
        new_array_0_to_2("0.0")
    );
    let (mut prog, v) = run(&src);
    let (_, elems) = array_parts(&mut prog, &v);
    assert_eq!(elems.len(), 3, "all three elements survive the freeze");
    for (i, e) in elems.iter().enumerate() {
        assert_eq!(
            prog.arena().rc(*e),
            1,
            "element {i} must be owned by the frozen array alone (the region cell released its claim)"
        );
    }
    let values: Vec<f64> = elems
        .iter()
        .map(|r| {
            let v = prog.arena().get(*r).expect("element resolves");
            un_double(&prog, v).unwrap_or_else(|| panic!("expected a Double element, got {v:?}"))
        })
        .collect();
    assert_eq!(values, vec![10.0, 20.0, 30.0]);
}

#[test]
fn escaping_starray_is_a_compile_error() {
    // Returning the handle out of `runST` leaves an `STArray s i e` in the
    // region result — it mentions the phantom `s` and must be rejected, exactly
    // like an escaping `STRef`.
    let src = with_import(&format!(
        "{{-# MODE complete #-}}\nprobe = runST (do {{ a <- {}; return a }});",
        new_array_0_to_2("1.0")
    ));
    let err = match compile_eval::<f32, 256>(&src, "probe", Mode::Realtime) {
        Ok(_) => panic!("an escaping STArray must be a compile error"),
        Err(err) => err,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("rigid type variable `s`") && msg.contains("escapes its scope"),
        "expected the general rigid-variable escape error, got: {msg}"
    );
    assert!(
        msg.contains("STArray"),
        "the escaping result must name the STArray handle, got: {msg}"
    );
}

#[test]
fn runst_array_rejects_a_non_starray_result() {
    // `runSTArray` freezes an `STArray`; a region that computes anything else
    // has no array to freeze and is a compile-time error.
    let src = with_import(&format!(
        "{{-# MODE complete #-}}\nprobe = runSTArray (do {{ a <- {}; return 1.0 }});",
        new_array_0_to_2("1.0")
    ));
    let err = match compile_eval::<f32, 256>(&src, "probe", Mode::Realtime) {
        Ok(_) => panic!("a non-STArray runSTArray body must be a compile error"),
        Err(err) => err,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("cannot unify") || msg.contains("no instance"),
        "expected an ordinary type mismatch for the non-STArray runSTArray body, got: {msg}"
    );
}

#[test]
fn starray_read_index_out_of_range_is_a_clean_fault() {
    // Out-of-range reads take the latched fault channel (a `ProcessError`),
    // never a panic and never a Vec index.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = runST (do {{ a <- {}; readArray a 3 }});",
        new_array_0_to_2("1.0")
    );
    let msg = fault(&src);
    assert!(
        msg.contains("__read_array") && msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn wrong_kind_handles_are_rejected_at_compile_time() {
    // `STRef s a` and `STArray s i e` are distinct static types, so the
    // interpreter's kind faults are DEFENSIVE: no program text can pass one
    // where the other is expected. This pins the type-level separation that
    // makes them unreachable.
    for src in [
        // `readArray` on an `STRef`.
        "{-# MODE complete #-}\nprobe = runST (do { r <- newSTRef 0.0; x <- readArray r 0; x });",
        // `readSTRef` on an `STArray`.
        "{-# MODE complete #-}\nprobe = runST (do { a <- newArray ((0 :: Int, 2 :: Int)) 0.0; x <- readSTRef a; x });",
    ] {
        let src = with_import(src);
        let err = match compile_eval::<f32, 256>(&src, "probe", Mode::Realtime) {
            Ok(_) => panic!("a mis-kinded handle must be a compile error: {src}"),
            Err(err) => err,
        };
        let msg = format!("{err}");
        assert!(
            msg.contains("STRef") && msg.contains("STArray"),
            "expected a kind mismatch naming both types, got: {msg}"
        );
    }
}

#[test]
fn a_fractional_index_is_rejected_at_compile_time() {
    // Array indices are `Ix i`; the bounds fix `i` to `Int`, so a fractional
    // literal in an index position is refused statically.
    let src = with_import(
        "{-# MODE complete #-}\nprobe = runST (do { a <- newArray ((0 :: Int, 2 :: Int)) 0.0; readArray a 1.5 });",
    );
    let err = match compile_eval::<f32, 256>(&src, "probe", Mode::Realtime) {
        Ok(_) => panic!("a fractional array index must be a compile error: {src}"),
        Err(err) => err,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("Fractional") && msg.contains("Int")
            || msg.contains("Double") && msg.contains("Int"),
        "expected a fractional-Int rejection, got: {msg}"
    );
}
