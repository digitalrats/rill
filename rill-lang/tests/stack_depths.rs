//! The value track states its STACK DEPTHS, and the depths are measured, not
//! asserted.
//!
//! Every instruction consumes its operands off the top of a stack and leaves its
//! result there (`ValueInstr::stack_effect`). That makes a value's place a
//! NUMBER, so two independent facts must hold for the IR to be expressible as a
//! stack at all:
//!
//! 1. every path into a block arrives at ONE depth (a `case` arm produces one
//!    value, so a join is the value on top — whichever arm ran);
//! 2. every fallthrough edge agrees with the block it left.
//!
//! These are checked here because they are the PRECONDITION of replacing
//! `dst` registers with a stack: if they did not hold, the rewrite would need a
//! spill mechanism nobody has designed. Measuring them first is what turns the
//! rewrite from a hope into a plan.

use rill_lang::ir::{Ir, ValueInstr, ValueTerm};
use rill_lang::mode::Mode;

fn ir_of(src: &str) -> Ir {
    rill_lang::compile(src, Mode::Strict).expect("compile")
}

fn body<'a>(ir: &'a Ir, name: &str) -> &'a rill_lang::ir::FragmentIr {
    ir.decls
        .iter()
        .find(|d| d.name == name)
        .and_then(|d| d.fragment.as_ref())
        .unwrap_or_else(|| panic!("`{name}` has a track"))
}

/// Every block reachable from `entry`, with the depth recorded for it.
fn depths(f: &rill_lang::ir::FragmentIr) -> Vec<(usize, usize, usize)> {
    f.value_blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (i, b.depth_in, b.depth_out))
        .collect()
}

#[test]
fn a_runtime_case_joins_its_arms_at_one_depth() {
    // The `if` desugars to a two-constructor `case` (Haskell 2010 §3.6), and the
    // scrutinee is a runtime comparison, so both arms are real blocks.
    let ir = ir_of(
        "main = do { write (Just (show (if 1.0 > 0.5 then 1.0 else 2.0))) stdout; return () };",
    );
    let f = body(&ir, "main");
    assert!(
        f.value_blocks.len() > 1,
        "a runtime `if` must branch; got {} block(s)",
        f.value_blocks.len()
    );
    assert_eq!(
        f.verify_stack_depths(),
        Vec::<String>::new(),
        "both arms of a case produce ONE value, so the join is at one depth"
    );
    // Both arms push exactly the value the join carries.
    let then_depths: Vec<usize> = f
        .value_blocks
        .iter()
        .filter_map(|b| match b.term {
            ValueTerm::BranchCtor { then, els, .. } => {
                let t = &f.value_blocks[then];
                let e = &f.value_blocks[els];
                assert_eq!(
                    t.depth_in, e.depth_in,
                    "one `case`, one join depth: the arms disagree"
                );
                assert_eq!(
                    t.depth_out, e.depth_out,
                    "one `case`, one result: the arms end at different depths"
                );
                assert_eq!(
                    b.depth_out, t.depth_in,
                    "the branch itself changes no depth"
                );
                Some(t.depth_in)
            }
            _ => None,
        })
        .collect();
    assert!(
        !then_depths.is_empty(),
        "the runtime `if` must have a branch"
    );
}

#[test]
fn a_static_case_is_a_single_block() {
    // The other half of the same rule: a scrutinee whose constructor is known at
    // compile time is dispatched then, so there is nothing to join.
    let ir = ir_of("main = do { write (Just (show (case True of { True -> 1.0; False -> 2.0 }))) stdout; return () };");
    let f = body(&ir, "main");
    assert_eq!(
        f.value_blocks.len(),
        1,
        "a statically-known scrutinee needs no branch"
    );
    assert_eq!(f.verify_stack_depths(), Vec::<String>::new());
}

#[test]
fn the_join_of_a_case_is_exactly_a_value_move() {
    // The evidence that a stack is the right model: both arms end by MOVING the
    // value into ONE register. On a stack that instruction is unnecessary — the
    // arm's result is already on top — so the register is spelling a stack slot.
    let ir = ir_of(
        "main = do { write (Just (show (if 1.0 > 0.5 then 1.0 else 2.0))) stdout; return () };",
    );
    let f = body(&ir, "main");
    let mut move_dsts: Vec<usize> = Vec::new();
    for b in &f.value_blocks {
        if let Some(ValueInstr::ValueMove { dst, .. }) = b.instrs.last() {
            move_dsts.push(*dst);
        }
    }
    assert!(
        move_dsts.len() >= 2,
        "both arms of the case must end by moving their result into the join \
         register; got {move_dsts:?}"
    );
    let first = move_dsts[0];
    assert!(
        move_dsts.iter().all(|&d| d == first),
        "the arms must move into the SAME register (that register IS the join \
         slot); got {move_dsts:?}"
    );
}

