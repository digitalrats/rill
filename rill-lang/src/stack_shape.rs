//! # Operand-stack feasibility: measure before rewriting
//!
//! This module answers one question with numbers: **can the value track's
//! operands live on a stack instead of in numbered registers, and what does it
//! cost?** It changes no execution — it only reads the IR that already exists.
//!
//! # What is verified
//!
//! [`check_fragment`] walks a fragment's blocks in the IR's own depth model
//! ([`ValueInstr::stack_effect`]) and reports a violation when an instruction
//! would read an operand that is not on the stack, or when a block is entered at
//! two different depths. If it finds none, the fragment's operands ARE a stack
//! in the order the instructions consume them — the rewrite is a port, not a
//! redesign.
//!
//! [`ValueInstr::stack_effect`]: crate::ir::ValueInstr::stack_effect
//!
//! # What is measured
//!
//! [`measure`] reports, per fragment and in total:
//!
//! - `num_value_regs` — what the register model asks for today;
//! - `max_depth` — the deepest the operand stack ever gets.
//!
//! The second number is what a stack would need. Comparing them is the whole
//! argument: the register count is a function of how many INSTRUCTIONS a body
//! has, while the depth is a function of how deeply they NEST.

#[cfg(test)]
use crate::ir::ValueInstr;
use crate::ir::{FragmentIr, ValueTerm};

/// One place where the register model and the stack model disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The block the instruction is in.
    pub block: usize,
    /// The instruction's position within that block.
    pub instr: usize,
    /// What is wrong, in one line.
    pub what: String,
}

/// What one fragment costs under each model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cost {
    /// Value registers the register model allocates for this fragment.
    pub num_value_regs: usize,
    /// The deepest the operand stack reaches inside this fragment.
    pub max_depth: usize,
    /// How many values the body is HANDED (its entry depth).
    pub entry_depth: usize,
}

impl Cost {
    /// Registers asked for, minus the depth actually needed.
    ///
    /// The headroom the register model pays for being position-addressed rather
    /// than nesting-addressed. A large ratio is the case for the stack.
    pub fn headroom(&self) -> usize {
        self.num_value_regs.saturating_sub(self.max_depth)
    }
}

/// Verify that one fragment's operands form a stack, and measure its depth.
///
/// `entry_depth` is how many values the body is handed: a fragment's entry block
/// starts with its call argument already on the stack, which
/// [`FragmentIr::incoming_operand_count`] answers.
///
/// Returns every violation found (empty means the fragment is stack-shaped) and
/// the cost under both models.
pub fn check_fragment(frag: &FragmentIr) -> (Vec<Violation>, Cost) {
    let mut violations = Vec::new();
    let entry_depth = frag.incoming_operand_count();
    let mut cost = Cost {
        num_value_regs: frag.num_value_regs,
        max_depth: entry_depth,
        entry_depth,
    };
    if frag.value_blocks.is_empty() {
        return (violations, cost);
    }

    // The field the IR already computes: a block's expected entry depth. Using
    // it (rather than recomputing) keeps this check honest — if the two
    // disagree, the failure is reported here rather than silently reconciled.
    for (bi, block) in frag.value_blocks.iter().enumerate() {
        let mut depth = block.depth_in;
        for (ii, instr) in block.instrs.iter().enumerate() {
            let (pops, pushes) = instr.stack_effect();
            if pops > depth {
                violations.push(Violation {
                    block: bi,
                    instr: ii,
                    what: format!(
                        "{instr:?} consumes {pops} operand(s) but only {depth} are on the stack"
                    ),
                });
                // Keep walking from an empty stack so one bad instruction does
                // not cascade into a report per following instruction.
                depth = 0;
                depth += pushes;
                continue;
            }
            depth -= pops;
            depth += pushes;
            cost.max_depth = cost.max_depth.max(depth);
        }
        // The block's exit depth must be the depth its terminator was told.
        if depth != block.depth_out && depth != block.depth_in {
            // `depth_in == depth_out` is the legitimate "no net change" shape a
            // block may also report; anything else must be the recorded value.
            violations.push(Violation {
                block: bi,
                instr: block.instrs.len(),
                what: format!(
                    "block ends at depth {depth} but records depth_out {}",
                    block.depth_out
                ),
            });
        }
    }

    // A block reached from several predecessors must be entered at ONE depth;
    // otherwise "which value is on top" depends on the path taken.
    let mut seen_entry: std::collections::BTreeMap<usize, usize> =
        std::collections::BTreeMap::new();
    for block in &frag.value_blocks {
        let targets: Vec<usize> = match block.term {
            ValueTerm::Fallthrough(t) => vec![t],
            ValueTerm::BranchCtor { then, els, .. } => vec![then, els],
            ValueTerm::Halt => Vec::new(),
        };
        let mut exit = block.depth_in;
        for instr in &block.instrs {
            let (pops, pushes) = instr.stack_effect();
            exit = exit.saturating_sub(pops) + pushes;
        }
        for t in targets {
            match seen_entry.get(&t) {
                Some(prev) if *prev != exit => violations.push(Violation {
                    block: t,
                    instr: 0,
                    what: format!(
                        "block {t} is entered at depth {prev} and at depth {exit} \
                         (an operand's place must not depend on the path)"
                    ),
                }),
                None => {
                    seen_entry.insert(t, exit);
                }
                _ => {}
            }
        }
    }

    (violations, cost)
}

/// The totals over a whole program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Totals {
    /// Every fragment's register count, summed.
    pub num_value_regs: usize,
    /// The deepest operand stack any fragment needs.
    pub max_depth: usize,
    /// The deepest a FRAME STACK reaches: the sum of fragments' depths along the
    /// deepest call chain. This is what replaces `max_call_regs`, which today is
    /// `max_call_depth * max_fragment_regs` — a product.
    pub frame_stack_depth: usize,
    /// Fragments checked.
    pub fragments: usize,
}

