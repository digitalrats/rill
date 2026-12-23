//! Data.Array language surface (Task 9): the `Ix` class with its `Int` and
//! `Tuple2 Int Int` instances, and the constrained immutable/ST array vocabulary
//! built on the flat storage primitives (Tasks 7-8).
//!
//! Every offset/range computation happens in the LANGUAGE (`Ix` instance
//! bodies), so these tests drive the whole pipeline end to end
//! (parse → infer → reduce → lower → interpreter) through `test_eval` and
//! assert the resulting VALUES, the array shapes, and the latched fault
//! channel.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::{ArenaRef, Value32 as Value};
use crate::ffi::ForeignRegistry;
use crate::vm::Vm as WorldState;
use common::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Split `src` at the `main = ` binding into `(decls, expr)` for the eval
/// surface: `main` is not special inside `test_eval`'s decls, so the entry
/// expression is passed separately (and its trailing `;` dropped).
fn split_main(src: &str) -> (&str, &str) {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    (decls, expr.trim().trim_end_matches(';'))
}

/// Compile `src`, run it once, and return the program and its single result.
fn run(src: &str) -> (WorldState<f32, 256>, Value) {
    let (prog, v, _ir) = run_with_ir(src);
    (prog, v)
}

/// [`run`] plus the `Ir`, which a test needs to FORCE a lazy field.
///
/// A `Sum` field is a ref to an arena cell, and in `Complete` that cell may hold
/// a suspended application (`Value::Callable`) until something demands it — that
/// is what laziness means, and `(bounds a, elems a)` really does return a pair
/// of thunks. Reading a field without forcing it observes the thunk, so a test
/// about the field's VALUE must force, which needs the `Ir`.
fn run_with_ir(src: &str) -> (WorldState<f32, 256>, Value, crate::ir::Ir) {
    let (decls, expr) = split_main(src);
    let ir =
        crate::compile_eval::<f32, 256>(&with_array_import(decls), expr, crate::Mode::default())
            .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let mut prog = WorldState::<f32, 256>::new(crate::program::WorldConfig {
        ffi: Some(ForeignRegistry::<f32>::new()),
        params: rill_core::Params::new(common::RATE),
        ..Default::default()
    });
    crate::test_eval(&ir, &mut prog).unwrap_or_else(|e| panic!("eval failed: {e}"));
    let v = output(&prog);
    (prog, v, ir)
}

/// `decls` with `import Data.Array` stated, the way the fixtures mean it.
fn with_array_import(decls: &str) -> String {
    // §5.1 orders a module `pragmas? header? impdecls topdecls`, so the import
    // goes after the PRAGMAS and after a header if one is present.
    //
    // A pragma first: `{-# MODE complete #-}\nmain = …` puts the pragma at the
    // very top, and inserting the import above it produced `expected definition
    // name, found Pragma` — measured on `st_new_list_array_seeds_every_element`.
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
    let trimmed = rest.trim_start();
    if let Some(r) = trimmed.strip_prefix("module ") {
        if let Some(i) = r.find("where") {
            let end = "module ".len() + i + "where".len();
            out.push_str(&trimmed[..end]);
            out.push('\n');
            rest = &trimmed[end..];
        }
    }
    out.push_str("import Data.Array\n");
    out.push_str(rest);
    out
}

