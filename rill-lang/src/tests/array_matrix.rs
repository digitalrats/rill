//! The reference DEMO for `Data.Array`: 2x2 and 3x3 `Array (Tuple2 Int Int) Double`
//! matrices, addressed by `Tuple2 Int Int` cells.
//!
//! Every assertion pins an actual VALUE, not just a shape: the matrices are the
//! canonical `[[1,2],[3,4]]` and `1..=9` grids, so a reader can check the demo by
//! eye. The four things the design's demo asks for are all here:
//!
//! 1. construction (`listArray`) and indexing (`!` / `index`, row-major),
//! 2. `assocs` — the cell/value pairing the storage order implies,
//! 3. transpose via `ixmap` (including its involution on a square matrix),
//! 4. accumulation via `accum` (fold into a matrix) and `accumArray` (build one).
//!
//! Structural equality/order on arrays is exercised at the end: `==`/`<` compare
//! bounds first and then the elements (the derived `Eq`/`Ord` path, no
//! hand-written instance needed), so `transpose . transpose == id` is checkable
//! inside the language.
//!
//! Deliberately NOT duplicated here (pinned by the sibling targets): the `Ix`
//! arithmetic and 1-D storage (`tests/ix.rs`, `tests/array_storage.rs`), the
//! fault policy and the per-function surface (`tests/array_immutable.rs`), and
//! the ST/buffer bridge (`tests/st_array.rs`, `tests/array_buffer.rs`).
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::{ArenaRef, Value32 as Value};
use crate::ffi::ForeignRegistry;
use crate::vm::Vm as WorldState;
use common::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Compile `src`, run it once, and hand the program plus its single result to
/// `f` — all on a thread with a generous stack.
///
/// # Why the dedicated thread
///
/// Lowering recurses once per nested call and scope, and a DEBUG-build
/// `lower_value_expected` frame is on the order of 80 KiB: the `ixmap` over
/// `ixmap` and the structural `==` chains this demo writes need more than
/// libtest's default ~2 MiB test thread. A stack overflow is an ABORT, not a
/// catchable panic — it would take the whole binary down and report a signal
/// instead of a diagnostic. `tests/arrow.rs` documents the same constraint for
/// the Arrow defaults and uses the same mitigation. The subject here is the
/// array surface, not stack arithmetic, so give the recursion room.
///
/// A [`WorldState`] owns `Rc`-backed arenas and is therefore not `Send`: the
/// world cannot outlive the thread, so `f` extracts plain data (numbers,
/// bools, vectors) instead.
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

/// Run `src` and return its single `Double` value (the demo's scalar results).
fn run_float(src: &str) -> f64 {
    with_output(src, |prog, v| {
        un_double(prog, v).unwrap_or_else(|| panic!("expected a Double, got {v:?}\nsrc:\n{src}"))
    })
}

/// Run `src` and return its single `Bool` value.
fn run_bool(src: &str) -> bool {
    with_output(src, |_prog, v| match v {
        other => other
            .as_bool()
            .unwrap_or_else(|| panic!("expected a Bool result, got {other:?}")),
        other => panic!("expected a Bool, got {other:?}\nsrc:\n{src}"),
    })
}

/// Run `src` and read its value output as a matrix.
#[allow(clippy::type_complexity)]
fn matrix_of(src: &str) -> (Vec<f64>, ((i64, i64), (i64, i64))) {
    with_output(src, matrix)
}

/// Run `src` and read its value output as an `assocs` list.
fn assocs_of(src: &str) -> Vec<((i64, i64), f64)> {
    with_output(src, assoc_pairs)
}

/// The single run result of an already-run program.
fn output(prog: &WorldState<f32, 256>) -> Value {
    let v = prog.result().expect("the run must produce a single result");
    prog.arena()
        .get(v)
        .expect("the result ref must resolve")
        .clone()
}

fn pair_values(prog: &mut WorldState<f32, 256>, v: &Value) -> (Value, Value) {
    pair_values_forced(prog, v)
}

fn int_pair(prog: &mut WorldState<f32, 256>, v: &Value) -> (i64, i64) {
    let (lo, hi) = pair_values(prog, v);
    (integral(&prog, &lo), integral(&prog, &hi))
}

/// `(flat elements, ((lo1, hi1), (lo2, hi2)))` of a matrix value.
#[allow(clippy::type_complexity)]
fn matrix(prog: &mut WorldState<f32, 256>, v: &Value) -> (Vec<f64>, ((i64, i64), (i64, i64))) {
    let fields = match v {
        Value::Sum(0, fields) if fields.len() == 4 => fields.clone(),
        other => panic!("expected Array constructor Sum(0, ..), got {other:?}"),
    };
    let lo_ref = prog.test_force(fields[0]);
    let hi_ref = prog.test_force(fields[1]);
    let hash = prog.test_force(fields[3]);
    let elems = match prog.arena().get(hash) {
        Some(Value::ArrayHash { elems }) => elems.clone(),
        other => panic!("expected ArrayHash payload, got {other:?}"),
    };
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
    let low = prog.arena().get(lo_ref).expect("bounds resolve").clone();
    let high = prog.arena().get(hi_ref).expect("bounds resolve").clone();
    (values, (int_pair(prog, &low), int_pair(prog, &high)))
}

