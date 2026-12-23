//! Immutable `Data.Array` language surface and its FAULT POLICY.
//!
//! The subject here is the immutable surface as a *user* reaches it — `!` /
//! `index`, `listArray`, `array`, `update`, `accum`, `accumArray`, `ixmap`,
//! `bounds`, `elems` — with the fault policy as the distinguishing theme:
//! every out-of-range reference must latch a `ProcessError::Processing` (the
//! design's clean fault channel), never panic and never silently read a
//! neighbouring cell.
//!
//! Deliberately NOT duplicated here (already pinned by other targets):
//! - the `Ix` offset/range/size arithmetic and the 1-D storage assertions
//!   (`tests/ix.rs`, `tests/array_storage.rs`);
//! - the ST surface and the freeze rules (`tests/st_array.rs`, `tests/ix.rs`);
//! - the flat primitives' own fault messages (`tests/array_storage.rs`).
//!
//! This target asserts the SHAPES (`2-D` bounds/elements through the surface)
//! and the fault surface those targets do not cover.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::{ArenaRef, Value32 as Value};
use crate::ffi::ForeignRegistry;
use crate::vm::Vm as WorldState;
use common::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Compile `src`, run it once, and return the program (and its single result).
fn run(src: &str) -> (WorldState<f32, 256>, Value) {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_importing_with(&["Data.Array"], decls, expr, ffi)
        .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let v = output(&prog);
    (prog, v)
}

/// Compile `src`, run it once, and extract data on a thread with more stack.
///
/// Nested `ixmap` calls build deep lowering chains in debug builds, so the
/// default libtest stack can overflow. Keep the program inside the thread (it
/// is not `Send`) and extract plain data instead.
fn with_output<R: Send>(
    src: &str,
    f: impl FnOnce(&mut WorldState<f32, 256>, &Value) -> R + Send,
) -> R {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn_scoped(scope, || {
                let (decls, expr) = src
                    .rsplit_once("main = ")
                    .expect("the source must bind `main` to the evaluated expression");
                let expr = expr.trim().trim_end_matches(';');
                let ffi = ForeignRegistry::<f32>::new();
                let mut prog = eval_importing_with(&["Data.Array"], decls, expr, ffi)
                    .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
                let v = output(&prog);
                f(&mut prog, &v)
            })
            .expect("the compile thread must spawn")
            .join()
            .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
    })
}

/// The single run result of an already-run program.
fn output(prog: &WorldState<f32, 256>) -> Value {
    let v = prog.result().expect("the run must produce a single result");
    prog.arena()
        .get(v)
        .expect("the result ref must resolve")
        .clone()
}

/// Run `src` expecting the latched value-track fault, and return its detail.
///
/// A latched fault surfaces from [`test_eval`] as
/// `CompileError::Unsupported("eval run failed: …")` with the `ProcessError`
/// text preserved inside the string; a panic in the interpreter fails this
/// helper outright (the harness reports the panic), so every caller doubles as
/// the "clean error, never a panic" assertion.
fn fault(src: &str) -> String {
    // Same grown-stack thread as [`with_output`]: a nested `ixmap` builds a
    // deep lowering chain in debug builds, and the fault path compiles the
    // program before it fails.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn_scoped(scope, || {
                let (decls, expr) = src
                    .rsplit_once("main = ")
                    .expect("the source must bind `main` to the evaluated expression");
                let expr = expr.trim().trim_end_matches(';');
                let ffi = ForeignRegistry::<f32>::new();
                match eval_importing_with(&["Data.Array"], decls, expr, ffi) {
                    Ok(_) => panic!("expected a fault, but the program ran\nsrc:\n{src}"),
                    Err(crate::CompileError::Unsupported(msg)) => msg,
                    Err(other) => {
                        panic!("expected a latched processing fault, got {other:?}\nsrc:\n{src}")
                    }
                }
            })
            .expect("the compile thread must spawn")
            .join()
            .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
    })
}

/// The two field VALUES of a `Tuple2` record, FORCING each lazy field.
///
/// In Complete mode a pair produced by an array surface carries suspended
/// applications in its fields; a test that wants the field's VALUE must demand
/// it, exactly as the program would.
fn pair_values(prog: &mut WorldState<f32, 256>, v: &Value) -> (Value, Value) {
    pair_values_forced(prog, v)
}

