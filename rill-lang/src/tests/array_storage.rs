//! Public `Data.Array` surface over the GHC-shape array representation:
//! `array`, `listArray`, `(!)`, `bounds`, `elems`, `update`, `accum`, and the
//! `FixedBuffer` bridge (`arrayFromBuffer` / `bufferFromArray`).
//!
//! These tests drive the whole pipeline through `test_eval`, asserting the
//! resulting run result and the latched fault channel for out-of-range cells.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::{ArenaRef, Value32 as Value};
use crate::ffi::ForeignRegistry;
use crate::register;
use crate::vm::Vm as WorldState;
use common::*;

/// Compile `src`, run it once via `test_eval` against an empty foreign registry.
fn run(src: &str) -> WorldState<f32, 256> {
    run_with_ir(src).0
}

/// [`run`] plus the `Ir`, which a test needs to FORCE a lazy field.
fn run_with_ir(src: &str) -> (WorldState<f32, 256>, crate::ir::Ir) {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let src_full = if let Some(rest) = decls.strip_prefix("{-# MODE complete #-}\n") {
        format!("{{-# MODE complete #-}}\nimport Data.Array\n{rest}")
    } else {
        format!("import Data.Array\n{decls}")
    };
    let ir = crate::compile_eval::<f32, 256>(&src_full, expr, crate::Mode::default())
        .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let mut prog = WorldState::<f32, 256>::new(crate::program::WorldConfig {
        ffi: Some(ForeignRegistry::<f32>::new()),
        params: rill_core::Params::new(common::RATE),
        ..Default::default()
    });
    crate::test_eval(&ir, &mut prog).unwrap_or_else(|e| panic!("eval failed: {e}"));
    (prog, ir)
}

/// Assert `src` evaluates to the LIFTED `Double` `want`.
fn assert_out_double(src: &str, want: f64) {
    let mut prog = run(src);
    let v = output(&prog);
    match un_double(&prog, &v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected a Double, got {v:?}"),
    }
}

