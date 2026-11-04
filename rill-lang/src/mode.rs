//! Evaluation mode: the strict/complete contract.
//!
//! [`Mode`] is the SURFACE name a program selects (`{-# MODE strict #-}`); it
//! maps 1:1 onto [`EvalPolicy`], which is what the implementation reads. Splitting
//! them makes the two decisions explicit: rill has ONE evaluator with two
//! policies, not two evaluators.
//!
//! Measured on `10827c3`: after OD-1 (`9a33f36`, a Strict `let` binds once) and
//! OD-76 (`e801a15`, local recursion is rejected instead of crashing) the modes
//! differ ONLY in these two flags. Design:
//! `docs/superpowers/specs/2026-11-04-rill-lang-unified-evaluator-design.md`.

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Evaluation contract selected per program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Mode {
    /// Current behavior: eager value track, recursion banned.
    #[default]
    Strict,
    /// Lazy (call-by-need) value track, Haskell-style recursion.
    Complete,
}

impl Mode {
    /// The policy this mode selects.
    ///
    /// The two flags are what lowering actually asks about; `Mode` is only the
    /// surface spelling. They are kept separate rather than collapsed into this
    /// enum so a future policy (`allow_cycles: true, lazy_calls: false`, i.e.
    /// recursion without thunks) does not need a new variant.
    pub fn policy(self) -> EvalPolicy {
        match self {
            Mode::Strict => EvalPolicy::STRICT,
            Mode::Complete => EvalPolicy::COMPLETE,
        }
    }
}

/// The two decisions the evaluator actually takes.
///
/// Everything else that Strict and Complete used to decide differently is one
/// path now: a `let` binds once in both (OD-1), and a local recursive binding is
/// rejected rather than crashing (OD-76).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EvalPolicy {
    /// Suspend a call as a thunk (`ValueCallLazy`) instead of running it now.
    ///
    /// This is the ONLY thing that puts a thunk into the IR, and therefore the
    /// only thing that makes a run allocate thunk cells. `false` is the RT
    /// contract: no lazy machinery on the hot path, and the runtime call stack is
    /// statically bounded.
    pub lazy_calls: bool,
    /// Allow a cyclic call graph and cyclic value bindings.
    ///
    /// `false` rejects such a program at compile time (OD-76), which is what
    /// makes the call stack bound above sound. `true` is Haskell 2010.
    pub allow_cycles: bool,
}

impl EvalPolicy {
    /// Eager calls, no cycles — the RT contract.
    pub const STRICT: Self = Self {
        lazy_calls: false,
        allow_cycles: false,
    };
    /// Suspended calls, cycles allowed — Haskell 2010.
    pub const COMPLETE: Self = Self {
        lazy_calls: true,
        allow_cycles: true,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_strict() {
        assert_eq!(Mode::default(), Mode::Strict);
    }

    /// The two flags are the whole difference between the modes; this pins the
    /// mapping so a new variant cannot silently inherit the wrong policy.
    #[test]
    fn each_mode_selects_its_policy() {
        assert_eq!(Mode::Strict.policy(), EvalPolicy::STRICT);
        assert_eq!(Mode::Complete.policy(), EvalPolicy::COMPLETE);
    }

    /// `Strict` must never suspend a call: that is the RT guarantee.
    #[test]
    fn the_strict_policy_emits_no_thunks() {
        assert!(!EvalPolicy::STRICT.lazy_calls);
        assert!(!EvalPolicy::STRICT.allow_cycles);
    }
}