fn int_pair(prog: &mut WorldState<f32, 256>, v: &Value) -> (i64, i64) {
    let (lo, hi) = pair_values(prog, v);
    (integral(prog, &lo), integral(prog, &hi))
}

/// Force the GHC `Array` fields `(l, u, n, Array#)` and return the bound
/// values plus the `ArrayHash` element refs.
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

/// The element refs of an `Array` value (forced, without forcing elements).
fn array_elems(prog: &mut WorldState<f32, 256>, v: &Value) -> Vec<ArenaRef> {
    array_parts_forced(prog, v).2
}

/// `(flat elements, ((lo1, hi1), (lo2, hi2)))` of a matrix-shaped `Array`.
#[allow(clippy::type_complexity)]
fn matrix(prog: &mut WorldState<f32, 256>, v: &Value) -> (Vec<f64>, ((i64, i64), (i64, i64))) {
    let (lo_ref, hi_ref, elems) = array_parts_forced(prog, v);
    let values = elems
        .iter()
        .map(|r| {
            let fr = prog.test_force(*r);
            match un_double(prog, prog.arena().get(fr).expect("element resolves")) {
                Some(f) => f,
                None => panic!(
                    "expected a Double element, got : {:?}",
                    prog.arena().get(fr)
                ),
            }
        })
        .collect();
    let low = prog
        .arena()
        .get(lo_ref)
        .expect("lower bound resolves")
        .clone();
    let high = prog
        .arena()
        .get(hi_ref)
        .expect("upper bound resolves")
        .clone();
    (values, (int_pair(prog, &low), int_pair(prog, &high)))
}

/// `(flat elements, (lo, hi))` of a 1-D `Array`.
fn vector(prog: &mut WorldState<f32, 256>, v: &Value) -> (Vec<f64>, (i64, i64)) {
    let (lo_ref, hi_ref, elems) = array_parts_forced(prog, v);
    let values = elems
        .iter()
        .map(|r| {
            let fr = prog.test_force(*r);
            match un_double(prog, prog.arena().get(fr).expect("element resolves")) {
                Some(f) => f,
                None => panic!(
                    "expected a Double element, got : {:?}",
                    prog.arena().get(fr)
                ),
            }
        })
        .collect();
    let lo = prog
        .arena()
        .get(lo_ref)
        .expect("lower bound resolves")
        .clone();
    let hi = prog
        .arena()
        .get(hi_ref)
        .expect("upper bound resolves")
        .clone();
    (values, (integral(prog, &lo), integral(prog, &hi)))
}

/// A 2-D bounds expression `((r1, c1), (r2, c2))`, parenthesized so it stays
/// one argument in a juxtaposition application.
fn b2(r1: i64, c1: i64, r2: i64, c2: i64) -> String {
    format!("((({r1}, {c1}), ({r2}, {c2})))")
}

/// A bounds expression for the 3x3 matrix `M3`.
fn m3_bounds() -> String {
    b2(0, 0, 2, 2)
}

/// The value expression of a 3x3 matrix holding 1.0..=9.0 (row-major).
fn m3() -> String {
    format!(
        "(listArray {} [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0])",
        m3_bounds()
    )
}

/// A `Tuple2 Int Int` cell literal.
fn cell(i: i64, j: i64) -> String {
    format!("({i}, {j})")
}

/// A `(cell, value)` association literal in the surface's `Tuple2 i e` shape.
///
/// The value is formatted with `Debug` so it always carries a decimal point
/// (`10.0`, not `10`): an integer-looking literal would type as `Int` and a
/// `List (Tuple2 i Double)` association list would not unify.
fn assoc(i: i64, j: i64, v: f64) -> String {
    format!("({}, {v:?})", cell(i, j))
}

/// Run `src` and return its `Double` value output.
fn float_of(src: &str) -> f64 {
    let (mut prog, v) = run(src);
    un_double(&prog, &v).unwrap_or_else(|| panic!("expected a Double, got {v:?}\nsrc:\n{src}"))
}

