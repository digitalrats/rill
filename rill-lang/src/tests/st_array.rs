//! Mutable `STArray` cells inside `runST` (Task 8): the six flat ST effects
//! (`newArrayFlat` / `readArrayFlat` / `writeArrayFlat` / `modifyArrayFlat` /
//! `getBounds` / `getElems`) and the `runSTArray` freeze to an immutable
//! `Array`.
//!
//! Every flat-size and offset computation lives in the LANGUAGE here — the
//! `Ix` class lands in a later task — so the primitives stay type-agnostic and
//! the tests pass literal flat sizes. The whole pipeline (infer → reduce →
//! lower → interpreter) is driven through `compile`/`test_eval`.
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

/// The single run result of an already-run program.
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
///
/// A latched fault surfaces from `test_eval` as
/// `CompileError::Unsupported("eval run failed: …")` with the `ProcessError`
/// text preserved inside the string; a panic in the interpreter fails this
/// helper outright.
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
///
/// In Complete mode a pair produced by the array surface carries suspended
/// applications in its fields; a test that wants the field's VALUE must demand
/// it, exactly as the program would.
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

/// The stored bounds and flat element refs of an immutable `Array` output.
fn array_parts(v: &Value) -> (ArenaRef, Vec<ArenaRef>) {
    match v {
        Value::Array { bounds, elems } => (*bounds, elems.clone()),
        other => panic!("expected an Array, got {other:?}"),
    }
}

/// A three-element mutable array expression inside a region body: bounds
/// `0..=2`, flat size 3, all elements initialized to `init`.
fn new_array_0_to_2(init: &str) -> String {
    format!("newArrayFlat ((0, 2)) 3 {init}")
}

#[test]
fn starray_read_write_modify_inside_a_region() {
    // Two regions, each mutating one element and reading it back through the
    // flat ops: the first overwrites an element, the second modifies one in
    // place through a function. A region that ends on a DIRECT effect
    // application yields the read value itself — a `return`ed binding would
    // stay a lazy thunk in the value track.
    let new = new_array_0_to_2("0.0");
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = ( \
           runST (do {{ a <- {new}; writeArrayFlat a 1 42.0; readArrayFlat a 1 }}), \
           runST (do {{ a <- {new}; modifyArrayFlat a 2 (\\x -> x + 1.0); readArrayFlat a 2 }}) \
         );"
    );
    let (mut prog, v) = run(&src);
    let (written, modified) = pair_values(&mut prog, &v);
    assert_double_at(&prog, &written, 42.0);
    assert_double_at(&prog, &modified, 1.0);
}

#[test]
fn starray_bounds_and_elems_read_the_whole_cell() {
    // `getBounds` returns the bounds recorded at allocation; `getElems` returns
    // every current element in flat order (the overwrite included). Both are
    // BOUND in the region and then forced by the projections that follow: the
    // bounds pair is projected field by field, the element list is materialized
    // through `arrayFromList` and read back at its overwritten index.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = runST (do {{ \
           a <- {}; \
           writeArrayFlat a 1 9.0; \
           b <- getBounds a; \
           es <- getElems a; \
           return (b, \
             (length es, arrayIndexFlat (arrayFromList ((0, 2)) es) 1)) \
         }});",
        new_array_0_to_2("7.0")
    );
    let (mut prog, v, ir) = run_with_ir(&src);
    // A pair's fields are thunks until demanded (Complete's laziness), so
    // each read forces the field it observes.
    let (bounds_ref, elems_ref) = pair_refs(&v);
    let bounds = common::field_value(&mut prog, &ir, bounds_ref);
    let (lo_ref, hi_ref) = pair_refs(&bounds);
    let lo = common::field_value(&mut prog, &ir, lo_ref);
    let hi = common::field_value(&mut prog, &ir, hi_ref);
    assert_eq!(integral(&prog, &lo), 0, "the lower bound reads back");
    assert_eq!(integral(&prog, &hi), 2, "the upper bound reads back");
    let elems = common::field_value(&mut prog, &ir, elems_ref);
    let (count_ref, overwritten_ref) = pair_refs(&elems);
    let count = common::field_value(&mut prog, &ir, count_ref);
    let overwritten = common::field_value(&mut prog, &ir, overwritten_ref);
    assert_int_at(&prog, &count, 3);
    assert_double_at(&prog, &overwritten, 9.0);
}