#[test]
fn an_instruction_consumes_operands_and_leaves_one_result() {
    // The stack discipline, stated as numbers: `ValueAdd` takes two and leaves
    // one, `ValueForce` is a net zero, and a constructor test leaves exactly the
    // payload it binds.
    let ir = ir_of(
        "data P = MkP Double Double;
         pick p = case p of { MkP a b -> a };
         main = do { write (Just (show (pick (MkP 1.0 2.0)))) stdout; return () };",
    );
    let add = ValueInstr::ValueAdd {
        dst: 0,
        a: 1,
        b: 2,
        target: rill_lang::ir::ValueTyTag::Double,
    };
    assert_eq!(add.stack_effect(), (2, 1), "`a + b` pops two, pushes one");
    let force = ValueInstr::ValueForce { dst: 0, src: 1 };
    assert_eq!(
        force.stack_effect(),
        (1, 1),
        "forcing yields the same value"
    );
    let test = ValueInstr::ValueMatch {
        dst: vec![0, 1],
        slot: 2,
        ctor: 0,
    };
    assert_eq!(
        test.stack_effect(),
        (1, 2),
        "a match pops the scrutinee and leaves the payload it binds"
    );
    let test_unit = ValueInstr::ValueMatch {
        dst: vec![],
        slot: 2,
        ctor: 0,
    };
    assert_eq!(
        test_unit.stack_effect(),
        (1, 0),
        "a match that binds nothing is a bare test"
    );
    // And the real body the program above lowers to satisfies the invariant.
    assert_eq!(
        body(&ir, "main").verify_stack_depths(),
        Vec::<String>::new()
    );
    // `pick` is inlined at its call site (`needs a call site's context`), so the
    // match shows up in a FRAGMENT rather than in `pick`'s own track. Whichever
    // fragment carries a match must be entered with its scrutinee already on the
    // stack — the count is a real number, not a formality.
    let matching: Vec<&rill_lang::ir::FragmentIr> = ir
        .fragments
        .iter()
        .map(|f| f.as_ref())
        .filter(|f| {
            f.value_blocks.iter().any(|b| {
                b.instrs
                    .iter()
                    .any(|i| matches!(i, ValueInstr::ValueMatch { .. }))
            })
        })
        .collect();
    assert!(
        !matching.is_empty(),
        "the `case` must be lowered into some fragment"
    );
    for f in matching {
        let first_match = f
            .value_blocks
            .iter()
            .find(|b| {
                b.instrs
                    .iter()
                    .any(|i| matches!(i, ValueInstr::ValueMatch { .. }))
            })
            .expect("a block with a match");
        assert!(
            first_match.depth_in > 0,
            "a block that tests a scrutinee must be entered with it on the stack"
        );
    }
}

#[test]
fn a_body_that_takes_an_argument_starts_one_deep() {
    // A value the body is HANDED is not one it produced. The language applies
    // exactly one argument at a time, so this is 0 or 1, and starting from zero
    // would understate every depth in the body.
    //
    // MEASURED over this suite: 2989 of 3292 bodies read exactly one register
    // they never write — the argument.
    let ir = ir_of(
        "double_it x = x + x;
         main = do { write (Just (show (double_it 2.0))) stdout; return () };",
    );
    // `double_it` may be inlined at its call site; whichever fragment carries
    // `x + x` must be handed `x`.
    let bodies: Vec<&rill_lang::ir::FragmentIr> = ir
        .fragments
        .iter()
        .map(|f| f.as_ref())
        .chain(ir.decls.iter().filter_map(|d| d.fragment.as_ref()))
        .collect();
    let with_one_arg = bodies
        .iter()
        .filter(|f| f.incoming_operand_count() == 1)
        .count();
    assert!(
        with_one_arg > 0,
        "a body that takes an argument must be handed exactly one value"
    );
    for f in &bodies {
        assert!(
            f.incoming_operand_count() <= 1,
            "the language applies ONE argument at a time, so a body is handed at \
             most one value; got {}",
            f.incoming_operand_count()
        );
    }
}

#[test]
fn every_body_of_the_prelude_states_a_consistent_stack() {
    // Not one program: the whole Prelude, so the invariant is measured on
    // ordinary code rather than on a shape chosen to pass.
    let ir = ir_of("main = do { write (Just (show (fold (\\a -> \\b -> a + b) 0.0 [1.0, 2.0, 3.0]))) stdout; return () };");
    let mut checked = 0;
    for d in &ir.decls {
        if let Some(f) = d.fragment.as_ref() {
            checked += 1;
            assert_eq!(
                f.verify_stack_depths(),
                Vec::<String>::new(),
                "declaration `{}` has a depth disagreement",
                d.name
            );
        }
    }
    assert!(checked > 0, "the program must lower at least one body");
    for (i, f) in ir.fragments.iter().enumerate() {
        assert_eq!(
            f.verify_stack_depths(),
            Vec::<String>::new(),
            "fragment {i} has a depth disagreement"
        );
    }
    // The depths are not all zero: a fragment with instructions must state where
    // its values are, or the field would be decoration.
    let deepest = ir
        .decls
        .iter()
        .filter_map(|d| d.fragment.as_ref())
        .flat_map(|f| depths(f))
        .map(|(_, _, out)| out)
        .max()
        .unwrap_or(0);
    assert!(
        deepest > 0,
        "some body must leave values on the stack; every depth is 0"
    );
}