// ---------------------------------------------------------------------------
// 1. Fault policy — out-of-range reads
// ---------------------------------------------------------------------------

#[test]
fn bang_out_of_range_is_a_clean_fault_not_a_panic() {
    let arr = "(listArray ((0, 2)) [10.0, 20.0, 30.0])";
    // Above the upper bound and below the lower bound: both are out of range.
    for i in ["3", "-1"] {
        let msg = fault(&format!("main = {arr} ! {i};"));
        assert!(
            msg.contains("out of range"),
            "expected the clean out-of-range fault for `! {i}`, got: {msg}"
        );
    }
}

#[test]
fn the_prefix_accessor_faults_out_of_range_like_bang() {
    // `(!) a i` is the SAME function as `a ! i` (System FC: an infix operator
    // is its function form), so it must reject the same offsets.
    let arr = "(listArray ((0, 2)) [10.0, 20.0, 30.0])";
    // The negative index is PARENTHESIZED (Haskell 2010 §3.4): `(!) arr -1` is
    // `(!) arr - 1` on GHC 9.10.3 — a subtraction off a partially applied
    // accessor, NOT an application to `-1`.
    for i in ["3", "(-1)"] {
        let msg = fault(&format!("main = (!) {arr} {i};"));
        assert!(
            msg.contains("out of range"),
            "expected the prefix accessor to fault for index {i}, got: {msg}"
        );
    }
}

#[test]
fn bang_out_of_range_below_a_non_zero_origin_is_a_clean_fault() {
    // Bounds 2..=4: the offsets of 1 and 5 are -1 and 3, both outside the
    // stored element range. The origin must not turn them into in-range reads.
    let arr = "(listArray ((2, 4)) [10.0, 20.0, 30.0])";
    for i in ["1", "5"] {
        let msg = fault(&format!("main = {arr} ! {i};"));
        assert!(
            msg.contains("out of range"),
            "expected the clean out-of-range fault for `! {i}` on 2..=4, got: {msg}"
        );
    }
}

#[test]
fn two_dimensional_bang_out_of_range_is_a_clean_fault() {
    // Every way a cell can leave a 3x3 grid. The column cases are the
    // interesting ones: a row-major flat offset of `r * cols + c` stays inside
    // the element array for a positive column overflow, so the cell — not just
    // the flat offset — has to be rejected.
    for (i, j) in [(3, 0), (-1, 0), (0, 3), (0, -1), (2, 3)] {
        let msg = fault(&format!("main = {} ! {};", m3(), cell(i, j)));
        assert!(
            msg.contains("out of range"),
            "expected the clean out-of-range fault for cell ({i},{j}), got: {msg}"
        );
    }
}

#[test]
fn two_dimensional_prefix_accessor_faults_out_of_range_like_bang() {
    // `(!)` is `!`'s function form, so it must reject the same cells — for both
    // a `Tuple2 Int Int` index and a column overflow.
    let msg = fault(&format!("main = (!) {} {};", m3(), cell(0, 3)));
    assert!(
        msg.contains("out of range"),
        "expected the prefix accessor to fault for cell (0,3), got: {msg}"
    );
}

#[test]
fn an_empty_matrix_dimension_reads_as_empty_and_access_faults() {
    // `(0,0)..(1,-1)` has an empty column span: zero elements, and any cell is
    // out of range rather than a wrapped read.
    let empty = format!("(listArray {} [])", b2(0, 0, 1, -1));
    let (mut prog, _elems) = run(&format!("main = elems {empty};"));
    let r0 = prog.result().expect("no result");
    let refs = list_elems(&mut prog, r0);
    assert!(refs.is_empty(), "an empty span has no elements");
    let (mut prog, bounds) = run(&format!("main = bounds {empty};"));
    let (low, high) = pair_values(&mut prog, &bounds);
    assert_eq!(int_pair(&mut prog, &low), (0, 0));
    assert_eq!(int_pair(&mut prog, &high), (1, -1));

    let msg = fault(&format!("main = {empty} ! {};", cell(0, 0)));
    assert!(
        msg.contains("out of range"),
        "expected the clean out-of-range fault on an empty matrix, got: {msg}"
    );
}

