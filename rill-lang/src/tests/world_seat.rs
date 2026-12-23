//! `WorldState` seating: the world assembles its structural tables from the
//! compiled IR layout (never from config guesses) and reports unresolvable
//! built-in names at seat time — before any run can reach an effect.
//!
//! The IR is built through the public pipeline stages (`lexer` → `parser` →
//! `types::infer` → `reduce` → `lower`) because `compile_to_ir_entry` is a
//! crate-private helper; this is the same sequence it runs for entry `"main"`
//! (the pipeline skips only resource extraction, which these sources do not
//! use).

use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use crate::program::WorldConfig;
use crate::vm::Vm as WorldState;
use crate::Ir;

/// Compile `src` to an `Ir` with the given evaluation mode, entry `"main"`.
fn compile_ir(src: &str, mode: Mode) -> Ir {
    // A LIBRARY module, so `main = <scalar>` is an ordinary binding: a
    // headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t` and would stop at the entry contract before the behaviour these
    // tests measure.
    let src = format!("module Test where\n{src}");
    let tokens = crate::lexer::tokenize(&src).expect("lex");
    let mut program = crate::parser::parse(&tokens, src.as_bytes()).expect("parse");
    // A catalog name in a fixture states its dependency here (§5.3); `Rill` is
    // an ordinary module, not an implicit one.
    crate::add_import(&mut program, crate::tests::CATALOG_MODULE);
    program.mode = mode;
    let mut typed = crate::types::infer::infer_module(&program, mode).expect("infer");
    typed.ast = crate::reduce::reduce_with_cafs_mode(
        &typed.ast,
        &typed.type_env,
        typed.module,
        &|n: &str| typed.type_env.is_caf(n, typed.module),
        typed.mode,
    );
    crate::lower::lower_with_cafs(&typed).expect("lower")
}

#[test]
fn seat_sizes_structural_tables_from_the_ir() {
    let ir = compile_ir("main = 1.0", Mode::Complete);
    let mut world = WorldState::<f32, 256>::new(WorldConfig {
        ffi: Some(ForeignRegistry::<f32>::new()),
        ..Default::default()
    });

    world
        .seat(&ir)
        .expect("seat of a builtin-free program needs no registrations");

    assert_eq!(
        world.value_regs_len(),
        ir.num_value_regs + ir.max_call_regs,
        "the register store is the program's registers plus the call scratch"
    );
    // A buffer page is taken by the CONSTRUCTOR that builds a buffer, not at
    // seat: carving one page per REGISTER (`num_buffers == next_value_reg`) was
    // the defect that gave `1.0 + 2.0` thirteen pages. Seating therefore owns
    // no buffers, and only a program that actually builds one takes a page.
    assert_eq!(
        world.buffer_pages(),
        0,
        "seat must not pre-carve buffer pages"
    );
}

#[test]
fn seat_sizes_the_arena_from_the_ir() {
    let ir = compile_ir("main = 1.0", Mode::Complete);
    let mut world = WorldState::<f32, 256>::new(WorldConfig::default());

    world.seat(&ir).expect("seat");

    // The arena is sized EXACTLY from the IR's build-time capacity bound — no
    // config page size, no constant. (`ChunkedVec`'s internal page is
    // `capacity.max(1).next_power_of_two()`; it is not observable from outside
    // `rill-core`, so this pins the logical capacity that the page is derived
    // from.)
    assert_eq!(
        world.arena().capacity(),
        ir.value_state.capacity,
        "arena capacity must come from the compiled IR"
    );
    assert!(
        ir.value_state.capacity > 0,
        "the compiled program needs at least one value slot"
    );
}

#[test]
fn unregistered_foreign_builtin_fails_when_executed() {
    // A `foreign`-declared name that the registry does not carry must fail
    // LOUDLY. It cannot fail at seat any more: an instance is created by
    // EXECUTION (the program's own creation instruction), so a world with a
    // recipe and no factory seats fine and reports the error when the program
    // reaches the creation. Still loud, just later — and a program that never
    // reaches the site keeps working, which is the point of the move.
    let ir = compile_ir(
        r"
        foreign gain : Double -> FixedBuffer Double -> FixedBuffer Double;
        entry = gain 0.5 (square 0.0 1.0 0.0);
        ",
        Mode::Complete,
    );
    assert!(
        ir.fragments
            .iter()
            .any(|f| f.builtin_symbol() == Some("gain")),
        "the declaration must lower to a builtin fragment"
    );

    // Seating resolves layouts only; it builds nothing, so it succeeds.
    let mut world = WorldState::<f32, 256>::new(WorldConfig {
        ffi: Some(ForeignRegistry::<f32>::new()),
        ..Default::default()
    });
    world
        .seat(&ir)
        .expect("seat records layouts, it does not build instances");
    assert!(
        world.builtin_instance_count() == 0,
        "seat must leave the instance table empty"
    );

    // EXECUTING the program reaches the host call, which is where the missing
    // entry is reported.
    let err = crate::test_eval::<f32, 256>(&ir, &mut world)
        .expect_err("reaching an unregistered built-in must fail the run");
    assert!(
        format!("{err:?}").contains("foreign built-in 'gain' is not registered"),
        "the run must report the unresolvable built-in, got: {err:?}"
    );
}
