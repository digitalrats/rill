//! The `FixedBuffer` <-> `Array Int Double` bridge through the LANGUAGE surface.
//!
//! `arrayFromBuffer` snapshots a signal block into an `Int`-indexed immutable
//! array (bounds `(0, len - 1)`); `bufferFromArray` copies an array back into a
//! program buffer, zero-padding a short array to the live block and faulting
//! cleanly on one that does not fit.
//!
//! The flat primitives are pinned by `tests/array_storage.rs`; this target
//! verifies the same contract END TO END — the samples are compared against a
//! directly-generated buffer, not just against each other, so a bridge that
//! mangles both directions symmetrically cannot pass.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use crate::ffi::ForeignRegistry;
use crate::register;
use crate::vm::Vm as WorldState;
use common::*;

/// The block length the bridge operates on (the program's `BUF_SIZE`).
const BLOCK: usize = 256;

/// Compile `src` against the foreign generator registry (the buffer generators
/// `sine`/`square` are FFI builtins), run it once, and return the already-run
/// program.
fn run(src: &str) -> WorldState<f32, 256> {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    eval_importing_with(&["Data.Array"], decls, expr, ffi)
        .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"))
}

/// Run `src` and return the live block of its single BUFFER output.
fn run_buffer(src: &str) -> Vec<f32> {
    let prog = run(src);
    let r = prog.result().expect("whole-buffer result expected");
    let mut got = [0.0f32; BLOCK];
    assert!(
        prog.copy_buffer(r, &mut got),
        "the output of `{src}` must be a buffer"
    );
    got.to_vec()
}