#[test]
fn two_dimensional_list_array_pads_or_truncates_to_the_range_size() {
    // 2x2 = 4 cells (b2(0,0,1,1)): a 3-element list is SHORT — the missing
    // cell is one shared lazy hole (fault-on-force, GHC-faithful); a 5-element
    // list is LONG — the extra is silently dropped, yielding 4 elements.
    let with_3 = format!("main = listArray {} [0.0, 1.0, 2.0];", b2(0, 0, 1, 1));
    let (mut prog, v) = run(&with_3);
    // The padded tail is a hole (a `Callable`), not a Double — assert the flat
    // element count without forcing it.
    assert_eq!(
        array_elems(&mut prog, &v).len(),
        4,
        "padded to the 4-cell size"
    );
    let (lo_ref, hi_ref, _) = array_parts_forced(&mut prog, &v);
    let low = prog.arena().get(lo_ref).expect("bounds resolve").clone();
    let high = prog.arena().get(hi_ref).expect("bounds resolve").clone();
    assert_eq!(
        (int_pair(&mut prog, &low), int_pair(&mut prog, &high)),
        ((0, 0), (1, 1))
    );
    // The padded tail is a hole: a fold over `elems` forces every element.
    let msg = fault(&format!(
        "main = foldl (\\a -> \\b -> a + b) 0.0 (elems (listArray {} [0.0, 1.0, 2.0]));",
        b2(0, 0, 1, 1)
    ));
    assert!(
        msg.contains("array: undefined array element"),
        "expected the hole fault at the padded cell, got: {msg}"
    );

    let with_5 = format!(
        "main = listArray {} [0.0, 1.0, 2.0, 3.0, 4.0];",
        b2(0, 0, 1, 1)
    );
    let (mut prog, v) = run(&with_5);
    let (values, _) = matrix(&mut prog, &v);
    assert_eq!(
        values,
        vec![0.0, 1.0, 2.0, 3.0],
        "the 5th element is dropped"
    );

    // 3x2 = 6 cells (b2(0,0,2,1)): a 5-element list is SHORT (tail hole, not a
    // Double); a 6-element list is exact.
    let with_5_3x2 = format!(
        "main = listArray {} [0.0, 1.0, 2.0, 3.0, 4.0];",
        b2(0, 0, 2, 1)
    );
    let (mut prog, v) = run(&with_5_3x2);
    assert_eq!(
        array_elems(&mut prog, &v).len(),
        6,
        "padded to the 6-cell size"
    );

    let with_6 = format!(
        "main = listArray {} [0.0, 1.0, 2.0, 3.0, 4.0, 5.0];",
        b2(0, 0, 2, 1)
    );
    let (mut prog, v) = run(&with_6);
    let (values, _) = matrix(&mut prog, &v);
    assert_eq!(values, vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
}

#[test]
fn array_update_and_accum_array_reject_out_of_range_association_cells() {
    // A 2x2 grid addressed by cell (2,0): the row-major offset is 4, one past
    // the last element, so the association is rejected cleanly.
    let msg = fault(&format!(
        "main = array {} [{}];",
        b2(0, 0, 1, 1),
        assoc(2, 0, 1.5)
    ));
    assert!(
        msg.contains("out of range"),
        "expected the clean out-of-range fault for an out-of-grid `array` assoc, got: {msg}"
    );

    let msg = fault(&format!("main = update {} [{}];", m3(), assoc(5, 0, 1.5)));
    assert!(
        msg.contains("out of range"),
        "expected the clean out-of-range fault for an out-of-grid `update` cell, got: {msg}"
    );

    // A column past the last one in a 3x2 grid: the flat offset of (0,2) is 2,
    // which is INSIDE the 6-element storage — only the cell check catches it.
    let msg = fault(&format!(
        "main = accumArray (\\ a -> \\ b -> a + b) 1.0 {} [{}];",
        b2(0, 0, 2, 1),
        assoc(0, 2, 10.0)
    ));
    assert!(
        msg.contains("out of range"),
        "expected the clean out-of-range fault for an out-of-grid accumArray assoc, got: {msg}"
    );
}

#[test]
fn accum_rejects_out_of_range_association_cells() {
    let msg = fault(&format!(
        "main = accum (\\ a -> \\ b -> a + b) {} [{}];",
        m3(),
        assoc(0, 3, 10.0)
    ));
    assert!(
        msg.contains("out of range"),
        "expected the clean out-of-range fault for an accum assoc, got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// 2. Matrix construction and the immutable operations
// ---------------------------------------------------------------------------

#[test]
fn matrix_bounds_and_elements_are_read_through_the_surface() {
    let (mut prog, v) = run(&format!("main = {};", m3()));
    let (values, (low, high)) = matrix(&mut prog, &v);
    assert_eq!(low, (0, 0));
    assert_eq!(high, (2, 2));
    assert_eq!(values, (1..=9).map(f64::from).collect::<Vec<_>>());
}

#[test]
fn update_on_a_matrix_replaces_the_selected_cells_only() {
    let src = format!(
        "main = update {} [{}, {}];",
        m3(),
        assoc(0, 0, 10.0),
        assoc(2, 1, 20.0)
    );
    let (mut prog, v) = run(&src);
    let (values, (low, high)) = matrix(&mut prog, &v);
    assert_eq!((low, high), ((0, 0), (2, 2)), "the shape is preserved");
    assert_eq!(
        values,
        vec![10.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 20.0, 9.0],
        "cell (0,0) and cell (2,1) take the new values, the rest is untouched"
    );
}

#[test]
fn update_keeps_the_last_association_for_a_repeated_cell() {
    let src = format!(
        "main = update {} [{}, {}];",
        m3(),
        assoc(1, 1, 5.0),
        assoc(1, 1, 7.0)
    );
    let (mut prog, v) = run(&src);
    let (values, _) = matrix(&mut prog, &v);
    assert_eq!(values[4], 7.0, "the second association wins");
}

#[test]
fn update_leaves_the_source_matrix_unchanged() {
    // The updated array is read FIRST and the original SECOND: an in-place
    // update would leak the new value into the original's read.
    let src = format!(
        "main = (\\arr -> ((update arr [{}]) ! {}, \
          arr ! {})) {};",
        assoc(1, 1, 99.0),
        cell(1, 1),
        cell(1, 1),
        m3()
    );
    let (mut prog, v) = run(&src);
    let (updated, original) = pair_values(&mut prog, &v);
    assert_double(&prog, &updated, 99.0);
    assert_double(&prog, &original, 5.0);
    let _ = "the source keeps its element";
}

#[test]
fn accum_on_a_matrix_folds_the_associations_in_order() {
    let src = format!(
        "main = accum (\\ a -> \\ b -> a + b) {} [{}, {}, {}];",
        m3(),
        assoc(1, 1, 5.0),
        assoc(1, 1, 6.0),
        assoc(2, 2, 10.0)
    );
    let (mut prog, v) = run(&src);
    let (values, (low, high)) = matrix(&mut prog, &v);
    assert_eq!((low, high), ((0, 0), (2, 2)));
    assert_eq!(
        values,
        vec![1.0, 2.0, 3.0, 4.0, 16.0, 6.0, 7.0, 8.0, 19.0],
        "cell (1,1) accumulates twice (5 + 6 + its own 5)"
    );
}

#[test]
fn accum_array_builds_a_matrix_from_the_initial_value() {
    // 3x2 with initial 1.0: two associations land on two different cells, and
    // every other cell keeps the initial value.
    let src = format!(
        "main = accumArray (\\ a -> \\ b -> a + b) 1.0 {} [{}, {}];",
        b2(0, 0, 2, 1),
        assoc(0, 1, 10.0),
        assoc(1, 0, 100.0)
    );
    let (mut prog, v) = run(&src);
    let (values, (low, high)) = matrix(&mut prog, &v);
    assert_eq!((low, high), ((0, 0), (2, 1)));
    assert_eq!(
        values,
        vec![1.0, 11.0, 101.0, 1.0, 1.0, 1.0],
        "the initial value seeds every cell and the assocs fold on top"
    );
}

#[test]
fn array_builds_a_matrix_with_undefined_holes_for_unlisted_cells() {
    // `array` is element-polymorphic: unlisted positions are UNDEFINED elements
    // — a shared lazy callable that latches the clean "array: undefined array
    // element" fault when forced (GHC's `undefined`), not a `0.0` fill.
    let arr = format!(
        "array {} [{}, {}]",
        b2(0, 0, 1, 2),
        assoc(0, 1, 1.5),
        assoc(1, 2, 3.5)
    );
    // Bounds read back; the listed cells read their values through `!`.
    let src = format!(
        "main = (\\a -> (bounds a, (a ! {}, a ! {}))) ({arr});",
        cell(0, 1),
        cell(1, 2)
    );
    let (mut prog, v) = run(&src);
    let (bounds, cells) = pair_values(&mut prog, &v);
    let (low, high) = pair_values(&mut prog, &bounds);
    assert_eq!(int_pair(&mut prog, &low), (0, 0));
    assert_eq!(int_pair(&mut prog, &high), (1, 2));
    let (c1, c2) = pair_values(&mut prog, &cells);
    assert_double(&prog, &c1, 1.5);
    assert_double(&prog, &c2, 3.5);

    // Forcing an unlisted position faults cleanly (a fold over `elems`
    // forces every element; the unlisted holes latch on the first push).
    let msg = fault(&format!(
        "main = foldl (\\a -> \\b -> a + b) 0.0 (elems ({arr}));"
    ));
    assert!(
        msg.contains("array: undefined array element"),
        "expected the hole fault for an unlisted matrix cell, got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// 3. `ixmap` — reindexing between matrix shapes
// ---------------------------------------------------------------------------

#[test]
fn ixmap_transposes_a_three_by_two_matrix() {
    // 3x2 (rows 0..=2, cols 0..=1) reindexed into 2x3 with the transposing
    // index map. The sibling target covers 2x3 -> 3x2; this is the inverse
    // orientation, so an accidentally-symmetric implementation cannot pass
    // both.
    let src = format!(
        "main = ixmap {} (\\ p -> (snd p, fst p)) \
         (listArray {} [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);",
        b2(0, 0, 1, 2),
        b2(0, 0, 2, 1)
    );
    // `with_output` (the grown-stack helper): the program nests `ixmap` deep
    // enough that debug-build lowering needs more than libtest's default stack.
    let (values, (low, high)) = with_output(&src, matrix);
    assert_eq!((low, high), ((0, 0), (1, 2)), "the target bounds are 2x3");
    // Target (0,0)=s(0,0)=1, (0,1)=s(1,0)=3, (0,2)=s(2,0)=5, then the row 1.
    assert_eq!(values, vec![1.0, 3.0, 5.0, 2.0, 4.0, 6.0]);
}

#[test]
fn ixmap_with_shifted_bounds_reaches_the_source_cells_through_both_origins() {
    // Source 2x3 at origin (1,2), target 3x2 at origin (2,1) — the transpose of
    // the origin as well as of the shape, so the swap map alone lands on valid
    // source cells: target (i,j) -> source (j,i). Two `Ix` instances with
    // different origins are in play at once.
    //
    // The map stays a pure projection on purpose: arithmetic on a record
    // projection inside a λ-literal is not typeable today (`snd p - k` has
    // no Int operand to pin the literal), which is a general inference
    // limitation unrelated to arrays.
    let src = format!(
        "main = ixmap {} (\\ p -> (snd p, fst p)) \
         (listArray {} [10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);",
        b2(2, 1, 4, 2),
        b2(1, 2, 2, 4)
    );
    let (values, (low, high)) = with_output(&src, matrix);
    assert_eq!((low, high), ((2, 1), (4, 2)), "the target origin is (2,1)");
    // Target row-major: (2,1)->s(1,2)=10, (2,2)->s(2,2)=40, (3,1)->s(1,3)=20, …
    assert_eq!(values, vec![10.0, 40.0, 20.0, 50.0, 30.0, 60.0]);
}

#[test]
fn ixmap_faults_when_the_index_map_leaves_the_source_bounds() {
    // In Complete mode the remapped elements are lazy, so the out-of-range
    // source read happens when the element is demanded: read the cell.
    let msg = fault(&format!(
        "main = (ixmap {} (\\ p -> (0, 3)) {}) ! {};",
        b2(0, 0, 0, 0),
        m3(),
        cell(0, 0)
    ));
    assert!(
        msg.contains("out of range"),
        "expected the clean out-of-range fault for an ixmap read, got: {msg}"
    );
}

#[test]
fn a_reindexed_matrix_is_indexable_and_remappable_without_a_binding() {
    // Composing the surface with itself at one call site: the accessor over an
    // `ixmap` result, and an `ixmap` over an `ixmap` result. Both are ordinary
    // nests — the inner call is the outer call's ARGUMENT, not a recursive
    // reference to the definition being expanded — so neither may be rejected
    // as a "recursive class-constrained definition".
    let transposed = format!("(ixmap {} (\\ p -> (snd p, fst p)) {})", m3_bounds(), m3());
    // Transposed (1,0) is the source's (0,1) = 2.0.
    let value = with_output(
        &format!("main = {transposed} ! {};", cell(1, 0)),
        |prog, v| un_double(prog, v).unwrap_or_else(|| panic!("expected a Double, got {v:?}")),
    );
    assert_eq!(value, 2.0);

    // `transpose . transpose` is the identity, read without ever binding the
    // intermediate array to a name.
    let twice = format!(
        "(ixmap {b} (\\ p -> (snd p, fst p)) \
         (ixmap {b} (\\ p -> (snd p, fst p)) {m}))",
        b = m3_bounds(),
        m = m3()
    );
    let (values, (low, high)) = with_output(&format!("main = {twice};"), matrix);
    assert_eq!((low, high), ((0, 0), (2, 2)));
    assert_eq!(values, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
}

// ---------------------------------------------------------------------------
// 4. The 1-D surface's fault path in vector form (the shape `ix.rs` leaves out)
// ---------------------------------------------------------------------------

#[test]
fn vector_update_and_accum_preserve_the_declared_origin() {
    // Non-zero origin: the offsets are relative to `2`, so cell 2 is the first
    // stored element and cell 4 the last.
    let arr = "(listArray ((2, 4)) [10.0, 20.0, 30.0])";
    let (mut prog, v) = run(&format!(
        "main = accum (\\ a -> \\ b -> a + b) (update {arr} [(4, 1.0)]) \
           [(4, 30.0)];"
    ));
    let (values, (low, high)) = vector(&mut prog, &v);
    assert_eq!((low, high), (2, 4), "the origin survives both operations");
    assert_eq!(values, vec![10.0, 20.0, 31.0]);
}

// ---------------------------------------------------------------------------
// 5. The accessor in expression position, arrays as first-class values
// ---------------------------------------------------------------------------

#[test]
fn the_accessor_composes_inside_a_larger_expression() {
    // Every other assertion here reads one cell as the whole program. `!` is an
    // ordinary infix operator, so it must compose: two reads added together,
    // and a read whose index comes from a λ-parameter.
    assert_eq!(
        float_of(&format!(
            "main = ({} ! {}) + ({} ! {});",
            m3(),
            cell(0, 0),
            m3(),
            cell(1, 1)
        )),
        6.0
    );
    assert_eq!(
        float_of(&format!("main = (\\ i -> {} ! i) {};", m3(), cell(2, 0))),
        7.0
    );
}

#[test]
fn an_array_passes_through_a_function_as_a_value() {
    // Arrays are ordinary first-class values: a λ may take one and index it.
    // The parameter is typed `Array (Tuple2 Int Int) Double` by the ARGUMENT, so
    // the accessor inside the body dispatches to the array definition rather
    // than to a numeric fallback.
    let src = format!("main = (\\ m -> m ! {}) {};", cell(1, 2), m3());
    assert_eq!(float_of(&src), 6.0);
}

#[test]
fn the_accessor_feeds_a_condition() {
    // The read participates in a Bool expression, so the accessor's result must
    // be a `Double` the comparison can consume — not a wrapped or deferred value.
    assert_eq!(
        float_of(&format!(
            "main = if 4.0 < ({} ! {}) then 1.0 else 0.0;",
            m3(),
            cell(1, 1)
        )),
        1.0
    );
    assert_eq!(
        float_of(&format!(
            "main = if 4.0 > ({} ! {}) then 1.0 else 0.0;",
            m3(),
            cell(0, 0)
        )),
        1.0
    );
    // Written from the other side, so a comparison that ignored the operand
    // order cannot pass both directions.
    assert_eq!(
        float_of(&format!(
            "main = if 4.0 > ({} ! {}) then 1.0 else 0.0;",
            m3(),
            cell(1, 1)
        )),
        0.0
    );
}

// NOTE: an `if` condition may not BEGIN with a parenthesis (`if (x) > y then`
// is a parse error, `if y < (x) then` is not) — a pre-existing general grammar
// limitation of `if`, unrelated to arrays. The conditions above are therefore
// written comparison-first.

// ---------------------------------------------------------------------------
// 6. Q1: custom index types — reads keep using the language `Ix` instance
// ---------------------------------------------------------------------------

// The documented Q1 split: READS (`listArray` + `!`) call the `Ix` instance
// methods in the language, so a USER instance with trivial bodies runs and
// computes the offsets; CONSTRUCTION (`array` = `arrayFromAssocs`) resolves the
// bounds shape in the INTERPRETER, which only knows the prelude index
// shapes — so a custom index type faults cleanly ("unsupported index type")
// instead of being flattened.
#[test]
fn q1_user_ix_instances_drive_both_reads_and_construction() {
    // A user `Ix Idx` over a NULLARY type with deliberately trivial bodies.
    //
    // Haskell 2010 §4.3.2 requires every instance head to have the form
    // `T a1 … an` with DISTINCT type VARIABLES, so `instance Ix (Tuple2 Int
    // (Tuple2 Int Int))` is illegal — GHC 9.10.3 measures `Illegal instance
    // declaration`. A nullary data type is the legal shape (n = 0, no variables
    // to repeat), and it is the one this test needs: the read is driven entirely
    // by the user bodies, never by the interpreter's shape table, because the
    // interpreter does not know `Idx` at all.
    //
    // The read is forced through those bodies: `listArray` takes its size from
    // `rangeSize` (1) and `!` takes its offset from `index` (0) through
    // `checkedOffset`.
    // `deriving (Eq, Ord)` is REQUIRED, not decoration: Haskell 2010 §19.1
    // declares `class Ord i => Ix i`, so `instance Ix Idx` needs `instance Ord
    // Idx`. GHC 9.10.3 measures the same program WITHOUT it as
    // "No instance for 'Ord Idx' arising from the superclasses of an instance
    // declaration" — and rill now refuses it at the declaration too.
    let ix = r#"
        data Idx = Idx Double Double deriving (Eq, Ord);
        instance Ix Idx where {
            range b = [fst b];
            index b i = 0;
            inRange b i = true;
            rangeSize b = 1;
        }
    "#;
    let bounds = "(Idx 0.0 0.0, Idx 0.0 0.0)";
    let index = "Idx 0.0 0.0";

    // Read: `listArray bounds [7.5]` demands `rangeSize bounds` == 1 element,
    // then `! index` reads flat offset `index bounds index` == 0 -> 7.5.
    let (mut prog, v) = run(&format!(
        "{ix}\nbounds_ref = {bounds};\nix_ref = {index};\nmain = (listArray bounds_ref [7.5]) ! ix_ref;"
    ));
    assert_double(&prog, &v, 7.5);

    // Construction: GHC 9.10.3 ACCEPTS this too, and reads the value back
    // through the user's `index` (measured: `array bnds [(Idx 0 0, 9.0)]` then
    // `! (Idx 0 0)` prints 9.0). The interpreter used to fault here with
    // "unsupported index type" because construction offsets were resolved
    // against a shape table instead of the language-side `Ix` instance; that
    // fault left, and the test's expectation went with it.
    //
    // Kept as an assertion rather than deleted because it is the guarantee GHC
    // gives: what `array` stores, `!` reads back — through the SAME instance,
    // so a reader and a writer cannot disagree about the offset.
    let (mut prog, v) = run(&format!(
        "{ix}\nbounds_ref = {bounds};\nix_ref = {index};\nmain = (array bounds_ref [((Idx 0.0 0.0), 9.0)]) ! (Idx 0.0 0.0);"
    ));
    assert_double(&prog, &v, 9.0);
}