/// The `((row, col), value)` pairs of an `assocs` list.
fn assoc_pairs(prog: &mut WorldState<f32, 256>, v: &Value) -> Vec<((i64, i64), f64)> {
    let _ = v;
    let start = prog.result().expect("the program produced no result");
    let elems: Vec<ArenaRef> = list_elems(prog, start);
    elems
        .iter()
        .map(|r| {
            let pair = prog.arena().get(*r).expect("assoc resolves").clone();
            let (ix, e) = pair_values(prog, &pair);
            let (i, j) = int_pair(prog, &ix);
            match un_double(prog, &e) {
                Some(f) => ((i, j), f),
                None => panic!("expected a Double element, got {e:?}"),
            }
        })
        .collect()
}

/// A 0-origin 2-D bounds expression `((0,0),(rows-1,cols-1))`.
fn bounds(rows: i64, cols: i64) -> String {
    format!("(((0, 0), ({}, {})))", rows - 1, cols - 1)
}

/// A `Tuple2 Int Int` cell literal.
fn cell(i: i64, j: i64) -> String {
    format!("({i}, {j})")
}

/// A `(cell, value)` association literal.
fn assoc(i: i64, j: i64, v: f64) -> String {
    format!("({}, {v:?})", cell(i, j))
}

/// A row-major `listArray` of a `rows x cols` matrix.
fn matrix_expr(rows: i64, cols: i64, values: &[f64]) -> String {
    let elems: Vec<String> = values.iter().map(|v| format!("{v:?}")).collect();
    format!("(listArray {} [{}])", bounds(rows, cols), elems.join(", "))
}

/// The square 2x2 demo matrix `[[1,2],[3,4]]`.
fn m2() -> String {
    matrix_expr(2, 2, &[1.0, 2.0, 3.0, 4.0])
}

/// The 3x3 demo matrix `1..=9`.
fn m3() -> String {
    matrix_expr(3, 3, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0])
}

/// The transposing `ixmap` of a `size x size` 0-origin matrix expression.
///
/// Parenthesized: `!` and `==` must not be swallowed by the call's argument
/// list (`f a b c ! d` would read `c ! d` as the third argument).
fn transpose_expr(m: &str, size: i64) -> String {
    format!(
        "(ixmap {} (\\ p -> (snd p, fst p)) {m})",
        bounds(size, size)
    )
}

// ---------------------------------------------------------------------------
// 1. The 2x2 demo
// ---------------------------------------------------------------------------

#[test]
fn two_by_two_indexes_every_cell_and_reads_the_shape() {
    let (values, (low, high)) = matrix_of(&format!("main = {};", m2()));
    assert_eq!(low, (0, 0));
    assert_eq!(high, (1, 1));
    assert_eq!(values, vec![1.0, 2.0, 3.0, 4.0], "row-major storage order");

    // Every cell through `!`, and the same cells through the prefix `(!)` —
    // one function, two spellings.
    for (i, j, want) in [(0, 0, 1.0), (0, 1, 2.0), (1, 0, 3.0), (1, 1, 4.0)] {
        let src = format!("main = {} ! {};", m2(), cell(i, j));
        assert_eq!(run_float(&src), want, "`!` at cell ({i},{j})");
        let src = format!("main = (!) {} {};", m2(), cell(i, j));
        assert_eq!(run_float(&src), want, "`(!)` at cell ({i},{j})");
    }
}

#[test]
fn two_by_two_assocs_pair_each_cell_with_its_value() {
    let pairs = assocs_of(&format!("main = assocs {};", m2()));
    assert_eq!(
        pairs,
        vec![((0, 0), 1.0), ((0, 1), 2.0), ((1, 0), 3.0), ((1, 1), 4.0)],
        "the pairings follow the row-major storage order"
    );
}

#[test]
fn two_by_two_transpose_swaps_the_off_diagonal_cells() {
    let (values, (low, high)) = matrix_of(&format!("main = {};", transpose_expr(&m2(), 2)));
    assert_eq!(
        (low, high),
        ((0, 0), (1, 1)),
        "a square transpose keeps the shape"
    );
    assert_eq!(
        values,
        vec![1.0, 3.0, 2.0, 4.0],
        "the off-diagonal cells swap, the diagonal cells stay"
    );
    // Written out cell by cell: the transposed (0,1) is the original (1,0).
    let src = format!("main = {} ! {};", transpose_expr(&m2(), 2), cell(0, 1));
    assert_eq!(run_float(&src), 3.0);
}

