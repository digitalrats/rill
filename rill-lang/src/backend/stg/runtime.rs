//! Runtime layer: primitive implementations and the uniform result protocol.
//!
//! Every primitive operation lives here as a function over `(CoreProgram, Vm)`
//! that returns a [`PrimResult`]: an owned value or a fault. A call is
//! application of a value to an argument and always produces a value — there is
//! no suspension of a primitive and no continuation state to resume.

use rill_core::math::Transcendental;

use crate::arena::ArenaRef;
use crate::backend::stg::ir::{CoreProgram, CtorKind, FuncDef, FuncId, FuncKind};
use crate::backend::stg::prim;
use crate::ir::Fault;
use crate::vm::Vm;

/// The uniform result of one runtime operation or function call: a value or a
/// fault. An application always returns a value (or diverges with a fault).
pub(crate) enum PrimResult {
    /// The operation completed with an owned value.
    Value(ArenaRef),
    /// The operation failed with a language fault.
    Fault(Fault),
}

/// Run one builtin SYMBOL through the symbol-keyed registry (the uniform entry
/// point for both backends' builtin dispatch).
pub(crate) fn run_symbol<T: Transcendental, const BUF: usize>(
    symbol: &str,
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> PrimResult {
    crate::backend::registry::invoke(
        symbol,
        crate::backend::registry::ProgramView::Core(prog),
        vm,
        args,
    )
}

/// Which arguments a function entry forces to WHNF before the runtime sees
/// them. This is the ONE demand table for calls.
///
/// * constructors (`Sum`, `Nil`) and closure creation do not force their
///   arguments; `LazyCons` forces neither head nor tail;
/// * every primitive forces all its operands (the old `exec_value_call_builtin`
///   blanket demand), except that `LazyCons` is a constructor and `FaultPrim`
///   needs its message text which is read through the cons chain (still WHNF);
/// * host functions force all their operands.
pub(crate) fn demand_mask(func: &FuncDef) -> Vec<bool> {
    match &func.kind {
        FuncKind::Ctor(CtorKind::LazyCons) | FuncKind::Ctor(CtorKind::Nil) => {
            vec![false; func.arity]
        }
        FuncKind::Ctor(CtorKind::Sum(_)) => vec![false; func.arity],
        FuncKind::Closure { .. } => vec![false; func.arity],
        // `:` is a constructor: it must not force its tail (or its head).
        FuncKind::Builtin { symbol } if symbol == ":" => vec![false; func.arity],
        FuncKind::Builtin { .. } | FuncKind::Prim(_) => vec![true; func.arity],
    }
}

/// Call a function-table entry with evaluated argument values.
pub(crate) fn run_func_call<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    func: FuncId,
    args: &[ArenaRef],
) -> PrimResult {
    let Some(def) = prog.func(func) else {
        return PrimResult::Fault(Fault::User {
            message: format!("missing function entry {func:?}"),
        });
    };
    match &def.kind {
        FuncKind::Ctor(kind) => prim::run_ctor(prog, vm, *kind, args),
        FuncKind::Closure { fragment, lazy } => {
            prim::make_closure(prog, vm, *fragment, *lazy, args)
        }
        FuncKind::Builtin { symbol } => {
            // A builtin function-table entry called with fewer arguments is a
            // curried callable value; with enough arguments it runs through the
            // symbol-keyed registry.
            if args.len() < def.arity {
                prim::make_prim_closure(prog, vm, func, args)
            } else {
                crate::backend::registry::invoke(
                    symbol,
                    crate::backend::registry::ProgramView::Core(prog),
                    vm,
                    args,
                )
            }
        }
        FuncKind::Prim(p) => {
            if args.len() < def.arity {
                prim::make_prim_closure(prog, vm, func, args)
            } else {
                prim::run(prog, vm, p, args)
            }
        }
    }
}