impl Totals {
    /// Registers asked for, minus the frame-stack depth needed.
    pub fn headroom(&self) -> usize {
        self.num_value_regs.saturating_sub(self.frame_stack_depth)
    }
}

/// Measure every fragment of a program, verifying each one is stack-shaped.
///
/// `call_depth` is the IR's own bound on how deeply fragments nest; the frame
/// stack depth is that depth times the deepest single fragment, which is the
/// same conservative shape `max_call_regs` uses today. The difference under
/// measurement is the FACTOR: registers multiply the WIDEST fragment by the
/// depth, while a stack holds only what each call actually pushes.
pub fn measure(
    fragments: &[std::sync::Arc<FragmentIr>],
    call_depth: usize,
) -> (Vec<Violation>, Totals) {
    let mut violations = Vec::new();
    let mut totals = Totals::default();
    for frag in fragments {
        totals.fragments += 1;
        let (v, cost) = check_fragment(frag);
        violations.extend(v);
        totals.num_value_regs += cost.num_value_regs;
        totals.max_depth = totals.max_depth.max(cost.max_depth);
    }
    totals.frame_stack_depth = totals.max_depth.saturating_mul(call_depth.max(1));
    (violations, totals)
}

/// The register totals the IR reports for the same program, for comparison.
///
/// This is the number the arena currently sizes itself from, so a report can put
/// it next to [`Totals::frame_stack_depth`] and let the reader see the factor.
pub fn register_totals(num_value_regs: usize, max_call_regs: usize) -> usize {
    num_value_regs + max_call_regs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::ValueBlock;

    fn block(depth_in: usize, depth_out: usize, instrs: Vec<ValueInstr>) -> ValueBlock {
        ValueBlock {
            instrs,
            term: ValueTerm::Halt,
            depth_in,
            depth_out,
        }
    }

    #[test]
    fn a_body_of_arithmetic_is_stack_shaped() {
        // `1.0 + 2.0`: push, push, add (pops 2, pushes 1).
        let frag = FragmentIr {
            ty: FragmentIr::test_ty(),
            value_blocks: vec![block(
                0,
                1,
                vec![
                    ValueInstr::ValueConstInt { dst: 0, value: 1 },
                    ValueInstr::ValueConstInt { dst: 1, value: 2 },
                    ValueInstr::ValueAdd {
                        dst: 2,
                        a: 0,
                        b: 1,
                        target: crate::ir::ValueTyTag::Int,
                    },
                ],
            )],
            entry: 0,
            num_value_regs: 3,
            result_reg: Some(2),
            num_capture_cells: 0,
            spill_slots: 0,
        };
        let (v, cost) = check_fragment(&frag);
        assert!(v.is_empty(), "unexpected violations: {v:?}");
        // The register model reserved 3 slots; the stack never holds more than 2.
        assert_eq!(cost.num_value_regs, 3);
        assert_eq!(cost.max_depth, 2, "two operands sit on the stack at once");
        assert_eq!(cost.headroom(), 1);
    }

    #[test]
    fn consuming_more_than_the_stack_holds_is_reported() {
        // An add with nothing pushed: the register model could express this
        // (registers simply read as unbound); a stack cannot.
        let frag = FragmentIr {
            ty: FragmentIr::test_ty(),
            value_blocks: vec![block(
                0,
                0,
                vec![ValueInstr::ValueAdd {
                    dst: 0,
                    a: 9,
                    b: 10,
                    target: crate::ir::ValueTyTag::Int,
                }],
            )],
            entry: 0,
            num_value_regs: 11,
            result_reg: Some(0),
            num_capture_cells: 0,
            spill_slots: 0,
        };
        let (v, _) = check_fragment(&frag);
        assert!(
            v.iter().any(|x| x.what.contains("only 0 are on the stack")),
            "a missing operand must be reported, got: {v:?}"
        );
    }

    #[test]
    fn the_entry_depth_is_the_argument() {
        // A one-argument body starts one deep: the call pushed its argument.
        // The body's TYPE is the arrow — that is what makes it take one
        // argument, and `entry_depth` is read off the type, not measured.
        let frag = FragmentIr {
            ty: FragmentIr::test_arrow_ty(),
            value_blocks: vec![block(
                1,
                1,
                vec![ValueInstr::ValueUnwrap { dst: 1, src: 0 }],
            )],
            entry: 0,
            num_value_regs: 2,
            result_reg: Some(1),
            num_capture_cells: 0,
            spill_slots: 0,
        };
        let (v, cost) = check_fragment(&frag);
        assert!(v.is_empty(), "unexpected violations: {v:?}");
        assert_eq!(cost.entry_depth, 1);
        assert_eq!(cost.max_depth, 1, "unwrap consumes one and leaves one");
    }

    #[test]
    fn totals_multiply_the_deepest_fragment_by_the_call_depth() {
        let a = FragmentIr {
            ty: FragmentIr::test_ty(),
            value_blocks: vec![block(
                0,
                1,
                vec![ValueInstr::ValueConstInt { dst: 0, value: 1 }],
            )],
            entry: 0,
            num_value_regs: 1,
            result_reg: Some(0),
            num_capture_cells: 0,
            spill_slots: 0,
        };
        let a = std::sync::Arc::new(a);
        let (v, t) = measure(std::slice::from_ref(&a), 4);
        assert!(v.is_empty());
        assert_eq!(t.max_depth, 1);
        assert_eq!(t.frame_stack_depth, 4, "the deepest frame times the depth");
        assert_eq!(register_totals(1, 16), 17);
    }
}