/// Run `src` expecting a clean latched fault, returning its detail.
fn fault(src: &str) -> String {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    match eval_importing_with(&["Data.Array"], decls, expr, ffi) {
        Ok(_) => panic!("expected a fault, but the program ran\nsrc:\n{src}"),
        Err(crate::CompileError::Unsupported(msg)) => msg,
        Err(other) => panic!("expected a latched processing fault, got {other:?}\nsrc:\n{src}"),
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

fn pair_values(prog: &WorldState<f32, 256>, v: &Value) -> (Value, Value) {
    let fields = match v {
        Value::Sum(_, fields) if fields.len() == 2 => fields,
        other => panic!("expected a Tuple2 record, got {other:?}"),
    };
    (
        prog.arena().get(fields[0]).expect("first resolves").clone(),
        prog.arena()
            .get(fields[1])
            .expect("second resolves")
            .clone(),
    )
}

/// The `Double` payloads of the single `List` value output of `src`.
fn run_elems(src: &str) -> Vec<f64> {
    let mut prog = run(src);
    let start = prog.result().expect("the program produced no result");
    list_elems(&mut prog, start)
        .iter()
        .map(
            |r| match un_double(&prog, prog.arena().get(*r).expect("element resolves")) {
                Some(f) => f,
                None => panic!("expected a Double element, got: {:?}", prog.arena().get(*r)),
            },
        )
        .collect()
}

// ---------------------------------------------------------------------------
// `arrayFromBuffer`
// ---------------------------------------------------------------------------

#[test]
fn array_from_buffer_is_zero_indexed_over_the_live_block() {
    // The bounds are `(0, len - 1)`: the whole block, no offset.
    let mut prog = run("main = bounds (arrayFromBuffer (sine 440.0 0.5 0.0));");
    let out = output(&prog);
    let (lo, hi) = pair_values(&prog, &out);
    assert_eq!(integral(&prog, &lo), 0, "the first sample is index 0");
    assert_int(&prog, &hi, BLOCK as i64 - 1);
}

#[test]
fn array_from_buffer_length_is_the_block_length() {
    // 256 samples in, 256 elements out — the bridge copies the LIVE block, not
    // the buffer's capacity.
    assert_eq!(
        run_elems("main = elems (arrayFromBuffer (sine 440.0 0.5 0.0));").len(),
        BLOCK
    );
}

#[test]
fn array_from_buffer_copies_the_actual_samples() {
    // Compare against a DIRECTLY generated buffer: the array's element `i` must
    // be the block's sample `i` (an `f32` widened to `f64`), so the bridge
    // snapshots the current block without re-synthesis or a shifted read.
    let direct = run_buffer("main = sine 440.0 0.5 0.0;");
    let elems = run_elems("main = elems (arrayFromBuffer (sine 440.0 0.5 0.0));");
    assert_eq!(elems.len(), direct.len());
    for (i, (array_elem, sample)) in elems.iter().zip(&direct).enumerate() {
        assert_eq!(
            *array_elem,
            f64::from(*sample),
            "element {i} must be the block's sample {i}"
        );
    }
    assert!(
        direct.iter().any(|s| *s != 0.0),
        "the fixture waveform must contain non-zero samples"
    );
}

#[test]
fn array_from_buffer_indexes_both_bounds_through_the_accessor() {
    // `! 0` and `! 255` are the two ends of the bridged array; both must equal
    // the corresponding block samples.
    let direct = run_buffer("main = sine 440.0 0.5 0.0;");
    let mut prog = run("main = (\\ b -> ((arrayFromBuffer b) ! 0, \
          (arrayFromBuffer b) ! 255)) (sine 440.0 0.5 0.0);");
    let out = output(&prog);
    // The tuple components are lazy (constructor fields hold thunks), so force
    // each before comparing its `Double` payload.
    let (first, last) = pair_values_forced(&mut prog, &out);
    assert_eq!(un_double(&prog, &first), Some(f64::from(direct[0])));
    assert_eq!(un_double(&prog, &last), Some(f64::from(direct[BLOCK - 1])));
}

// ---------------------------------------------------------------------------
// `bufferFromArray`
// ---------------------------------------------------------------------------

#[test]
fn buffer_from_array_writes_the_elements_and_zero_pads_the_rest() {
    // A three-element array fills the first three samples of the live block; the
    // remaining 253 are zeroed so the block is deterministic. This is the
    // documented T7 behaviour, asserted through `listArray` (the language
    // constructor) rather than the flat primitive.
    let got = run_buffer("main = bufferFromArray (listArray ((0, 2)) [1.5, -2.5, 3.25]);");
    assert_eq!(&got[..3], &[1.5, -2.5, 3.25], "the array fills the head");
    assert!(
        got[3..].iter().all(|s| *s == 0.0),
        "the live block is zero-padded after the array, got {:?}",
        &got[3..8]
    );
}

#[test]
fn buffer_from_array_rejects_an_array_longer_than_the_buffer() {
    // 300 elements do not fit a 256-sample block: a clean capacity fault, not a
    // silent truncation. The oversized array is built through the language
    // surface, so the fault surfaces from the bridge itself.
    let elems: Vec<String> = (0..300).map(|i| format!("{i}.0")).collect();
    let msg = fault(&format!(
        "main = bufferFromArray (listArray ((0, 299)) [{}]);",
        elems.join(", ")
    ));
    assert!(
        msg.contains("bufferFromArray") && msg.contains("capacity"),
        "expected the clean capacity fault, got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// Round trips
// ---------------------------------------------------------------------------

#[test]
fn buffer_round_trip_preserves_every_sample() {
    // `bufferFromArray (arrayFromBuffer b)` must equal `b` sample for sample.
    let direct = run_buffer("main = sine 440.0 0.5 0.0;");
    let roundtrip = run_buffer("main = bufferFromArray (arrayFromBuffer (sine 440.0 0.5 0.0));");
    assert_eq!(roundtrip, direct, "the bridge must preserve every sample");
}

#[test]
fn array_round_trip_returns_the_array_padded_to_the_block_length() {
    // The other direction: an array -> buffer -> array. `bufferFromArray` always
    // produces a whole live block, so the returning array is `BLOCK` long with
    // the original elements at the head and zeros after them. This pins the
    // documented block-length contract end to end (it is NOT a shape-preserving
    // round trip, and pretending otherwise would hide the padding).
    let elems = run_elems(
        "main = elems (arrayFromBuffer (bufferFromArray (listArray ((0, 2)) [1.0, 2.0, 3.0])));",
    );
    assert_eq!(elems.len(), BLOCK, "the block length, not the array length");
    assert_eq!(&elems[..3], &[1.0, 2.0, 3.0], "the head survives");
    assert!(
        elems[3..].iter().all(|e| *e == 0.0),
        "the short array is zero-padded to the block length"
    );
}
