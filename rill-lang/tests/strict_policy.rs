//! The Strict contract, pinned: a Strict compile NEVER suspends a call.
//!
//! `Strict` exists for exactly one reason — it is rill's RT profile: no lazy
//! machinery on the hot path, and a runtime call stack the compiler can bound
//! (`allow_cycles: false` rejects recursion at compile time). Both properties are
//! invisible from a run's OUTPUT, so they are pinned here as a property of the
//! IR.
//!
//! This is the guard rail for the one-evaluator refactor
//! (`docs/superpowers/specs/2026-11-04-rill-lang-unified-evaluator-design.md`):
//! the two modes became one lowering path plus two policy flags, and this test
//! fails the moment a `Mode`-shaped question sneaks back into a place that must
//! stay eager.
use rill_lang::mode::Mode;

/// Every instruction of every fragment plus the entry blocks.
/// The SUSPENDED instructions of a program, by the IR's own predicate.
///
/// Not a `Debug`-text search: the evaluation model is a flag on two
/// instructions, and a string match for a former variant name stopped matching
/// the moment four call instructions became one — the test then counted zero in
/// BOTH modes and its Strict half passed vacuously.
fn suspended_instrs(ir: &rill_lang::ir::Ir) -> Vec<String> {
    ir.entry_track()
        .expect("entry track")
        .value_blocks
        .iter()
        .chain(ir.fragments.iter().flat_map(|f| f.value_blocks.iter()))
        .flat_map(|b| b.instrs.iter())
        .filter(|i| i.is_suspended())
        .map(|i| format!("{i:?}"))
        .collect()
}

fn compile(src: &str, mode: Mode) -> rill_lang::ir::Ir {
    let (decls, expr) = src.rsplit_once("main = ").expect("source must bind main");
    rill_lang::compile_eval::<f32, 256>(decls, expr.trim().trim_end_matches(';').trim(), mode)
        .unwrap_or_else(|e| panic!("must compile in {mode:?}: {e}\nsource:\n{src}"))
}

/// A spread of shapes that COULD plausibly suspend: a plain call, a `let`, a
/// higher-order application, a curried definition, and a list pipeline.
#[test]
fn a_strict_program_never_contains_a_suspended_call() {
    let cases = [
        ("plain call", "f x = x + 1.0;\nmain = f 5.0"),
        (
            "let binding",
            "f x = x + 1.0;\nmain = let a = f 5.0 in a + a",
        ),
        (
            "higher order",
            "app g x = g x;\nmain = app (\\y -> y + 1.0) 2.0",
        ),
        ("curried", "add a b = a + b;\nmain = add 1.0 2.0"),
        (
            "list pipeline",
            "main = map (\\x -> x + 1.0) [1.0, 2.0, 3.0]",
        ),
    ];
    for (label, src) in cases {
        let ir = compile(src, Mode::Strict);
        let lazy = suspended_instrs(&ir);
        assert!(
            lazy.is_empty(),
            "`{label}` must emit no lazy call in Strict, got {lazy:?}"
        );
    }
}

/// The mirror image: the SAME program compiled in Complete DOES suspend, which
/// proves the test above is measuring the policy and not a property of the
/// programs (a test that passes in both modes proves nothing).
#[test]
fn the_same_program_in_complete_does_suspend() {
    // A RECURSIVE program: recursion in the lazy model IS a suspended call, so
    // this is the shape that must differ. (A plain higher-order application is
    // β-reduced before lowering, so it emits no lazy call in either mode — it
    // would make the Strict assertion vacuous.)
    let ir = compile(
        "fact n = if n == 0.0 then 1.0 else n * fact (n - 1.0);\nmain = fact 5.0",
        Mode::Complete,
    );
    let lazy = suspended_instrs(&ir).len();
    assert!(
        lazy > 0,
        "Complete must suspend at least one call, otherwise the Strict assertion \
         above is vacuous"
    );
}

/// A Strict compile of a recursive program is REJECTED, which is what makes the
/// call stack bound sound. If this ever starts compiling, `allow_cycles` has
/// stopped reaching lowering.
#[test]
fn strict_rejects_recursion_that_complete_accepts() {
    let src = "fact n = if n == 0.0 then 1.0 else n * fact (n - 1.0);\nmain = fact 5.0";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';').trim();
    assert!(
        rill_lang::compile_eval::<f32, 256>(decls, expr, Mode::Strict).is_err(),
        "Strict must reject recursion"
    );
    assert!(
        rill_lang::compile_eval::<f32, 256>(decls, expr, Mode::Complete).is_ok(),
        "Complete must accept recursion"
    );
}
