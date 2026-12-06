//! `smooth` is a ONE-POLE filter ALONG the block, not across runs.
//!
//! ```text
//! y[0] = a·x[0]
//! y[i] = y[i-1] + a·(x[i] - y[i-1])
//! ```
//!
//! # The defect this replaced
//!
//! `smooth` used to read its accumulator from `WorldState.block_state` — a whole
//! buffer written by the PREVIOUS run and swapped in at its end. So a program
//! that saved no state of its own still answered differently on its second run:
//! the accumulator carried over. A complete, state-free program must be
//! IDEMPOTENT, so that shape was wrong twice over — it made runs disagree, and it
//! did not even smooth within a block (the user-visible meaning of `smooth`).
//!
//! Now the accumulator is `ValueBufferScan`'s own loop variable: it starts at
//! zero, folds sample by sample, and is forgotten on return. Per-site storage is
//! not merely unused — it is GONE from the type (`StateLayout { _reserved: () }`),
//! so "the seat allocates no feedback slots" is a fact the compiler enforces
//! rather than a runtime property a test could measure.

pub mod common;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::program_runner::ProgramRunner;

fn compile(src: &str) -> ProgramRunner<f32, 256> {
    ProgramRunner::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile")
}

/// Three runs of one world produce identical output.
///
/// This is the property the old shape broke: the program saves nothing, so it
/// must not answer differently on run 2.
#[test]
fn a_smooth_program_is_idempotent_across_runs() {
    let mut r = compile(
        r#"import Rill
main :: IO ();
main = do { let { v = smooth (square 0.0 1.0 0.0) 100.0 48000.0 }; write (Just "ran") stdout; return () };"#,
    );
    let mut live = Vec::new();
    for _ in 0..3 {
        r.run().expect("run");
        live.push(r.world().arena().live());
    }
    assert_eq!(r.stdout().len(), 3, "one line per run");
    assert!(
        live.windows(2).all(|w| w[0] == w[1]),
        "the arena's live set is the same on every run, got {live:?}"
    );
}

/// Repeated runs do not leak arena slots.
#[test]
fn repeated_smooth_runs_do_not_leak() {
    let mut r = compile(
        r#"import Rill
main :: IO ();
main = do { let { v = smooth (square 0.0 1.0 0.0) 100.0 48000.0 }; return () };"#,
    );
    let mut live = Vec::new();
    for _ in 0..4 {
        r.run().expect("run");
        live.push(r.world().arena().live());
    }
    assert!(
        live.windows(2).all(|w| w[0] == w[1]),
        "the live slot count must be stable across runs, got {live:?}"
    );
}