// ---------------------------------------------------------------------------
// 2. The 3x3 demo
// ---------------------------------------------------------------------------

#[test]
fn three_by_three_indexes_every_cell_row_major() {
    // All nine cells, written as a 3x3 grid so the row-major flattening is
    // visible in the assertion itself.
    let grid = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]];
    for (i, row) in grid.iter().enumerate() {
        for (j, want) in row.iter().enumerate() {
            let src = format!("main = {} ! {};", m3(), cell(i as i64, j as i64));
            assert_eq!(run_float(&src), *want, "cell ({i},{j})");
        }
    }
}

#[test]
fn three_by_three_assocs_pair_every_cell_with_its_value() {
    let pairs = assocs_of(&format!("main = assocs {};", m3()));
    let expected: Vec<((i64, i64), f64)> = (0..3)
        .flat_map(|i| (0..3).map(move |j| ((i, j), (i * 3 + j + 1) as f64)))
        .collect();
    assert_eq!(pairs, expected);
}

#[test]
fn three_by_three_element_sum_folds_the_element_list() {
    // `elems` is the storage list, so folding it sums the matrix: 1 + … + 9.
    let src = format!("main = foldl (\\ a -> \\ b -> a + b) 0.0 (elems {});", m3());
    assert_eq!(run_float(&src), 45.0);
}

#[test]
fn three_by_three_transpose_is_the_mirrored_grid() {
    let (values, (low, high)) = matrix_of(&format!("main = {};", transpose_expr(&m3(), 3)));
    assert_eq!((low, high), ((0, 0), (2, 2)));
    assert_eq!(
        values,
        vec![1.0, 4.0, 7.0, 2.0, 5.0, 8.0, 3.0, 6.0, 9.0],
        "columns become rows"
    );
    // A few cells of the mirrored grid, checked individually.
    for (i, j, want) in [(0, 1, 4.0), (1, 0, 2.0), (2, 2, 9.0), (1, 2, 8.0)] {
        let src = format!("main = {} ! {};", transpose_expr(&m3(), 3), cell(i, j));
        assert_eq!(run_float(&src), want, "transposed cell ({i},{j})");
    }
}

#[test]
fn transpose_is_an_involution_checked_with_structural_equality() {
    // `transpose . transpose == id`, asserted INSIDE the language: `==` on an
    // `Array` compares the stored bounds and then the elements.
    let twice = transpose_expr(&transpose_expr(&m3(), 3), 3);
    assert!(
        run_bool(&format!("main = {twice} == {};", m3())),
        "double transpose must reconstruct the original matrix"
    );
    // `/=` is §9's spelling of the `Eq` method; `!=` is not a Haskell name.
    assert!(!run_bool(&format!("main = {twice} /= {};", m3())));
    // A single transpose is NOT the original.
    assert!(!run_bool(&format!(
        "main = {} == {};",
        transpose_expr(&m3(), 3),
        m3()
    )));
}

// ---------------------------------------------------------------------------
// 3. Accumulation into and from matrices
// ---------------------------------------------------------------------------

#[test]
fn accum_folds_associations_into_the_demo_matrix() {
    // `accum (+)` over a 3x3: cell (0,0) += 10, cell (1,1) += 5 then += 6,
    // cell (2,2) += 100.
    let src = format!(
        "main = accum (\\ a -> \\ b -> a + b) {} [{}, {}, {}, {}];",
        m3(),
        assoc(0, 0, 10.0),
        assoc(1, 1, 5.0),
        assoc(1, 1, 6.0),
        assoc(2, 2, 100.0)
    );
    let (values, (low, high)) = matrix_of(&src);
    assert_eq!((low, high), ((0, 0), (2, 2)), "the source shape is kept");
    assert_eq!(
        values,
        vec![11.0, 2.0, 3.0, 4.0, 16.0, 6.0, 7.0, 8.0, 109.0],
        "cell (1,1) folds twice (5 + 6 + its own 5)"
    );
}

#[test]
fn accum_array_builds_the_demo_matrix_from_associations() {
    // The assoc-list constructor: every cell starts at the seed `0.0`, and a
    // repeated cell folds. A 2x2 grid, so the result reads as a matrix.
    let src = format!(
        "main = accumArray (\\ a -> \\ b -> a + b) 0.0 {} [{}, {}, {}, {}];",
        bounds(2, 2),
        assoc(0, 0, 1.0),
        assoc(0, 1, 2.0),
        assoc(0, 1, 3.0),
        assoc(1, 0, 4.0)
    );
    let (values, (low, high)) = matrix_of(&src);
    assert_eq!((low, high), ((0, 0), (1, 1)));
    assert_eq!(
        values,
        vec![1.0, 5.0, 4.0, 0.0],
        "cell (0,1) accumulates to 2 + 3, cell (1,1) keeps the seed"
    );
}

