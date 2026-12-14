//! Evaluation mode: the realtime/Haskell-2010 contract.
//!
//! [`Mode`] is the SURFACE name a program selects (`{-# MODE realtime #-}`); it
//! maps 1:1 onto [`EvalPolicy`], which is what the implementation reads. Splitting
//! them makes the two decisions explicit: rill has ONE evaluator with two
//! policies, not two evaluators.
//!
//! **`Complete` is the DEFAULT, because rill IS Haskell 2010.** The restriction
//! is the thing a program OPTS INTO, so the pragma names the restriction
//! (`realtime`) and there is no pragma for "the language" — a source that says
//! nothing gets the language. `{-# MODE complete #-}` is still ACCEPTED as an
//! explicit way to say "the default"; the old spelling of the restriction,
//! `{-# MODE strict #-}`, is NOT — two names for one mode would reintroduce the
//! ambiguity this rename removed.
//!
//! The name `realtime` is a CONTRACT, not a label: it promises a statically
//! bounded call stack and no thunk cells on the hot path (see
//! [`EvalPolicy::REALTIME`]). A program under it that allocates a structure
//! whose size is only known at run time breaks that promise — `listRange` and
//! `concatMap` do today, which is why `ListRange` is scheduled for deletion.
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
    /// Eager value track, recursion banned — the opt-in hard real-time
    /// restriction. NOT the default: rill IS Haskell 2010, so the full language
    /// is the baseline and this is what a program opts INTO when it needs the
    /// guarantees.
    Realtime,
    /// Eager value track, recursion ALLOWED.
    ///
    /// The middle point `mode.rs` was designed around: calls are not suspended
    /// (no thunk cells, so no lazy machinery on the hot path) while a
    /// definition may still name itself. The bound is the ARENA, not the call
    /// stack: storage is pre-allocated at compile time and a structure that
    /// outgrows it is a CLEAN FAULT — measured, `foldlOverList` over a list of
    /// 64..8192 elements latches `value-track resource exhausted` and never
    /// overflows the native stack.
    ///
    /// That is a weaker guarantee than [`Mode::Realtime`] and a real one: the
    /// recursion depth is bounded by the arena capacity, which is a static
    /// property of the program. It is the mode that makes the LIBRARY usable
    /// (`foldl`, `map`, `show` over a list) without giving up eager
    /// evaluation.
    RelaxedRT,
    /// Lazy (call-by-need) value track, Haskell-style recursion — Haskell 2010
    /// proper, and therefore the DEFAULT.
    #[default]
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
            Mode::Realtime => EvalPolicy::REALTIME,
            Mode::RelaxedRT => EvalPolicy::RELAXED_RT,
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
    pub const REALTIME: Self = Self {
        lazy_calls: false,
        allow_cycles: false,
    };
    /// Eager calls, cycles allowed.
    ///
    /// The combination `mode.rs` names as the reason the two flags are separate
    /// rather than collapsed into the enum: no thunk cells (so no lazy
    /// machinery), but a definition may call itself. The stack is bounded by the
    /// PRE-ALLOCATED arena instead of by a recursion ban — a structure that
    /// outgrows it faults (measured: `value-track resource exhausted`, never a
    /// native stack overflow).
    pub const RELAXED_RT: Self = Self {
        lazy_calls: false,
        allow_cycles: true,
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
    fn the_default_is_the_language() {
        assert_eq!(Mode::default(), Mode::Complete);
    }

    /// The two flags are the whole difference between the modes; this pins the
    /// mapping so a new variant cannot silently inherit the wrong policy.
    #[test]
    fn each_mode_selects_its_policy() {
        assert_eq!(Mode::Realtime.policy(), EvalPolicy::REALTIME);
        assert_eq!(Mode::Complete.policy(), EvalPolicy::COMPLETE);
    }

    /// `Strict` must never suspend a call: that is the RT guarantee.
    #[test]
    fn the_strict_policy_emits_no_thunks() {
        assert!(!EvalPolicy::REALTIME.lazy_calls);
        assert!(!EvalPolicy::REALTIME.allow_cycles);
    }
}
