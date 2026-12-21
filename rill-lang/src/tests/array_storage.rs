//! Immutable array storage primitives (Task 7): the flat, type-agnostic
//! `arrayFromList` / `arrayBounds` / `arrayElems` / `arrayIndexFlat` /
//! `arrayUpdate` / `arrayAccum` operations and the `FixedBuffer` bridge
//! (`arrayFromBuffer` / `bufferFromArray`).
//!
//! These tests drive the whole pipeline (infer → reduce → lower → interpreter)
//! through `test_eval`, asserting the resulting run result and the latched
//! fault channel for out-of-range flat indices.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::{ArenaRef, Value32 as Value};
use crate::ffi::ForeignRegistry;
use crate::register;
use crate::vm::Vm as WorldState;
use common::*;

/// Compile `src`, run it once via [`test_eval`] against an empty foreign
/// registry, and return the already-run program.
fn run(src: &str) -> WorldState<f32, 256> {
    run_with_ir(src).0
}

/// [`run`] plus the `Ir`, which a test needs to FORCE a lazy field.
///
/// A `Sum` field is a ref to an arena cell, and in `Complete` that cell may hold
/// a suspended application until something demands it — `(arrayBounds arr,
/// length (elems arr))` really does return a pair of thunks. Reading a field
/// without forcing it observes the thunk, not a wrong answer.
fn run_with_ir(src: &str) -> (WorldState<f32, 256>, crate::ir::Ir) {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    // `{-# MODE … #-}` is a FILE-HEADER pragma (Haskell 2010 §5.1 orders a
    // module `pragmas? header impdecls topdecls`), so it must stay BEFORE the
    // synthetic `import Data.Array` this helper adds.
    let src_full = if let Some(rest) = decls.strip_prefix("{-# MODE complete #-}\n") {
        format!("{{-# MODE complete #-}}\nimport Data.Array\n{rest}")
    } else if let Some(rest) = decls.strip_prefix("{-# MODE realtime #-}\n") {
        format!("{{-# MODE realtime #-}}\nimport Data.Array\n{rest}")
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

/// Compile `src`, run it once, and return the single run result's arena value
/// (cloned out of the program's arena).
fn run_value_output(src: &str) -> Value {
    output(&run(src))
}

/// Assert `src` evaluates to the LIFTED `Double` `want`.
///
/// `data Double = D# Double#` makes a typed result `Sum(D#, [Double#])`, so the
/// number is one projection down (`un_double`) — the same read the interpreter
/// performs when it forces an element.
fn assert_out_double(src: &str, want: f64) {
    let mut prog = run(src);
    let v = output(&prog);
    match un_double(&prog, &v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected a Double, got {v:?}"),
    }
}

/// Assert `src` evaluates to the LIFTED `Int` `want` (`Sum(I#, [Int#])`).
fn assert_out_int(src: &str, want: i64) {
    let mut prog = run(src);
    let v = output(&prog);
    match un_int(&prog, &v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected an Int, got {v:?}"),
    }
}

/// The single run result of an already-run program.
fn output(prog: &WorldState<f32, 256>) -> Value {
    let v = prog.result().expect("the run must produce a single result");
    prog.arena()
        .get(v)
        .expect("the result ref must resolve")
        .clone()
}

/// Run `src` expecting the latched value-track fault, returning its detail.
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

/// The two field refs of a `Tuple2` record output.
fn pair_refs(v: &Value) -> (ArenaRef, ArenaRef) {
    match v {
        Value::Sum(_, fields) if fields.len() == 2 => (fields[0], fields[1]),
        other => panic!("expected a Tuple2 record, got {other:?}"),
    }
}

/// The two field VALUES of a `Tuple2` record output, FORCING lazy fields.
///
/// In Complete mode a pair produced by the array surface carries suspended
/// applications in its fields; a test that wants the field's VALUE must demand
/// it, exactly as the program would.
fn pair_values(prog: &mut WorldState<f32, 256>, v: &Value) -> (Value, Value) {
    let (a, b) = pair_refs(v);
    let fa = prog.test_force(a);
    let fb = prog.test_force(b);
    (
        prog.arena().get(fa).expect("first resolves").clone(),
        prog.arena().get(fb).expect("second resolves").clone(),
    )
}

/// The `Double` payloads of a list VALUE, read through the arena.
///
/// A list is a `Cons` chain at run time; the helper walks it via `list_elems`.
/// A caller that holds a borrowed `&Value` passes the ref it already has
/// (`world.result()`); a borrowed value alone cannot name its slot.
fn list_floats_at(prog: &mut WorldState<f32, 256>, start: crate::arena::ArenaRef) -> Vec<f64> {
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

/// The `Double` payloads of the run result list, forcing a lazy spine.
fn list_floats_of_result(prog: &mut WorldState<f32, 256>) -> Vec<f64> {
    let r0 = prog.result().expect("no result");
    list_floats_at(prog, r0)
}

/// A one-dimensional array expression with bounds `0..=2` and elements
/// `[10.0, 20.0, 30.0]`.
const ARR_0_TO_2: &str = "(arrayFromList ((0, 2)) [10.0, 20.0, 30.0])";

/// Run a buffer-bridge program against the foreign generator registry (the
/// `square` generator is an FFI builtin) and return its live block.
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

/// Run a buffer-bridge program expecting a latched fault, returning its detail.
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
fn array_from_list_bounds_and_elems_read_back() {
    // Build an array and read both halves back through the primitives: the
    // bounds are the stored `Tuple2 i i` value, the elems the flat `List e`.
    let src = format!("main = (\\arr -> (arrayBounds arr, arrayElems arr)) {ARR_0_TO_2};");
    let mut prog = run(&src);

    let out = output(&prog);
    let (bounds_ref, elems_ref) = pair_refs(&out);
    // Both halves of the pair are lazy fields in Complete mode: force them as
    // the program would when it uses them.
    let fb = prog.test_force(bounds_ref);
    let bounds = prog.arena().get(fb).expect("bounds resolve").clone();
    let (lo, hi) = pair_values(&mut prog, &bounds);
    assert_eq!(integral(&prog, &lo), 0, "lower bound reads back");
    assert_eq!(integral(&prog, &hi), 2, "upper bound reads back");
    let fe = prog.test_force(elems_ref);
    assert_eq!(list_floats_at(&mut prog, fe), vec![10.0, 20.0, 30.0]);
}

#[test]
fn array_length_is_the_flat_element_count() {
    // `length` of an immutable array is its flat element count (the same
    // "direct primitive read" the Array storage model implies).
    let src = format!("main = length (elems {ARR_0_TO_2});");
    assert_out_int(&src, 3);
}

#[test]
fn array_index_flat_in_range_reads_the_element() {
    let src = format!("main = arrayIndexFlat {ARR_0_TO_2} 1;");
    assert_out_double(&src, 20.0);
}

#[test]
fn array_index_flat_out_of_range_is_a_clean_fault() {
    // Out-of-range flat indices take the latched fault channel: a
    // `ProcessError`, never a panic (design §Fault policy).
    let src = format!("main = arrayIndexFlat {ARR_0_TO_2} 3;");
    let msg = fault(&src);
    assert!(
        msg.contains("arrayIndexFlat") && msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn array_seed_fills_every_position_with_the_same_value() {
    // `arraySeed bounds init` is the M8 construction helper behind
    // `accumArray`: every position receives the seed. Reading the flat elems
    // back shows N copies of the seed.
    let src = "main = arrayElems (arraySeed ((0, 2)) 3 7.0);";
    let mut prog = run(src);
    assert_eq!(list_floats_of_result(&mut prog), vec![7.0, 7.0, 7.0]);
}

#[test]
fn array_seed_on_a_matrix_shape_seeds_every_cell() {
    // 2-D bounds `((0,0),(1,1))` — a 2x2 grid, row-major: four cells.
    let src = "main = arrayElems (arraySeed (((0, 0), (1, 1))) 4 2.5);";
    let mut prog = run(src);
    assert_eq!(list_floats_of_result(&mut prog), vec![2.5, 2.5, 2.5, 2.5]);
}

#[test]
fn array_seed_on_inverted_bounds_is_a_valid_empty_array() {
    // `lo > hi` is a VALID EMPTY array (Q3): zero elements, no fault.
    let src = "main = arrayElems (arraySeed ((0, -1)) 0 1.0);";
    let mut prog = run(src);
    assert_eq!(list_floats_of_result(&mut prog), vec![]);
    let src = "main = arrayBounds (arraySeed ((0, -1)) 0 1.0);";
    let mut prog = run(src);
    let out = output(&prog);
    let (lo, hi) = pair_values(&mut prog, &out);
    assert_eq!(integral(&prog, &lo), 0);
    assert_eq!(integral(&prog, &hi), -1);
}

#[test]
fn array_seed_takes_its_extent_from_the_language() {
    // `arraySeed bounds size init` fills `size` positions: the extent comes from
    // `rangeSize b` in the language, so the primitive never infers a shape from
    // the bounds' value — the same contract `Data.Array.Base` gives `newArray`.
    let src = "main = arrayElems (arraySeed ((0.5, 2.0)) 2 1.0);";
    let mut prog = run(src);
    let elems = list_floats_of_result(&mut prog);
    assert_eq!(elems, vec![1.0, 1.0], "both positions hold the seed");
}

#[test]
fn array_from_assocs_unlisted_positions_are_faulting_holes() {
    // M8: unlisted positions of an `arrayFromAssocs` array are ONE shared lazy
    // hole. A fold forces every element, so hitting an unlisted position
    // latches the clean "undefined array element" fault (GHC's `undefined`).
    let src =
        "main = foldl (\\a -> \\b -> a + b) 0.0 (arrayElems (array ((0, 3)) [(0, 1.5), (2, 3.5)]));";
    let msg = fault(src);
    assert!(
        msg.contains("array: undefined array element"),
        "expected the hole fault, got: {msg}"
    );
}

#[test]
fn array_from_assocs_length_does_not_force_holes() {
    // `length`/`arrayElems` read the element list WITHOUT forcing elements, so
    // an array full of holes still reports its flat size (the hole mechanism
    // only bites when a value is demanded).
    let src = "main = length (arrayElems (array ((0, 3)) [(0, 1.5), (2, 3.5)]));";
    assert_out_int(src, 4);
}

#[test]
fn array_from_assocs_last_association_for_a_cell_wins() {
    // The assocs are overlaid in order; a repeated index leaves the LAST value
    // (like `arrayUpdate`'s duplicate-offset rule, but index-typed).
    let src = "main = foldl (\\a -> \\b -> a + b) 0.0 (arrayElems (array ((0, 1)) [(0, 1.0), (0, 7.0), (1, 5.0)]));";
    let mut prog = run(src);
    assert_out_double(src, 12.0);
    let _ = prog;
}

#[test]
fn array_from_assocs_resolves_2d_cells_against_the_stored_bounds() {
    // Bounds `((1,2),(2,3))`: a 2x2 grid (rows 1-2, cols 2-3), row-major.
    // Cells resolve to offsets (1,2)->0, (1,3)->1, (2,2)->2, (2,3)->3; the
    // fold of all four listed values is 5.0+11.0+13.0+9.0 = 38.0.
    let src = "main = foldl (\\a -> \\b -> a + b) 0.0 (arrayElems (array (((1, 2), (2, 3))) [((1, 2), 5.0), ((1, 3), 11.0), ((2, 2), 13.0), ((2, 3), 9.0)]));";
    assert_out_double(src, 38.0);
}

#[test]
fn array_from_assocs_rejects_an_out_of_rectangle_cell() {
    // Bounds `((0,0),(2,1))` (3x2): cell (0,2) has a FLAT offset (2) inside the
    // 6-slot buffer, but column 2 exceeds the bounded rectangle — the
    // rectangle check fires before any flat-offset arithmetic (Q3).
    let src = "main = arrayElems (array (((0, 0), (2, 1))) [((0, 2), 1.0)]);";
    let msg = fault(src);
    assert!(
        msg.contains("arrayFromAssocs") && msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn array_from_assocs_takes_flat_offsets_from_the_language() {
    // The primitive no longer inspects the bounds' SHAPE: `array` computes each
    // flat offset with `Ix.index` in the language and hands over `[(Int, e)]`,
    // exactly as `Data.Array.Base` gives `unsafeArray` its list. So a bounds
    // value the old shape table called "unsupported" is just STORED now, and
    // the element lands at the offset the language named.
    // Offset 0 is listed; offset 1 is an UNLISTED position, which is the shared
    // lazy hole (forcing it faults "array: undefined array element"), so the
    // test reads the one cell the association named.
    let mut prog = run("main = arrayIndexFlat (arrayFromAssocs ((0.5, 2.0)) 2 [(0, 1.0)]) 0;");
    let v = output(&prog);
    match un_double(&prog, &v) {
        Some(f) => assert_eq!(f, 1.0),
        None => panic!("expected a Double, got {v:?}"),
    }
}

#[test]
fn array_from_assocs_on_inverted_bounds_is_a_valid_empty_array() {
    // (0,-1) is the canonical empty range: zero elements, no fault. The empty
    // assocs list is built by mapping over an inverted `range` — a typed empty
    // `List (Tuple2 Int Double)` (the bare `[]` literal defaults to `List Double`
    // and cannot unify with `List (Tuple2 Int e)`).
    let src =
        "main = arrayElems (arrayFromAssocs ((0, -1)) 0 (map (\\i -> (index ((0, -1)) i, 0.0)) (range ((1, 0)))));";
    let mut prog = run(src);
    assert_eq!(list_floats_of_result(&mut prog), vec![]);
}

#[test]
fn array_from_assocs_wide_range_with_few_assocs_builds_cheaply() {
    // One shared hole claimed by thousands of slots: no per-slot arena
    // allocation, so a wide unlisted range builds without exhaustion and the
    // listed cells are still addressable by flat footprint.
    let src = "main = length (arrayElems (array ((0, 999)) [(999, 3.5)]));";
    assert_out_int(src, 1000);
}

#[test]
fn array_update_returns_a_new_array_and_leaves_the_original_unchanged() {
    // The updated array is observed FIRST, the original SECOND: an in-place
    // update would leak the new element into the original's read.
    let src = format!(
        "main = (\\arr -> (arrayElems (arrayUpdate arr [(1, 99.0)]), arrayElems arr)) {ARR_0_TO_2};"
    );
    let mut prog = run(&src);

    let out = output(&prog);
    let (updated_ref, original_ref) = pair_refs(&out);
    assert_eq!(
        list_floats_at(&mut prog, updated_ref),
        vec![10.0, 99.0, 30.0],
        "arrayUpdate must return the updated array"
    );
    assert_eq!(
        list_floats_at(&mut prog, original_ref),
        vec![10.0, 20.0, 30.0],
        "arrayUpdate must not mutate the original array"
    );
}

#[test]
fn array_accum_returns_a_new_array_and_leaves_the_original_unchanged() {
    let src = format!(
        "main = (\\arr -> (arrayElems (arrayAccum arr (\\a -> \\b -> a + b) [(1, 5.0)]), arrayElems arr)) {ARR_0_TO_2};"
    );
    let mut prog = run(&src);

    let out = output(&prog);
    let (accumulated_ref, original_ref) = pair_refs(&out);
    assert_eq!(
        list_floats_at(&mut prog, accumulated_ref),
        vec![10.0, 25.0, 30.0],
        "arrayAccum applies the accumulator to the old value and the update"
    );
    assert_eq!(
        list_floats_at(&mut prog, original_ref),
        vec![10.0, 20.0, 30.0],
        "arrayAccum must not mutate the original array"
    );
}

#[test]
fn array_update_out_of_range_is_a_clean_fault() {
    let src = format!("main = arrayElems (arrayUpdate {ARR_0_TO_2} [(7, 99.0)]);");
    let msg = fault(&src);
    assert!(
        msg.contains("arrayUpdate") && msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn array_accum_out_of_range_is_a_clean_fault() {
    let src =
        format!("main = arrayElems (arrayAccum {ARR_0_TO_2} (\\a -> \\b -> a + b) [(5, 1.0)]);");
    let msg = fault(&src);
    assert!(
        msg.contains("arrayAccum") && msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn array_update_keeps_the_last_association_for_a_duplicate_offset() {
    // Two associations target the same flat offset: the last one wins.
    let src = format!("main = arrayElems (arrayUpdate {ARR_0_TO_2} [(1, 99.0), (1, 77.0)]);");
    let mut prog = run(&src);
    assert_eq!(
        list_floats_of_result(&mut prog),
        vec![10.0, 77.0, 30.0],
        "the last association for a duplicate flat offset wins"
    );
}

#[test]
fn array_update_resolves_associations_against_non_unit_lower_bounds() {
    // The association's `first` is an INDEX into the STORED bounds, resolved by
    // the interpreter against the shape — index 3 in `(2,4)` is offset 1, so
    // the second element (20.0) is replaced, not the fourth.
    // The primitive takes FLAT offsets now (`Data.Array.Base`'s `unsafeReplace`
    // contract); resolving an INDEX against the stored bounds is the language's
    // `update`, which calls `checkedOffset`/`Ix.index` through the dictionary.
    let src = "main = arrayElems (update (arrayFromList ((2, 4)) [10.0, 20.0, 30.0]) [(3, 99.0)]);";
    let mut prog = run(src);
    assert_eq!(
        list_floats_of_result(&mut prog),
        vec![10.0, 99.0, 30.0],
        "index 3 of (2,4) must resolve to offset 1"
    );
}

#[test]
fn array_update_rejects_an_out_of_rectangle_cell_even_with_an_in_range_flat() {
    // Bounds ((0,0),(2,1)) — a 3x2 grid, 6 elements. The cell (0,2) has flat
    // offset 2, which is INSIDE the 6-element storage, but column 2 is outside
    // the rectangle: the bounds-shape check fires first (Q3).
    // The LANGUAGE-level `update` resolves the cell through `checkedOffset`
    // (`Ix.index` plus the `inRange` test), which is where the rectangle check
    // lives — `Data.Array.Base`'s `(//)` does the same before handing
    // `unsafeReplace` flat offsets.
    let src = "main = arrayElems (update (arrayFromList (((0, 0), (2, 1))) [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]) [((0, 2), 99.0)]);";
    let msg = fault(src);
    assert!(
        msg.contains("arrayUpdate") && msg.contains("out of range"),
        "expected the clean out-of-rectangle fault, got: {msg}"
    );
}

#[test]
fn array_from_list_accepts_a_cons_built_list() {
    // In Complete mode `:` builds a lazy cons chain. `arrayFromList` walks it
    // (forcing each tail) and stores its elements — the canonical Haskell list
    // syntax must work, not fault. Before the central list-operand fix this
    // reported a fault; that was honest but still a divergence, so it is now
    // implemented.
    let src = "{-# MODE complete #-}\n\
               main = (length (elems (arrayFromList ((0, 2)) (1.0 : 2.0 : []))), \
                             arrayIndexFlat (arrayFromList ((0, 1)) (1.0 : 2.0 : [])) 1);";
    let (mut prog, ir) = run_with_ir(src);
    // A pair's fields are THUNKS until demanded (Complete's laziness), so
    // reading them is itself a demand — the same read `empty_array_…` makes.
    let (len_ref, second_ref) = pair_refs(&output(&prog));
    let len = common::field_value(&mut prog, &ir, len_ref);
    let second = common::field_value(&mut prog, &ir, second_ref);
    assert_eq!(
        un_int(&prog, &len),
        Some(2),
        "the chain : contributes 2 elements"
    );
    assert_eq!(un_double(&prog, &second), Some(2.0), "element 1 is 2.0");
}

#[test]
fn empty_array_has_the_empty_range_bounds_and_no_elements() {
    // The empty-array shape is `(lo, hi) = (0, -1)` — the conventional empty
    // range — with zero elements. Reading and indexing it are both defined
    // (indexing latches the clean fault).
    let empty = "(arrayFromList ((0, -1)) [])";
    let src = format!("main = (\\arr -> (arrayBounds arr, length (elems arr))) {empty};");
    let (mut prog, ir) = run_with_ir(&src);
    // The tuple's fields are THUNKS until demanded (Complete's laziness), so
    // reading one is itself a demand — these are the demands this test makes.
    let (bounds_ref, len_ref) = pair_refs(&output(&prog));
    let bounds = common::field_value(&mut prog, &ir, bounds_ref);
    let len = common::field_value(&mut prog, &ir, len_ref);
    let (lo, hi) = pair_values(&mut prog, &bounds);
    // `arrayFromList` stores the bounds value VERBATIM, so the empty range
    // reads back exactly as written. Both bounds stay on the `Int` track:
    // value arithmetic preserves `Int` operands (and `neg` keeps the operand's
    // track), so `-1` reaches the array as `Value::IntHash(-1)`. Before the
    // Int-preserving arithmetic change this was a `Double`, which the
    // interpreter accepted only through its integral-float tolerance.
    assert_eq!(integral(&prog, &lo), 0, "the empty lower bound reads back");
    assert_eq!(integral(&prog, &hi), -1, "the empty upper bound reads back");
    assert_eq!(integral(&prog, &len), 0, "the empty array has no elements");

    let msg = fault(&format!("main = arrayIndexFlat {empty} 0;"));
    assert!(
        msg.contains("out of range"),
        "expected the out-of-range fault, got: {msg}"
    );
}

#[test]
fn buffer_from_array_zero_pads_a_short_array() {
    // A three-element array bridged into a buffer fills the FIRST three samples
    // of the live block and zeroes the rest, so the output is deterministic.
    let got = run_buffer("main = bufferFromArray (arrayFromList ((0, 2)) [1.5, 2.5, 3.5]);");
    assert_eq!(&got[..3], &[1.5, 2.5, 3.5], "the array fills the head");
    assert!(
        got[3..].iter().all(|s| *s == 0.0),
        "the rest of the live block is zero-padded, got {:?}",
        &got[3..8]
    );
}

#[test]
fn buffer_from_array_rejects_an_array_longer_than_the_buffer() {
    // 300 elements do not fit a 256-sample block: a clean capacity fault, not
    // a silent truncation.
    let elems: Vec<String> = (0..300).map(|i| format!("{i}.0")).collect();
    let src = format!(
        "main = bufferFromArray (arrayFromList ((0, 299)) [{}]);",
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
    // `bufferFromArray (arrayFromBuffer b)` must equal `b`: the bridge copies
    // out and back without disturbing the samples.
    let direct = run_buffer("main = square 0.0 0.5 0.0;");
    let roundtrip = run_buffer("main = bufferFromArray (arrayFromBuffer (square 0.0 0.5 0.0));");
    assert_eq!(roundtrip, direct, "the bridge must preserve every sample");
}