#[test]
fn a_transposed_matrix_accumulates_into_its_own_shape() {
    // Accumulation after a reindex: the associations address the TRANSPOSED
    // grid, so cell (0,1) of the result is the original (1,0) plus the increment.
    let src = format!(
        "main = accum (\\ a -> \\ b -> a + b) {} [{}];",
        transpose_expr(&m2(), 2),
        assoc(0, 1, 10.0)
    );
    let (values, _) = matrix_of(&src);
    assert_eq!(
        values,
        vec![1.0, 13.0, 2.0, 4.0],
        "3 + 10 at transposed (0,1)"
    );
}

// ---------------------------------------------------------------------------
// 4. Structural equality and order on arrays
// ---------------------------------------------------------------------------

#[test]
fn structural_equality_compares_bounds_first_then_elements() {
    // Same bounds and elements: equal. One element different: unequal. Same
    // elements at different bounds: unequal (the bounds are part of the value).
    let same = m3();
    assert!(run_bool(&format!("main = {same} == {same};")));
    assert!(!run_bool(&format!(
        "main = {same} == {};",
        matrix_expr(3, 3, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 99.0])
    )));
    // Same four elements at a different shape (2x2 vs 1x4): unequal, because
    // the bounds are part of the array value.
    let square = matrix_expr(2, 2, &[1.0, 2.0, 3.0, 4.0]);
    let row = matrix_expr(1, 4, &[1.0, 2.0, 3.0, 4.0]);
    assert!(!run_bool(&format!("main = {square} == {row};")));
}

#[test]
fn structural_order_is_lexicographic_over_assocs() {
    // Two arrays with the same bounds compare element by element,
    // lexicographically: [1,2,3,9] is greater than [1,2,3,4].
    let a = matrix_expr(2, 2, &[1.0, 2.0, 3.0, 4.0]);
    let b = matrix_expr(2, 2, &[1.0, 2.0, 3.0, 9.0]);
    assert!(run_bool(&format!("main = {a} < {b};")));
    assert!(run_bool(&format!("main = {b} > {a};")));
    assert!(!run_bool(&format!("main = {b} < {a};")));
    // THE ORDER IS "assocs, lexicographically" — NOT "bounds first, then
    // elements", and the difference is observable.
    //
    // Haskell 2010 §14.6 writes the instance over the association list:
    //
    //     instance (Ix a, Ord b) => Ord (Array a b) where  a <= a' = assocs a <= assocs a'
    //
    // and `assocs` is a list of `(index, value)` PAIRS, so an index difference
    // outranks a value difference anywhere in the list, and the bounds are its
    // LAST entries, not a prefix. MEASURED on GHC 9.10.3 for the two arrays
    // below: `narrower < wider` is `False` and `compare narrower wider` is `GT`,
    // because the first difference is at position 2 — `((0,2),3.0)` for `wider`
    // against `((1,0),3.0)` for `narrower`, and `(0,2) < (1,0)` makes `wider` the
    // SMALLER array. Bounds-first would have answered the opposite way, which is
    // what this assertion used to claim.
    let narrower = matrix_expr(2, 2, &[1.0, 2.0, 3.0, 4.0]);
    let wider = matrix_expr(2, 3, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    assert!(!run_bool(&format!("main = {narrower} < {wider};")));
    assert!(run_bool(&format!("main = {wider} < {narrower};")));
    // `compare` directly, both directions: `GT` for the first, `LT` back.
    assert!(run_bool(&format!("main = {wider} < {narrower};")));
    assert!(run_bool(&format!(
        "main = compare {narrower} {wider} == GT;"
    )));
    assert!(run_bool(&format!(
        "main = compare {wider} {narrower} == LT;"
    )));

    // The same shape, and it is where "bounds first" visibly disagrees with
    // "assocs": the bounds say `(0,0)..(0,0)` < `(0,0)..(0,1)`, but the FIRST
    // pair already differs — `((0,0),9.0)` against `((0,0),1.0)` — so the
    // element decides and `[9.0]` is GREATER. GHC 9.10.3: `False`, `GT`.
    let greater_first = matrix_expr(1, 1, &[9.0]);
    let smaller_first = matrix_expr(1, 2, &[1.0, 0.0]);
    assert!(!run_bool(&format!(
        "main = {greater_first} < {smaller_first};"
    )));
    assert!(run_bool(&format!(
        "main = compare {greater_first} {smaller_first} == GT;"
    )));
}