#[test]
fn runst_array_freezes_to_an_immutable_array() {
    // `runSTArray` runs the region and freezes the cell into an ordinary
    // `Array i e`: the result is usable after the region has closed and holds
    // the elements written inside it.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = runSTArray (do {{ \
           a <- {}; \
           writeArrayFlat a 1 5.0; \
           return a \
         }});",
        new_array_0_to_2("1.0")
    );
    let (mut prog, v) = run(&src);
    let (bounds, elems) = array_parts(&v);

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

    let bounds = prog.arena().get(bounds).expect("bounds resolve").clone();
    let (lo, hi) = pair_values(&mut prog, &bounds);
    assert_eq!(integral(&prog, &lo), 0, "the frozen array keeps its bounds");
    assert_eq!(integral(&prog, &hi), 2, "the frozen array keeps its bounds");
}

#[test]
fn frozen_array_is_usable_after_the_region_closes() {
    // The frozen result feeds the immutable flat primitives (`length`,
    // `arrayIndexFlat`) exactly like an `arrayFromList` array — proof that the
    // freeze produced a first-class value, not a dangling handle.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = (\\arr -> (length (elems arr), arrayIndexFlat arr 2)) (runSTArray (do {{ \
           a <- {}; \
           writeArrayFlat a 2 30.0; \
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
    // The cell table lives in the shared arena: a freeze takes one fresh claim
    // per element + bounds, then the region's own claims are released. After the
    // tick every element and the bounds record is owned by the frozen array
    // ALONE — rc == 1.
    //
    // What this pins is the CLAIM ACCOUNTING: a leaked cell claim would read 2,
    // and a double-free would have taken the slot out from under the array. It
    // canNOT distinguish a refcount transfer from a deep element copy — a copy
    // is a FRESH slot, and a fresh slot also reads rc == 1. The no-copy property
    // is guaranteed by construction (`freeze_starray` only calls `Arena::copy`,
    // never `arena.clone` of a value) and is verified by reading the code, not
    // by this assertion.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = runSTArray (do {{ \
           a <- {}; \
           writeArrayFlat a 0 10.0; \
           writeArrayFlat a 1 20.0; \
           writeArrayFlat a 2 30.0; \
           return a \
         }});",
        new_array_0_to_2("0.0")
    );
    let (mut prog, v) = run(&src);
    let (bounds, elems) = array_parts(&v);
    assert_eq!(elems.len(), 3, "all three elements survive the freeze");
    for (i, e) in elems.iter().enumerate() {
        assert_eq!(
            prog.arena().rc(*e),
            1,
            "element {i} must be owned by the frozen array alone (the region cell released its claim)"
        );
    }
    assert_eq!(
        prog.arena().rc(bounds),
        1,
        "the bounds record must be owned by the frozen array alone"
    );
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
    let err = match compile_eval::<f32, 256>(
        &format!(
            "{{-# MODE complete #-}}\nprobe = runST (do {{ a <- {}; return a }});",
            new_array_0_to_2("1.0")
        ),
        "probe",
        Mode::Realtime,
    ) {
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
    let err = match compile_eval::<f32, 256>(
        &format!(
            "{{-# MODE complete #-}}\nprobe = runSTArray (do {{ a <- {}; return 1.0 }});",
            new_array_0_to_2("1.0")
        ),
        "probe",
        Mode::Realtime,
    ) {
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
fn starray_flat_index_out_of_range_is_a_clean_fault() {
    // Out-of-range flat offsets take the latched fault channel (a
    // `ProcessError`), never a panic and never a Vec index.
    let src = format!(
        "{{-# MODE complete #-}}\nprobe = runST (do {{ a <- {}; readArrayFlat a 3 }});",
        new_array_0_to_2("1.0")
    );
    let msg = fault(&src);
    assert!(
        msg.contains("readArrayFlat") && msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn starray_negative_flat_size_is_a_clean_fault() {
    // A runtime flat size is not trusted: a negative one is a clean fault
    // instead of an allocation attempt. The region binds the handle (so the
    // result is a plain element, not an array escaping its region) and the
    // allocation is what faults.
    let src = "{-# MODE complete #-}\nprobe = runST (do { a <- newArrayFlat ((0, 0)) (-1) 1.0; readArrayFlat a 0 });";
    let msg = fault(src);
    assert!(
        msg.contains("newArrayFlat") && msg.contains("negative"),
        "expected the negative-size fault, got: {msg}"
    );
}

#[test]
fn starray_size_beyond_the_arena_capacity_is_a_clean_fault() {
    // The flat size is computed by the LANGUAGE, so it is not part of the
    // build-time arena budget: a size larger than the arena's FREE slots is a
    // clean fault instead of a long futile allocation loop (or an OOM-ish
    // failure part-way through).
    let src = "{-# MODE complete #-}\nprobe = runST (do { \
               a <- newArrayFlat ((0, 999999)) 1000000 1.0; \
               readArrayFlat a 0 \
             });";
    let msg = fault(src);
    assert!(
        msg.contains("newArrayFlat") && msg.contains("capacity"),
        "expected the over-capacity fault, got: {msg}"
    );
}

#[test]
fn wrong_kind_handles_are_rejected_at_compile_time() {
    // `STRef s a` and `STArray s i e` are distinct static types, so the
    // interpreter's kind faults are DEFENSIVE: no program text can pass one
    // where the other is expected (those paths are covered by the lib unit test
    // `st_cell_kind_mismatch_faults_instead_of_silently_dropping`). This pins
    // the type-level separation that makes them unreachable.
    for src in [
        // `getBounds` on an `STRef`.
        "{-# MODE complete #-}\nprobe = runST (do { r <- newSTRef 0.0; b <- getBounds r; fst b });",
        // `readSTRef` on an `STArray`.
        "{-# MODE complete #-}\nprobe = runST (do { a <- newArrayFlat ((0, 2)) 3 0.0; x <- readSTRef a; x });",
    ] {
        let err = match compile_eval::<f32, 256>(src, "probe", Mode::Realtime) {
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
fn a_fractional_flat_offset_is_rejected_at_compile_time() {
    // The flat size/offset parameters are `Int`. The interpreter accepts an
    // integral `Double` too (a negated literal arrives on the Double track — the
    // documented wart), but a FRACTIONAL one is refused there rather than
    // truncated; the language already refuses it statically, so the interpreter
    // check is defensive (unit-tested in `forced_i64_accepts_int_and_integral_float_only`).
    for src in [
        "{-# MODE complete #-}\nprobe = runST (do { a <- newArrayFlat ((0, 2)) 3 0.0; readArrayFlat a 1.5 });",
        "{-# MODE complete #-}\nprobe = runST (do { a <- newArrayFlat ((0, 2)) 3.0 0.0; readArrayFlat a 0 });",
    ] {
        let err = match compile_eval::<f32, 256>(src, "probe", Mode::Realtime) {
            Ok(_) => panic!("a Double flat size/offset must be a compile error: {src}"),
            Err(err) => err,
        };
        // The VERDICT is what matters, not one wording. GHC 9.10.3 reports the
        // two cases this test can reach as:
        //
        //   `readArrayFlat a 1.5` (a fractional offset)  -> No instance for
        //                                                  'Fractional Int'
        //   `newArrayFlat … 3.0` (a fractional size)     -> same
        //
        // rill answers `no instance of \`Fractional\` for type \`Int\``, which is
        // the same judgement about the same operand. Pinning the older
        // `Double with Int` spelling asserted a message rather than the rule.
        let msg = format!("{err}");
        assert!(
            msg.contains("Fractional") && msg.contains("Int"),
            "expected a fractional-Int rejection, got: {msg}"
        );
    }
}