/// Assert `src` evaluates to the LIFTED `Int` `want`.
fn assert_out_int(src: &str, want: i64) {
    let mut prog = run(src);
    let v = output(&prog);
    match un_int(&prog, &v) {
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

fn fault(src: &str) -> String {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    match eval_importing_with(&["Data.Array"], decls, expr, ffi) {
        Ok(_) => panic!("expected a fault, but the program ran\nsrc:\n{src}"),
        Err(crate::CompileError::Unsupported(msg)) => msg,
        Err(other) => panic!("expected a latched processing fault, got {other:?}\nsrc:\n{src}"),
    }
}

fn pair_refs(v: &Value) -> (ArenaRef, ArenaRef) {
    match v {
        Value::Sum(_, fields) if fields.len() == 2 => (fields[0], fields[1]),
        other => panic!("expected a Tuple2 record, got {other:?}"),
    }
}

fn pair_values(prog: &mut WorldState<f32, 256>, v: &Value) -> (Value, Value) {
    let (a, b) = pair_refs(v);
    let fa = prog.test_force(a);
    let fb = prog.test_force(b);
    (
        prog.arena().get(fa).expect("first resolves").clone(),
        prog.arena().get(fb).expect("second resolves").clone(),
    )
}

fn list_floats_at(prog: &mut WorldState<f32, 256>, start: ArenaRef) -> Vec<f64> {
    list_elems(prog, start)
        .iter()
        .map(
            |r| match un_double(prog, prog.arena().get(*r).expect("element resolves")) {
                Some(f) => f,
                None => panic!(
                    "expected a Double element, got : {:?}",
                    prog.arena().get(*r)
                ),
            },
        )
        .collect()
}

fn array_parts_forced(
    prog: &mut WorldState<f32, 256>,
    v: &Value,
) -> (ArenaRef, ArenaRef, Vec<ArenaRef>) {
    let fields = match v {
        Value::Sum(0, fields) if fields.len() == 4 => fields.clone(),
        other => panic!("expected Array constructor Sum(0, ..), got {other:?}"),
    };
    let lo = prog.test_force(fields[0]);
    let hi = prog.test_force(fields[1]);
    let hash = prog.test_force(fields[3]);
    let elems = match prog.arena().get(hash) {
        Some(Value::ArrayHash { elems }) => elems.clone(),
        other => panic!("expected ArrayHash payload, got {other:?}"),
    };
    (lo, hi, elems)
}

fn array_values(prog: &mut WorldState<f32, 256>, v: &Value) -> Vec<f64> {
    let (_, _, elems) = array_parts_forced(prog, v);
    elems
        .iter()
        .map(|r| {
            let fr = prog.test_force(*r);
            let value = prog.arena().get(fr).expect("element resolves");
            un_double(prog, value)
                .unwrap_or_else(|| panic!("expected a Double element, got {value:?}"))
        })
        .collect()
}

/// A one-dimensional array expression with bounds `0..=2`.
const ARR_0_TO_2: &str = "(listArray ((0, 2)) [10.0, 20.0, 30.0])";

fn run_buffer(src: &str) -> Vec<f32> {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_importing_with(&["Data.Array"], decls, expr, ffi)
        .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let r = prog.result().expect("whole-buffer result expected");
    let mut got = [0.0f32; 256];
    assert!(prog.copy_buffer(r, &mut got), "the output must be a buffer");
    got.to_vec()
}

fn buffer_fault(src: &str) -> String {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    match eval_importing_with(&["Data.Array"], decls, expr, ffi) {
        Ok(_) => panic!("expected a fault, but the program ran\nsrc:\n{src}"),
        Err(crate::CompileError::Unsupported(msg)) => msg,
        Err(other) => panic!("expected a latched processing fault, got {other:?}\nsrc:\n{src}"),
    }
}

#[test]
fn array_bounds_and_elems_read_back() {
    let src = format!("main = (\\arr -> (bounds arr, elems arr)) {ARR_0_TO_2};");
    let mut prog = run(&src);
    let out = output(&prog);
    let (bounds_ref, elems_ref) = pair_refs(&out);
    let fb = prog.test_force(bounds_ref);
    let bounds = prog.arena().get(fb).expect("bounds resolve").clone();
    let (lo, hi) = pair_values(&mut prog, &bounds);
    assert_eq!(integral(&prog, &lo), 0);
    assert_eq!(integral(&prog, &hi), 2);
    let fe = prog.test_force(elems_ref);
    assert_eq!(list_floats_at(&mut prog, fe), vec![10.0, 20.0, 30.0]);
}

#[test]
fn array_length_is_the_element_count() {
    assert_out_int(&format!("main = length (elems {ARR_0_TO_2});"), 3);
}

#[test]
fn bang_reads_in_range_and_faults_out_of_range() {
    assert_out_double(&format!("main = {ARR_0_TO_2} ! 1;"), 20.0);
    let msg = fault(&format!("main = {ARR_0_TO_2} ! 3;"));
    assert!(
        msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn array_unlisted_positions_are_faulting_holes() {
    let src =
        "main = foldl (\\a -> \\b -> a + b) 0.0 (elems (array ((0, 3)) [(0, 1.5), (2, 3.5)]));";
    let msg = fault(src);
    assert!(
        msg.contains("array: undefined array element"),
        "expected the hole fault, got: {msg}"
    );
    assert_out_int(
        "main = length (elems (array ((0, 3)) [(0, 1.5), (2, 3.5)]));",
        4,
    );
}

#[test]
fn array_repeated_association_last_wins() {
    let src =
        "main = foldl (\\a -> \\b -> a + b) 0.0 (elems (array ((0, 1)) [(0, 1.0), (0, 7.0), (1, 5.0)]));";
    assert_out_double(src, 12.0);
}

#[test]
fn array_resolves_2d_cells_against_the_stored_bounds() {
    let src = "main = foldl (\\a -> \\b -> a + b) 0.0 (elems (array (((1, 2), (2, 3))) [((1, 2), 5.0), ((1, 3), 11.0), ((2, 2), 13.0), ((2, 3), 9.0)]));";
    assert_out_double(src, 38.0);
}

#[test]
fn array_rejects_an_out_of_rectangle_cell() {
    let src = "main = elems (array (((0, 0), (2, 1))) [((0, 2), 1.0)]);";
    let msg = fault(src);
    assert!(
        msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn array_builds_a_moderate_unlisted_range() {
    assert_out_int(
        "main = length (elems (array ((0, 199)) [(199, 3.5)]));",
        200,
    );
}

#[test]
fn update_returns_a_new_array_and_leaves_the_original_unchanged() {
    let src =
        format!("main = (\\arr -> (elems (update arr [(1, 99.0)]), elems arr)) {ARR_0_TO_2};");
    let mut prog = run(&src);
    let out = output(&prog);
    let (updated_ref, original_ref) = pair_refs(&out);
    let fu = prog.test_force(updated_ref);
    let fo = prog.test_force(original_ref);
    assert_eq!(list_floats_at(&mut prog, fu), vec![10.0, 99.0, 30.0]);
    assert_eq!(list_floats_at(&mut prog, fo), vec![10.0, 20.0, 30.0]);
}

#[test]
fn accum_returns_a_new_array_and_leaves_the_original_unchanged() {
    let src = format!(
        "main = (\\arr -> (elems (accum (\\a -> \\b -> a + b) arr [(1, 5.0)]), elems arr)) {ARR_0_TO_2};"
    );
    let mut prog = run(&src);
    let out = output(&prog);
    let (accum_ref, original_ref) = pair_refs(&out);
    let fa = prog.test_force(accum_ref);
    let fo = prog.test_force(original_ref);
    assert_eq!(list_floats_at(&mut prog, fa), vec![10.0, 25.0, 30.0]);
    assert_eq!(list_floats_at(&mut prog, fo), vec![10.0, 20.0, 30.0]);
}

#[test]
fn update_resolves_associations_against_non_unit_lower_bounds() {
    let src = "main = (update (listArray ((2, 4)) [10.0, 20.0, 30.0]) [(3, 99.0)]) ! 3;";
    assert_out_double(src, 99.0);
}

#[test]
fn update_out_of_range_is_a_clean_fault() {
    let src = format!("main = elems (update {ARR_0_TO_2} [(7, 99.0)]);");
    let msg = fault(&src);
    assert!(
        msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn list_array_accepts_a_cons_built_list() {
    let src = "{-# MODE complete #-}\n\
               main = (length (elems (listArray ((0, 1)) (1.0 : 2.0 : []))), \
                       (listArray ((0, 1)) (1.0 : 2.0 : [])) ! 1);";
    let (mut prog, ir) = run_with_ir(src);
    let (len_ref, second_ref) = pair_refs(&output(&prog));
    let len = common::field_value(&mut prog, &ir, len_ref);
    let second = common::field_value(&mut prog, &ir, second_ref);
    assert_eq!(un_int(&prog, &len), Some(2));
    assert_eq!(un_double(&prog, &second), Some(2.0));
}

#[test]
fn empty_array_has_empty_bounds_and_no_elements() {
    let empty = "(listArray ((0, -1)) [])";
    let src = format!("main = (\\arr -> (bounds arr, length (elems arr))) {empty};");
    let (mut prog, ir) = run_with_ir(&src);
    let (bounds_ref, len_ref) = pair_refs(&output(&prog));
    let bounds = common::field_value(&mut prog, &ir, bounds_ref);
    let len = common::field_value(&mut prog, &ir, len_ref);
    let (lo, hi) = pair_values(&mut prog, &bounds);
    assert_eq!(integral(&prog, &lo), 0);
    assert_eq!(integral(&prog, &hi), -1);
    assert_eq!(integral(&prog, &len), 0);
    let msg = fault(&format!("main = {empty} ! 0;"));
    assert!(
        msg.contains("out of range"),
        "expected out-of-range, got: {msg}"
    );
}

#[test]
fn buffer_from_array_zero_pads_a_short_array() {
    let got = run_buffer("main = bufferFromArray (listArray ((0, 2)) [1.5, 2.5, 3.5]);");
    assert_eq!(&got[..3], &[1.5, 2.5, 3.5]);
    assert!(got[3..].iter().all(|s| *s == 0.0));
}

#[test]
fn buffer_from_array_rejects_an_array_longer_than_the_buffer() {
    let elems: Vec<String> = (0..300).map(|i| format!("{i}.0")).collect();
    let src = format!(
        "main = bufferFromArray (listArray ((0, 299)) [{}]);",
        elems.join(", ")
    );
    let msg = buffer_fault(&src);
    assert!(
        msg.contains("bufferFromArray") && msg.contains("capacity"),
        "expected the capacity fault, got: {msg}"
    );
}

#[test]
fn buffer_bridge_roundtrip_preserves_contents() {
    let direct = run_buffer("main = square 0.0 0.5 0.0;");
    let roundtrip = run_buffer("main = bufferFromArray (arrayFromBuffer (square 0.0 0.5 0.0));");
    assert_eq!(roundtrip, direct);
}
