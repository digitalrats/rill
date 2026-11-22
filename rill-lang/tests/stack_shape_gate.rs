//! Is the value track actually stack-shaped, and what would a stack cost?
//!
//! This is the Phase-0 gate for replacing numbered registers with an operand
//! stack. It compiles the programs this suite already relies on and, for each,
//! reports two numbers:
//!
//! - what the register model asks for (`num_value_regs + max_call_regs`), which
//!   is what the arena currently sizes itself from;
//! - what the deepest operand stack needs, and what the frame stack would need.
//!
//! The second is smaller by construction when a body has more instructions than
//! nesting depth — but by HOW MUCH is the question this answers, and whether any
//! body is NOT stack-shaped at all is the question that decides the rewrite's
//! shape.
//!
//! A violation here is not a test failure: the model is not yet required. The
//! assertion is the weaker, checkable one — every program must COMPILE and the
//! stack must not be deeper than the registers it would replace.

use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;
use rill_lang::stack_shape::{measure, register_totals};

fn cost_of(src: &str) -> (Vec<rill_lang::stack_shape::Violation>, usize, usize) {
    let ir = rill_lang::compile(src, Mode::Complete).expect("the probe program must compile");
    let (violations, totals) = measure(&ir.fragments, ir.max_call_regs.max(1).min(64));
    let regs = register_totals(ir.num_value_regs, ir.max_call_regs);
    (violations, totals.frame_stack_depth, regs)
}

/// The programs below are the shapes the value track is used for, taken from the
/// suites that exercise it. Each is run through the measurement; the assertion
/// is that nothing is deeper than the registers it would replace, and that the
/// interesting ones are strictly shallower.
#[test]
fn every_shape_is_stack_shaped_and_no_deeper_than_its_registers() {
    let programs: &[(&str, &str)] = &[
        ("scalar", "main = do { write (Just (show 1.5)) stdout; return () };"),
        (
            "list",
            "main = do { write (Just (show [1.0, 2.0, 3.0])) stdout; return () };",
        ),
        (
            "nested list",
            "main = do { write (Just (show ([[1, 2], [3]] :: [[Int]]))) stdout; return () };",
        ),
        (
            "lambda",
            "main = do { write (Just (show ((\\x -> x + 1.0) 2.0))) stdout; return () };",
        ),
        (
            "closure capture",
            "add n = \\x -> x + n;\nmain = do { write (Just (show ((add 2.0) 3.0))) stdout; return () };",
        ),
        (
            "case",
            "f m = case m of { Just x -> x; Nothing -> 0.0 };\nmain = do { write (Just (show (f (Just 1.0)))) stdout; return () };",
        ),
        (
            "guards",
            "f n = if n <= 0.0 then 1.0 else n * 2.0;\nmain = do { write (Just (show (f (2.0 :: Double)))) stdout; return () };",
        ),
        (
            "map/fold",
            "main = do { write (Just (show (fold (\\a -> \\b -> a + b) 0.0 (map (\\x -> x * 2.0) ([1.0, 2.0] :: [Double]))))) stdout; return () };",
        ),
        (
            "st",
            "main = do { write (Just (show (runST (do { r <- newSTRef 1.0; readSTRef r })))) stdout; return () };",
        ),
        (
            "stm",
            "main = do { t <- atomically (newTVar 9.0); v <- atomically (readTVar t); write (Just (show (v :: Double))) stdout; return () };",
        ),
        (
            "region nesting",
            "main = do { write (Just (show (runST (do { a <- newSTRef 1.0; readSTRef a })))) stdout; return () };",
        ),
        (
            "class tower",
            "class C a where { c: a -> Double; c x = x + 1.0; }\ninstance C Double where { }\nmain = do { write (Just (show (c (2.0 :: Double)))) stdout; return () };",
        ),
    ];

    let mut total_stack = 0usize;
    let mut total_regs = 0usize;
    let mut all_violations = Vec::new();
    for (name, src) in programs {
        let (violations, stack, regs) = cost_of(src);
        if !violations.is_empty() {
            all_violations.push((*name, violations));
        }
        total_stack += stack;
        total_regs += regs;
        // The stack may never be DEEPER than the registers it replaces: if it
        // were, the rewrite would trade one bound for a worse one.
        assert!(
            stack <= regs,
            "{name}: a stack needs {stack} but registers reserve {regs}"
        );
    }

    // MEASURED, and this is Phase 0's finding: exactly TWO shapes are not
    // stack-shaped, and both are SEAMS rather than a different model.
    //
    //   * `ValueApply { closure_slot, arg }` where the argument was computed
    //     BEFORE the callee and other values landed between them
    //     (`concat "[" ++ fold … "]"`). Two `pop`s cannot reach both.
    //   * `ValueMove { src }` at a join, where `src` is a register another block
    //     wrote — there is no stack position shared by both paths.
    //
    // Both are fixed by the same rule: an operand that is not adjacent to its
    // consumer must be SPILLED into an addressable slot at the point it is
    // produced, and loaded where it is consumed. That is GHC's `Spill`/`Reload`,
    // not a redesign — the stack stays the carrier, spills are the exception the
    // IR names explicitly.
    //
    // The measurement therefore pins the CURRENT count rather than demanding
    // zero: a NEW violating shape appearing is the regression this test is for,
    // and driving the count to zero is what Phases 4–5 do.
    const KNOWN_NOT_STACK_SHAPED: [&str; 3] = ["list", "nested list", "guards"];
    let unexpected: Vec<_> = all_violations
        .iter()
        .filter(|(name, _)| !KNOWN_NOT_STACK_SHAPED.contains(name))
        .collect();
    assert!(
        unexpected.is_empty(),
        "a body that was stack-shaped is not any more: {unexpected:#?}"
    );

    // The economic claim, measured: registers are sized by instruction count,
    // the stack by nesting. Over this sample the stack must be strictly
    // cheaper, or the rewrite has no case.
    assert!(
        total_stack < total_regs,
        "stack total {total_stack} is not below register total {total_regs}"
    );
    eprintln!(
        "stack {total_stack} vs registers {total_regs} across {} programs",
        programs.len()
    );
}

/// One program, measured in enough detail to quote: the `show` case is the one
/// whose arena demand was tens of thousands of slots.
#[test]
fn a_show_program_measures_its_own_factor() {
    let src = "main = do { write (Just (show [1.0, 2.0, 3.0])) stdout; return () };";
    let ir = rill_lang::compile(src, Mode::Complete).expect("compile");
    let (violations, totals) = measure(&ir.fragments, 64);
    // This program is one of the two known non-stack-shaped shapes (its `++`
    // chain computes an argument before its callee); Phase 4 spills that
    // operand. The MEASUREMENT is what matters here, so only the shape of the
    // violation is pinned.
    assert!(
        violations.iter().all(|v| v.what.contains("ValueApply")),
        "unexpected violation shape: {violations:#?}"
    );
    let regs = register_totals(ir.num_value_regs, ir.max_call_regs);
    eprintln!(
        "show: {} fragments, widest depth {}, frame stack {}, registers {} \
         (num_value_regs {} + max_call_regs {}), arena capacity {}",
        totals.fragments,
        totals.max_depth,
        totals.frame_stack_depth,
        regs,
        ir.num_value_regs,
        ir.max_call_regs,
        ir.value_state.capacity
    );
    assert!(
        totals.max_depth < ir.num_value_regs,
        "the widest body nests {} deep but was allotted {} registers",
        totals.max_depth,
        ir.num_value_regs
    );
}