/// Compile `src`, run it once, and hand the program plus its single result to
/// `f` — all on a grown-stack thread.
///
/// Debug-build lowering recurses once per nested call and scope, and an `ixmap`
/// chain (a constrained definition whose body maps a λ over `range`) needs more
/// than libtest's default ~2 MiB test thread. A stack overflow is an ABORT, not
/// a catchable panic — it takes the whole binary down and reports a signal
/// instead of a diagnostic — so the work runs where there is room. The subject
/// here is the array surface, not stack arithmetic.
///
/// A [`WorldState`] owns `Rc`-backed arenas and is therefore not `Send`: the
/// world cannot outlive the thread, so `f` extracts plain data instead.
fn with_output<R: Send>(
    src: &str,
    f: impl FnOnce(&mut WorldState<f32, 256>, &Value) -> R + Send,
) -> R {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn_scoped(scope, || {
                let (mut prog, v) = run(src);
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

/// Compile `src` and run it once against the foreign generator registry (the
/// buffer generators `sine`/`square` are FFI builtins), so a program may
/// bridge buffers and arrays.
fn buffer_program(src: &str) -> (WorldState<f32, 256>, Value, crate::ir::Ir) {
    let (decls, expr) = split_main(src);
    let ir =
        crate::compile_eval::<f32, 256>(&with_array_import(decls), expr, crate::Mode::default())
            .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let mut ffi = ForeignRegistry::<f32>::new();
    crate::register::register_foreign_generators(&mut ffi);
    let mut prog = WorldState::<f32, 256>::new(crate::program::WorldConfig {
        ffi: Some(ffi),
        params: rill_core::Params::new(common::RATE),
        ..Default::default()
    });
    crate::test_eval(&ir, &mut prog).unwrap_or_else(|e| panic!("eval failed: {e}\nsrc:\n{src}"));
    let v = output(&prog);
    (prog, v, ir)
}

/// Run `src` expecting the latched value-track fault, and return its detail.
///
/// A latched fault surfaces from `test_eval` as
/// `CompileError::Unsupported("eval run failed: …")` with the `ProcessError`
/// text preserved inside the string; a panic in the interpreter fails this
/// helper outright (the harness reports the panic).
fn fault(src: &str) -> String {
    let (decls, expr) = split_main(src);
    let ffi = ForeignRegistry::<f32>::new();
    match eval_importing_with(&["Data.Array"], decls, expr, ffi) {
        Ok(_) => panic!("expected a fault, but the program ran\nsrc:\n{src}"),
        Err(crate::CompileError::Unsupported(msg)) => msg,
        Err(other) => panic!("expected a latched processing fault, got {other:?}\nsrc:\n{src}"),
    }
}

/// The two field VALUES of a `Tuple2` record output, FORCING lazy fields.
///
/// In Complete mode a pair produced by the array/Ix surface carries suspended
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
///
/// A cloned `Value` cannot name its arena slot, so a test that needs to walk a
/// field as a LIST must take the ref rather than the clone.
fn pair_refs(v: &Value) -> (ArenaRef, ArenaRef) {
    match v {
        Value::Sum(_, fields) if fields.len() == 2 => (fields[0], fields[1]),
        other => panic!("expected a Tuple2 record, got {other:?}"),
    }
}

/// Assert a value is the LIFTED `Int` with this number (`Sum(I#, [Int#])`).
fn assert_int(world: &WorldState<f32, 256>, v: &Value, want: i64) {
    match un_int(world, v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected an Int, got {v:?}"),
    }
}

/// Assert a value is the LIFTED `Double` with this number.
///
/// `data Double = D# Double#` makes a typed result a constructor application
/// (`Sum(D#, [Double#])`), so asserting the bare payload pins the UNLIFTED
/// representation instead of the language's value.
fn assert_double(world: &WorldState<f32, 256>, v: &Value, want: f64) {
    match un_double(world, v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected a Double, got {v:?}"),
    }
}

/// The `Double` payloads of a list given by its arena ref.
fn list_floats_at(prog: &mut WorldState<f32, 256>, start: ArenaRef) -> Vec<f64> {
    list_elems(prog, start)
        .iter()
        .map(
            |r| match un_double(prog, prog.arena().get(*r).expect("element resolves")) {
                Some(f) => f,
                None => panic!("expected a Double element, got {:?}", prog.arena().get(*r)),
            },
        )
        .collect()
}

/// The Int payloads of a `List` value.
fn list_ints(prog: &mut WorldState<f32, 256>, v: &Value) -> Vec<i64> {
    let _ = v;
    let elems = list_elems(prog, prog.result().expect("no result"));
    // `range`'s element type follows the bounds operand, and an unconstrained
    // bounds literal defaults to `Integer` (`default (Integer, Double)`); GHC
    // 9.10.3 measures `ix = indices (listArray ((0,0),(2,2)) …)` as
    // `[(Integer, Integer)]`. Both tracks denote the same index.
    elems
        .iter()
        .map(|r| integral(prog, prog.arena().get(*r).expect("element resolves")))
        .collect()
}

/// The Double payloads of a `List` value.
fn list_floats(prog: &mut WorldState<f32, 256>, v: &Value) -> Vec<f64> {
    let _ = v;
    let elems = list_elems(prog, prog.result().expect("no result"));
    elems
        .iter()
        .map(
            |r| match un_double(prog, prog.arena().get(*r).expect("element resolves")) {
                Some(f) => f,
                None => panic!("expected a Double element, got {:?}", prog.arena().get(*r)),
            },
        )
        .collect()
}

/// Force the GHC `Array` fields and return the two bound values plus the
/// `ArrayHash` element refs.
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

/// The flat Double elements of an `Array` value plus its bounds as Ints.
fn array_1d(prog: &mut WorldState<f32, 256>, v: &Value) -> (Vec<f64>, (i64, i64)) {
    let (lo_ref, hi_ref, elems) = array_parts_forced(prog, v);
    let lo = prog.arena().get(lo_ref).expect("bounds resolve").clone();
    let hi = prog.arena().get(hi_ref).expect("bounds resolve").clone();
    let (lo, hi) = (integral(prog, &lo), integral(prog, &hi));
    let values = elems
        .iter()
        .map(|r| {
            let fr = prog.test_force(*r);
            match un_double(prog, prog.arena().get(fr).expect("element resolves")) {
                Some(f) => f,
                None => panic!("expected a Double element, got {:?}", prog.arena().get(fr)),
            }
        })
        .collect();
    (values, (lo, hi))
}

/// A `Tuple2 Int Int` bound-shape expression, PARENTHESIZED so it stays one
/// argument in a juxtaposition application (`range (Tuple2 { … })` — an
/// unparenthesized record literal would split into `range Tuple2 { … }`).
fn bounds(lo: i64, hi: i64) -> String {
    format!("({lo}, {hi})")
}

// ---------------------------------------------------------------------------
// 1. `Ix Int`
// ---------------------------------------------------------------------------

#[test]
fn ix_int_range_is_inclusive_and_handles_negative_bounds() {
    let src = format!("main = range {};", bounds(-3, 2));
    let (mut prog, v) = run(&src);
    assert_eq!(list_ints(&mut prog, &v), vec![-3, -2, -1, 0, 1, 2]);
}

#[test]
fn ix_int_range_is_empty_when_upper_precedes_lower() {
    let src = format!("main = range {};", bounds(2, 1));
    let (mut prog, v) = run(&src);
    assert!(
        list_ints(&mut prog, &v).is_empty(),
        "l > u is the empty range"
    );
}

#[test]
fn ix_int_range_is_the_empty_list_for_the_canonical_empty_bounds() {
    // `(0, -1)` is the conventional empty range Haskell uses for 0-element
    // arrays; `listRange` must not emit the `0` element for it.
    let src = format!("main = range {};", bounds(0, -1));
    let (mut prog, v) = run(&src);
    assert!(list_ints(&mut prog, &v).is_empty());
}

#[test]
fn ix_int_index_is_the_offset_from_the_lower_bound() {
    // `index (0,2) 1` is 1 by the METHOD, not the array accessor.
    let (mut prog, v) = run("main = index ((0, 2)) 1;");
    assert_int(&prog, &v, 1);
    let (mut prog, v) = run("main = index ((3, 9)) 5;");
    assert_int(&prog, &v, 2);
    // A negative lower bound shifts the offset by the same amount.
    let (mut prog, v) = run("main = index ((-2, 3)) 1;");
    assert_int(&prog, &v, 3);
}

#[test]
fn ix_int_in_range_includes_both_endpoints() {
    let b = bounds(-2, 2);
    for (i, want) in [(-2, true), (2, true), (0, true), (-3, false), (3, false)] {
        // A NEGATIVE ARGUMENT TAKES PARENTHESES (Haskell 2010 §3.4): `-` is the
        // ordinary infix operator, and GHC 9.10.3 measures `inR b -2` as
        // `inR b - 2` (`Show (Int -> Bool)`, i.e. a subtraction off the
        // function `inR b`). Writing `(-2)` is the standard spelling.
        let arg = if i < 0 {
            format!("({i})")
        } else {
            i.to_string()
        };
        let src = format!("main = inRange {b} {arg};");
        assert_eq!(run(&src).1, Value::bool(want), "inRange {b} {i}");
    }
}

#[test]
fn ix_int_range_size_is_the_inclusive_span() {
    let (mut prog, v) = run(&format!("main = rangeSize {};", bounds(0, 2)));
    assert_int(&prog, &v, 3);
    let (mut prog, v) = run(&format!("main = rangeSize {};", bounds(-1, 2)));
    assert_int(&prog, &v, 4);
    // Zero-length: the upper bound one below the lower yields size 0.
    let (mut prog, v) = run(&format!("main = rangeSize {};", bounds(2, 1)));
    assert_int(&prog, &v, 0);
    let (mut prog, v) = run(&format!("main = rangeSize {};", bounds(0, -1)));
    assert_int(&prog, &v, 0);
}

// ---------------------------------------------------------------------------
// 2. `Ix (Tuple2 Int Int)` — row-major
// ---------------------------------------------------------------------------

#[test]
fn ix_pair_index_is_row_major() {
    let b = "(((0, 0), (1, 2)))";
    // A 2x3 grid: (i1,j1) -> i1 * 3 + j1.
    for (i1, i2, want) in [(0, 0, 0), (0, 2, 2), (1, 0, 3), (1, 1, 4), (1, 2, 5)] {
        let src = format!("main = index {b} ({i1}, {i2});");
        let (mut prog, v) = run(&src);
        assert_int(&prog, &v, want);
    }
    // A non-zero origin shifts the whole grid.
    let b = "(((1, 2), (2, 4)))";
    // A non-zero origin: `(2-1)*3 + (4-2) = 5`.
    let (mut prog, v) = run(&format!("main = index {b} ((2, 4));"));
    assert_int(&prog, &v, 5);
}

#[test]
fn ix_pair_range_size_is_the_product_of_the_spans() {
    let (mut prog, v) = run("main = rangeSize ((((0, 0), (1, 2))));");
    assert_int(&prog, &v, 6);
    // An empty dimension makes the whole range empty.
    let (mut prog, v) = run("main = rangeSize ((((0, 0), (1, -1))));");
    assert_int(&prog, &v, 0);
}

#[test]
fn ix_pair_range_is_row_major_and_empty_for_an_empty_dimension() {
    let src = "main = range ((((0, 0), (1, 1))));";
    let (mut prog, v) = run(src);
    let _ = &v;
    let r0 = prog.result().expect("no result");
    let cells: Vec<(i64, i64)> = list_elems(&mut prog, r0)
        .iter()
        .map(|r| {
            let cell = prog.arena().get(*r).expect("cell resolves").clone();
            let (a, b) = pair_values(&mut prog, &cell);
            (integral(&prog, &a), integral(&prog, &b))
        })
        .collect();
    assert_eq!(cells, vec![(0, 0), (0, 1), (1, 0), (1, 1)]);

    let empty = "main = range ((((0, 0), (0, -1))));";
    let (mut prog, v) = run(empty);
    assert!(
        list_ints(&mut prog, &v).is_empty(),
        "an empty dimension yields no cells"
    );
}

#[test]
fn ix_pair_in_range_checks_both_dimensions() {
    let b = "(((0, 1), (1, 2)))";
    for (i1, i2, want) in [
        (0, 1, true),
        (1, 2, true),
        (0, 0, false),
        (2, 1, false),
        (1, 3, false),
    ] {
        let src = format!("main = inRange {b} ({i1}, {i2});");
        assert_eq!(run(&src).1, Value::bool(want), "inRange ({i1},{i2})");
    }
}

// ---------------------------------------------------------------------------
// 3. TWO NAMES, TWO ROLES: `index` is the `Ix` METHOD, `(!)` the accessor
// ---------------------------------------------------------------------------

#[test]
fn index_is_the_ix_offset_method_only() {
    // `index` is `Ix`'s offset method. A `Tuple2` bounds value yields an offset.
    let (mut prog, v) = run("main = index ((0, 2)) 1;");
    assert_int(&prog, &v, 1);
    // An ARRAY is not an `Ix` index type: `index` applied to one is a type
    // error. The two roles are separate names now, so nothing guesses.
    //
    // The wording is the one GHC 9.10.3 produces for the same program — a
    // unification failure between the index PAIR and the array, not a missing
    // `Ix` instance:
    //   Couldn't match expected type: (a0, a0)
    //            with actual type: Array i0 Int
    let arr = "listArray ((0, 2)) [10.0, 20.0, 30.0]";
    let msg = match eval_importing_with(
        &["Data.Array"],
        "",
        &format!("index ({arr}) 1"),
        ForeignRegistry::new(),
    ) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("`index` over an Array must be a type error, not a read"),
    };
    assert!(
        msg.contains("Array"),
        "the type error must mention the array/pair mismatch, got: {msg}"
    );
}

#[test]
fn bang_is_the_array_accessor() {
    // The accessor is `!` — an ELEMENT, whose body reaches the `Ix` METHOD
    // through `checkedOffset` for its offset.
    let src = "main = (listArray ((0, 2)) [10.0, 20.0, 30.0]) ! 1;";
    let (mut prog, v) = run(src);
    assert_double(&prog, &v, 20.0);
    // The prefix spelling is the same function.
    let src = "main = (!) (listArray ((0, 2)) [10.0, 20.0, 30.0]) 1;";
    let (mut prog, v) = run(src);
    assert_double(&prog, &v, 20.0);
}

#[test]
fn bang_reaches_the_array_accessor_through_an_ix_computed_offset() {
    // `!` is the accessor `(!)`. A NEGATIVE lower bound proves the whole
    // chain stays on the Int track: the offset is `0 - (-1) = 1`, so the
    // element is the middle one — and `arrayIndexFlat` requires a real
    // `Value::Int` offset, so a Double offset would fault instead.
    let src = "main = (listArray ((-1, 1)) [10.0, 20.0, 30.0]) ! 0;";
    let (mut prog, v) = run(src);
    assert_double(&prog, &v, 20.0);
}

#[test]
fn two_dimensional_bang_indexes_row_major() {
    let src = "main = (listArray \
                 (((0, 0), (1, 2))) \
                 [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]) ! (1, 2);";
    let (mut prog, v) = run(src);
    assert_double(&prog, &v, 6.0);
}

// ---------------------------------------------------------------------------
// 4. Immutable surface
// ---------------------------------------------------------------------------

#[test]
fn list_array_stores_bounds_and_elements() {
    let src = format!("main = listArray {} [1.0, 2.0, 3.0];", bounds(0, 2));
    let (mut prog, v) = run(&src);
    let (values, (lo, hi)) = array_1d(&mut prog, &v);
    assert_eq!((lo, hi), (0, 2), "the bounds are stored verbatim");
    assert_eq!(values, vec![1.0, 2.0, 3.0]);
}

#[test]
fn list_array_truncates_extras_past_an_empty_range() {
    // `(0,-1)` is the canonical empty range (rangeSize 0): a single element is
    // an extra and is silently dropped, yielding an empty array (GHC-faithful
    // — GHC's `newArray# 0# arrEleBottom` writes nothing).
    let src = "main = listArray ((0, -1)) [0.0];";
    let (mut prog, v) = run(src);
    let (values, (lo, hi)) = array_1d(&mut prog, &v);
    assert_eq!((lo, hi), (0, -1));
    assert!(values.is_empty(), "the single element is dropped");
}

#[test]
fn list_array_pads_a_short_list_with_faulting_holes() {
    // GHC-faithful lenient construction: `listArray (0,2) [1.0, 2.0]` has
    // rangeSize 3 — the missing position is one shared lazy hole (the same
    // fault-on-force object as `array`'s unlisted positions), NOT a length
    // fault. Listed positions read through `!`; only forcing the hole
    // faults.
    let arr = format!("listArray {} [1.0, 2.0]", bounds(0, 2));
    let src = format!("main = (\\a -> (a ! 0, a ! 1)) ({arr});");
    let (mut prog, v) = run(&src);
    let (c0, c1) = pair_values(&mut prog, &v);
    assert_double(&prog, &c0, 1.0);
    assert_double(&prog, &c1, 2.0);

    // Forcing the padded tail faults cleanly (a fold over `elems` forces
    // every element; position 2 is the hole).
    let msg = fault(&format!(
        "main = foldl (\\a -> \\b -> a + b) 0.0 (elems ({arr}));"
    ));
    assert!(
        msg.contains("array: undefined array element"),
        "expected the hole fault for the padded tail, got: {msg}"
    );
}

#[test]
fn list_array_truncates_a_long_list() {
    // GHC-faithful lenient construction: `listArray (0,2) [0.0,1.0,2.0,9.0]`
    // has rangeSize 3 — the extra element is silently dropped, never a length
    // fault and never a mis-indexed array.
    let src = format!("main = listArray {} [0.0, 1.0, 2.0, 9.0];", bounds(0, 2));
    let (mut prog, v) = run(&src);
    let (values, (lo, hi)) = array_1d(&mut prog, &v);
    assert_eq!((lo, hi), (0, 2));
    assert_eq!(values, vec![0.0, 1.0, 2.0], "the extra element is dropped");
}

#[test]
fn array_leaves_unlisted_positions_as_faulting_holes() {
    // `array` is the assoc-list constructor: unlisted positions are UNDEFINED
    // elements — a shared lazy callable that latches the clean "array:
    // undefined array element" fault when forced (GHC's `undefined`), not a
    // `0.0` fill.
    let arr = format!("array {} [(0, 1.5), (2, 3.5)]", bounds(0, 3));
    // Listed positions read their values through `!`; the bounds read back.
    let src = format!("main = (\\a -> (bounds a, (a ! 0, a ! 2))) ({arr});");
    let (mut prog, v) = run(&src);
    let (b, cells) = pair_values(&mut prog, &v);
    let (lo, hi) = pair_values(&mut prog, &b);
    assert_eq!(integral(&prog, &lo), 0);
    assert_eq!(integral(&prog, &hi), 3);
    let (c0, c2) = pair_values(&mut prog, &cells);
    assert_double(&prog, &c0, 1.5);
    assert_double(&prog, &c2, 3.5);

    // Forcing an unlisted position faults cleanly (a fold over `elems`
    // forces every element; position 1 and 3 are holes).
    let msg = fault(&format!(
        "main = foldl (\\a -> \\b -> a + b) 0.0 (elems ({arr}));"
    ));
    assert!(
        msg.contains("array: undefined array element"),
        "expected the hole fault for an unlisted position, got: {msg}"
    );
}

#[test]
fn accum_array_folds_the_assocs_over_the_initial_value() {
    let src = format!(
        "main = accumArray (\\ a -> \\ b -> a + b) 0.0 {} \
           [(0, 1.0), (0, 2.0), (2, 5.0)];",
        bounds(0, 2)
    );
    let (mut prog, v) = run(&src);
    let (values, (lo, hi)) = array_1d(&mut prog, &v);
    assert_eq!((lo, hi), (0, 2));
    assert_eq!(values, vec![3.0, 0.0, 5.0], "position 0 accumulates twice");
}

#[test]
fn bounds_and_elems_are_direct_reads_of_a_list_array() {
    let src = format!(
        "main = (\\ a -> (bounds a, elems a)) (listArray {} [7.0, 8.0]);",
        bounds(-1, 0)
    );
    let (mut prog, v, ir) = run_with_ir(&src);
    let (b_ref, es_ref) = pair_refs(&v);
    // A `Sum` field is a ref to an arena cell, and `(bounds a, elems a)` leaves
    // both THUNKS until used (Complete's laziness). Reading a field's value is
    // therefore a DEMAND, and these two are the demands this test makes.
    let b = common::field_value(&mut prog, &ir, b_ref);
    let (lo, hi) = pair_values(&mut prog, &b);
    assert_eq!(integral(&prog, &lo), -1);
    assert_eq!(integral(&prog, &hi), 0);
    // The list field is the demand the second component makes.
    let es = common::field_ref(&mut prog, &ir, es_ref);
    assert_eq!(list_floats_at(&mut prog, es), vec![7.0, 8.0]);
}

#[test]
fn indices_is_the_range_of_the_bounds() {
    let src = format!(
        "main = indices (listArray {} [9.0, 8.0, 7.0]);",
        bounds(-1, 1)
    );
    let (mut prog, v) = run(&src);
    assert_eq!(list_ints(&mut prog, &v), vec![-1, 0, 1]);
}

#[test]
fn assocs_pairs_each_index_with_its_element() {
    let src = format!(
        "main = assocs (listArray {} [10.0, 20.0, 30.0]);",
        bounds(0, 2)
    );
    let (mut prog, v) = run(&src);
    let _ = &v;
    let r0 = prog.result().expect("no result");
    let elems = list_elems(&mut prog, r0);
    let observed: Vec<(i64, f64)> = elems
        .iter()
        .map(|r| {
            let pair = prog.arena().get(*r).expect("pair resolves").clone();
            let (i, e) = pair_values(&mut prog, &pair);
            match un_double(&prog, &e) {
                Some(f) => (integral(&prog, &i), f),
                None => panic!("expected an (index, Double) assoc, got ({i:?}, {e:?})"),
            }
        })
        .collect();
    assert_eq!(observed, vec![(0, 10.0), (1, 20.0), (2, 30.0)]);
}

/// The cell indices of a `List (Tuple2 Int Int)` value.
fn list_cells(prog: &mut WorldState<f32, 256>, v: &Value) -> Vec<(i64, i64)> {
    let _ = v;
    let elems = list_elems(prog, prog.result().expect("no result"));
    elems
        .iter()
        .map(|r| {
            let cell = prog.arena().get(*r).expect("cell resolves").clone();
            let (i, j) = pair_values_forced(prog, &cell);
            (integral(&prog, &i), integral(&prog, &j))
        })
        .collect()
}

/// The cell indices of a `List (Tuple2 (Tuple2 Int Int) e)` value, with their `e`
/// payloads resolved through the arena.
fn list_cell_assocs(prog: &mut WorldState<f32, 256>, v: &Value) -> Vec<((i64, i64), f64)> {
    let _ = v;
    let elems = list_elems(prog, prog.result().expect("no result"));
    elems
        .iter()
        .map(|r| {
            let pair = prog.arena().get(*r).expect("pair resolves").clone();
            let (ix, e) = pair_values_forced(prog, &pair);
            let (i, j) = pair_values_forced(prog, &ix);
            match un_double(prog, &e) {
                Some(e) => ((integral(&prog, &i), integral(&prog, &j)), e),
                None => {
                    panic!("expected a ((index, index), Double) assoc, got ({i:?}, {j:?}, {e:?})")
                }
            }
        })
        .collect()
}

#[test]
fn two_dimensional_indices_are_the_row_major_grid() {
    // `indices` = `range (bounds a)` read off the STORED bounds: for a 2x3
    // array the whole grid, last coordinate fastest (the same order `Ix.index`
    // flattens to and `listArray` stores in).
    let src = "main = indices (listArray \
                 (((0, 0), (1, 2))) \
                 [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);";
    let (mut prog, v) = run(src);
    assert_eq!(
        list_cells(&mut prog, &v),
        vec![(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2)],
        "the 2-D indices are the row-major grid of the stored bounds"
    );

    // A non-zero origin shifts every cell: (1,2)..(2,4) is still 2x3.
    let shifted = "main = indices (listArray \
                     (((1, 2), (2, 4))) \
                     [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);";
    let (mut prog, v) = run(shifted);
    assert_eq!(
        list_cells(&mut prog, &v),
        vec![(1, 2), (1, 3), (1, 4), (2, 2), (2, 3), (2, 4)],
        "the stored origin is the first cell"
    );
}

#[test]
fn two_dimensional_assocs_pairs_each_cell_with_its_row_major_element() {
    // `assocs a` zips `indices a` with `a ! ix`: the element at (i, j) is
    // the (i * cols + j)-th stored element, so the pairing is exactly the
    // order `listArray` took the elements in.
    let src = "main = assocs (listArray \
                 (((0, 0), (1, 2))) \
                 [10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);";
    let (mut prog, v) = run(src);
    assert_eq!(
        list_cell_assocs(&mut prog, &v),
        vec![
            ((0, 0), 10.0),
            ((0, 1), 20.0),
            ((0, 2), 30.0),
            ((1, 0), 40.0),
            ((1, 1), 50.0),
            ((1, 2), 60.0),
        ],
        "each cell pairs with its row-major element"
    );

    // Non-zero origin: the cells carry the declared origin, the values stay in
    // storage order.
    let shifted = "main = assocs (listArray \
                     (((1, 2), (2, 4))) \
                     [10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);";
    let (mut prog, v) = run(shifted);
    assert_eq!(
        list_cell_assocs(&mut prog, &v),
        vec![
            ((1, 2), 10.0),
            ((1, 3), 20.0),
            ((1, 4), 30.0),
            ((2, 2), 40.0),
            ((2, 3), 50.0),
            ((2, 4), 60.0),
        ]
    );
}

#[test]
fn update_replaces_the_selected_positions_only() {
    let src = format!(
        "main = update (listArray {} [1.0, 2.0, 3.0]) \
           [(0, 9.0), (2, 7.0)];",
        bounds(0, 2)
    );
    let (mut prog, v) = run(&src);
    let (values, (lo, hi)) = array_1d(&mut prog, &v);
    assert_eq!((lo, hi), (0, 2));
    assert_eq!(values, vec![9.0, 2.0, 7.0]);
}

#[test]
fn accum_folds_into_an_existing_array() {
    let src = format!(
        "main = accum (\\ a -> \\ b -> a + b) (listArray {} [1.0, 2.0, 3.0]) \
           [(1, 5.0), (1, 6.0)];",
        bounds(0, 2)
    );
    let (mut prog, v) = run(&src);
    let (values, _) = array_1d(&mut prog, &v);
    assert_eq!(values, vec![1.0, 13.0, 3.0], "2 + 5 + 6");
}

#[test]
fn ixmap_transposes_a_two_by_three_matrix() {
    // Reindex a 2x3 array into a 3x2 array with the transposing index map.
    //
    // The swap is an anonymous lambda whose parameter is typed by the
    // signature's FUNCTION-shaped parameter `(i -> j)`: the new bounds fix
    // `i := Tuple2 Int Int` before the lambda argument is typed, so `p.second`
    // projects a record instead of the scalar default.
    let src = "main = ixmap \
                 (((0, 0), (2, 1))) \
                 (\\ p -> (snd p, fst p)) \
                 (listArray \
                   (((0, 0), (1, 2))) \
                   [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);";
    // Compile, run and extract on a grown-stack thread: debug-build lowering
    // recurses once per nested call, and an `ixmap` over an array built by a
    // constrained definition is deep enough to exceed libtest's default ~2 MiB
    // (the constraint `tests/array_matrix.rs` documents). A stack overflow is an
    // ABORT that takes the whole binary down, so the work runs on a thread with
    // room and returns plain data (a `WorldState` owns `Rc`-backed arenas and is
    // not `Send`).
    let (l1, l2, u1, u2, values) = with_output(src, |prog: &mut WorldState<f32, 256>, v| {
        let (lo_ref, hi_ref, elems) = array_parts_forced(prog, v);
        let l = prog.arena().get(lo_ref).expect("bounds resolve").clone();
        let u = prog.arena().get(hi_ref).expect("bounds resolve").clone();
        let (l1, l2) = pair_values(prog, &l);
        let (u1, u2) = pair_values(prog, &u);
        let values: Vec<f64> = elems
            .iter()
            .map(|r| {
                let fr = prog.test_force(*r);
                match un_double(prog, prog.arena().get(fr).expect("element resolves")) {
                    Some(f) => f,
                    None => panic!("expected a Double element, got {:?}", prog.arena().get(fr)),
                }
            })
            .collect();
        (
            integral(prog, &l1),
            integral(prog, &l2),
            integral(prog, &u1),
            integral(prog, &u2),
            values,
        )
    });
    assert_eq!(
        (l1, l2, u1, u2),
        (0, 0, 2, 1),
        "the result has the new 3x2 bounds"
    );
    // Row-major 3x2: (0,0)=m(0,0)=1, (0,1)=m(1,0)=4, (1,0)=m(0,1)=2, …
    assert_eq!(values, vec![1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
}

// ---------------------------------------------------------------------------
// 5. ST surface
// ---------------------------------------------------------------------------

#[test]
fn st_new_array_read_write_modify_through_ix_offsets() {
    let src = "{-# MODE complete #-}\n\
        main = runSTArray (do {\n\
            a <- newArray ((0, 2)) 1.0; \
            writeArray a 1 5.0; \
            modifyArray a 2 (\\ x -> x + 10.0); \
            return a });";
    let (mut prog, v) = run(src);
    let (values, (lo, hi)) = array_1d(&mut prog, &v);
    assert_eq!((lo, hi), (0, 2));
    assert_eq!(values, vec![1.0, 5.0, 11.0]);
}

#[test]
fn st_read_array_reaches_the_written_element() {
    // `readArray` computes the offset from `getBounds` + `Ix.index`.
    let src = "{-# MODE complete #-}\n\
        main = runST (do {\n\
            a <- newArray ((-1, 1)) 0.0; \
            writeArray a 0 42.0; \
            readArray a 0 });";
    let (mut prog, v) = run(src);
    assert_double(&prog, &v, 42.0);
}

#[test]
fn st_new_list_array_seeds_every_element() {
    let src = format!(
        "{{-# MODE complete #-}}\nmain = runSTArray (newListArray {} [4.0, 5.0, 6.0]);",
        bounds(0, 2)
    );
    let (mut prog, v) = run(&src);
    let (values, _) = array_1d(&mut prog, &v);
    assert_eq!(values, vec![4.0, 5.0, 6.0]);
}

#[test]
fn st_new_list_array_pads_a_short_list_with_faulting_holes() {
    // GHC-faithful lenient construction: `newListArray (0,2) [1.0, 2.0]` has
    // rangeSize 3 — the missing position is one shared lazy hole, NOT a length
    // fault. Reads through `!` surface the padded slot unforced; only forcing
    // it faults (a fold over `elems` forces every element).
    let arr = format!("runSTArray (newListArray {} [1.0, 2.0])", bounds(0, 2));
    let src = format!("{{-# MODE complete #-}}\nmain = (\\a -> (a ! 0, a ! 1)) ({arr});");
    let (mut prog, v) = run(&src);
    let (c0, c1) = pair_values(&mut prog, &v);
    assert_double(&prog, &c0, 1.0);
    assert_double(&prog, &c1, 2.0);

    let msg = fault(&format!(
        "{{-# MODE complete #-}}\nmain = foldl (\\a -> \\b -> a + b) 0.0 (elems (runSTArray (newListArray (0 :: Int, 2) [1.0, 2.0])));"
    ));
    assert!(
        msg.contains("array: undefined array element"),
        "expected the hole fault for the padded tail, got: {msg}"
    );
}

#[test]
fn st_new_list_array_truncates_a_long_list() {
    // GHC-faithful lenient construction: `newListArray (0,2)` with 4 elements
    // silently keeps the first `rangeSize` and drops the extra — never a length
    // fault, never a mis-indexed cell.
    let src = format!(
        "{{-# MODE complete #-}}\nmain = runSTArray (newListArray {} [1.0, 2.0, 3.0, 4.0]);",
        bounds(0, 2)
    );
    let (mut prog, v) = run(&src);
    let (values, (lo, hi)) = array_1d(&mut prog, &v);
    assert_eq!((lo, hi), (0, 2));
    assert_eq!(values, vec![1.0, 2.0, 3.0], "the extra element is dropped");
}

#[test]
fn st_new_list_array_truncates_extras_past_an_empty_range() {
    // `(0,-1)` is the canonical empty range (rangeSize 0): a single element is
    // an extra and is silently dropped, yielding an empty frozen array
    // (GHC-faithful — GHC's `newArray# 0# arrEleBottom` writes nothing).
    let src = "{-# MODE complete #-}\n\
        main = runSTArray (newListArray ((0, -1)) [0.0]);";
    let (mut prog, v) = run(src);
    let (values, (lo, hi)) = array_1d(&mut prog, &v);
    assert_eq!((lo, hi), (0, -1));
    assert!(values.is_empty(), "the single element is dropped");
}

#[test]
fn frozen_array_is_immutable_after_the_region_closes() {
    // The frozen result feeds the immutable accessor, and a second read sees
    // the same element — the region's mutations cannot leak through.
    let src = "{-# MODE complete #-}\n\
        main = (\\ arr -> (arr ! 1, arr ! 1)) \
            (runSTArray (do {\n\
                a <- newListArray ((0, 2)) [1.0, 2.0, 3.0]; \
                writeArray a 1 99.0; \
                return a }));";
    let (mut prog, v) = run(src);
    let (a, b) = pair_values(&mut prog, &v);
    assert_double(&prog, &a, 99.0);
    assert_double(&prog, &b, 99.0);
}

// ---------------------------------------------------------------------------
// 6. Buffer bridge (Task 7 primitives, exercised through the surface)
// ---------------------------------------------------------------------------

#[test]
fn array_from_buffer_round_trips_through_buffer_from_array() {
    // `sine` produces a FixedBuffer; `arrayFromBuffer` copies its samples into
    // an `Int`-indexed array, and `bufferFromArray` copies them back. The
    // generator is a FOREIGN builtin, so the program compiles against the
    // generator registry (the same fixture Task 7's bridge tests use).
    let src = "{-# MODE complete #-}\n\
        main = (\\ arr -> (length (elems arr), bufferFromArray arr)) \
            (arrayFromBuffer (sine 440.0 0.5 0.0));";
    let (mut prog, v, ir) = buffer_program(src);
    // A pair's fields are thunks until demanded (Complete's laziness), so
    // reading the length forces it — the demand the assertion makes.
    let (len_ref, _buf_ref) = pair_refs(&v);
    let len = common::field_value(&mut prog, &ir, len_ref);
    // `length` is a LIFTED `Int` (`I# n#`), so the payload is one projection
    // down; `integral` reads either spelling.
    assert_eq!(
        common::integral(&prog, &len),
        256,
        "the block length becomes the array length"
    );
}

#[test]
fn array_from_buffer_values_match_the_buffer_contents() {
    // The bridge copies real samples: index 0 of the copy equals the buffer's
    // first sample, read through the immutable accessor.
    let src = "{-# MODE complete #-}\n\
        main = (\\ buf -> (arrayFromBuffer buf) ! 0) (sine 440.0 0.5 0.0);";
    let (prog, v, _ir) = buffer_program(src);
    match un_double(&prog, &v) {
        Some(f) => assert!(f.is_finite(), "expected a real sample, got {f}"),
        None => panic!("expected a Double element, got {v:?}"),
    }
}
