//! Runtime layer: primitive implementations and the uniform result protocol.
//!
//! Every primitive operation lives here as a function over `(CoreProgram, Vm)`
//! that returns a [`PrimResult`]. Runtime functions never call the machine
//! recursively: an operation that needs a language closure returns
//! [`PrimResult::Callback`] and the machine drives the callback through its
//! explicit frame stack, then resumes the operation through [`PrimState`].
//!
//! This is the contract the future Cranelift JIT calls as external functions:
//! the same entries, the same arguments, the same result protocol.

use rill_core::math::Transcendental;

use crate::arena::{ArenaRef, ThunkState, Value};
use crate::backend::stg::ir::{CoreProgram, CtorKind, FuncDef, FuncId, FuncKind, Prim};
use crate::backend::stg::prim;
use crate::ir::Fault;
use crate::vm::Vm;

/// The uniform result of one runtime operation or function call.
pub(crate) enum PrimResult {
    /// The operation completed with an owned value.
    Value(ArenaRef),
    /// The operation needs a language callable applied to an argument; the
    /// machine performs the application and delivers the result back to the
    /// resumable state.
    Callback {
        /// The callable to apply (owned claim).
        callee: ArenaRef,
        /// The argument to apply it to, if any (owned claim).
        arg: Option<ArenaRef>,
        /// Continuation state, or `None` to reuse the current one.
        state: Option<prim::CallbackState>,
    },
    /// The operation needs an arena value forced to WHNF before it can
    /// continue; the machine forces it through its explicit frames and delivers
    /// the result back to the resumable state.
    Force {
        /// The value to force (owned claim).
        value: ArenaRef,
        /// Continuation state, or `None` to reuse the current one.
        state: Option<prim::CallbackState>,
    },
    /// The operation failed with a language fault.
    Fault(Fault),
}

/// Run one primitive operation with its evaluated argument values.
pub(crate) fn run_prim<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    prim: &Prim,
    args: &[ArenaRef],
) -> PrimResult {
    prim::run(prog, vm, prim, args)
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

/// Apply a first-class callable to one argument (or niladic when `arg` is
/// `None`), returning the result through the callback protocol.
///
/// The caller (the machine) has already forced the callee to WHNF.
pub(crate) fn apply_callable<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    callee: ArenaRef,
    arg: Option<ArenaRef>,
) -> PrimResult {
    let kind = vm.heap.arena.get(callee).cloned();
    match kind {
        Some(Value::StgPrim {
            func, env, cell, ..
        }) => {
            let def = prog.func(FuncId(func)).cloned();
            let Some(def) = def else {
                return PrimResult::Fault(Fault::User {
                    message: format!("missing function entry {func}"),
                });
            };
            // A lazy closure with a memo cell is a THUNK: forcing is done by
            // the machine before apply, so reaching here with a cell means the
            // callable itself is suspended and cannot be applied until forced.
            let _ = cell;
            let mut fields: Vec<ArenaRef> = match vm.heap.arena.get(env) {
                Some(Value::Sum(0, fs)) => fs.clone(),
                _ => Vec::new(),
            };
            if let Some(a) = arg {
                fields.push(a);
            }
            match &def.kind {
                FuncKind::Closure { fragment, lazy } => {
                    let _ = lazy;
                    if fields.len() < def.arity {
                        // Partially applied closure: rebuild the callable with
                        // the grown argument record.
                        let owned: Vec<ArenaRef> = fields
                            .iter()
                            .filter_map(|r| vm.heap.arena.copy(*r).ok())
                            .collect();
                        return match prim::alloc_sum(vm, 0, owned) {
                            Some(new_env) => {
                                let v = Value::StgPrim {
                                    func,
                                    env: new_env,
                                    arg: None,
                                    cell: None,
                                };
                                match vm.heap.arena.alloc(v) {
                                    Ok(r) => PrimResult::Value(r),
                                    Err((_, v)) => {
                                        prim::drop_children(vm, &v);
                                        PrimResult::Fault(Fault::Exhausted {
                                            what: "value arena capacity",
                                        })
                                    }
                                }
                            }
                            None => PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            }),
                        };
                    }
                    let _ = fragment;
                    PrimResult::Callback {
                        callee,
                        arg,
                        state: None,
                    }
                }
                FuncKind::Prim(p) => {
                    if fields.len() < def.arity {
                        let owned: Vec<ArenaRef> = fields
                            .iter()
                            .filter_map(|r| vm.heap.arena.copy(*r).ok())
                            .collect();
                        return match prim::alloc_sum(vm, 0, owned) {
                            Some(new_env) => {
                                let v = Value::StgPrim {
                                    func,
                                    env: new_env,
                                    arg: None,
                                    cell: None,
                                };
                                match vm.heap.arena.alloc(v) {
                                    Ok(r) => PrimResult::Value(r),
                                    Err((_, v)) => {
                                        prim::drop_children(vm, &v);
                                        PrimResult::Fault(Fault::Exhausted {
                                            what: "value arena capacity",
                                        })
                                    }
                                }
                            }
                            None => PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            }),
                        };
                    }
                    let args: Vec<ArenaRef> = fields
                        .iter()
                        .filter_map(|r| vm.heap.arena.copy(*r).ok())
                        .collect();
                    let out = prim::run(prog, vm, p, &args);
                    for a in args {
                        vm.heap.arena.drop_ref(a);
                    }
                    out
                }
                FuncKind::Builtin { symbol } => {
                    if fields.len() < def.arity {
                        let owned: Vec<ArenaRef> = fields
                            .iter()
                            .filter_map(|r| vm.heap.arena.copy(*r).ok())
                            .collect();
                        return match prim::alloc_sum(vm, 0, owned) {
                            Some(new_env) => {
                                let v = Value::StgPrim {
                                    func,
                                    env: new_env,
                                    arg: None,
                                    cell: None,
                                };
                                match vm.heap.arena.alloc(v) {
                                    Ok(r) => PrimResult::Value(r),
                                    Err((_, v)) => {
                                        prim::drop_children(vm, &v);
                                        PrimResult::Fault(Fault::Exhausted {
                                            what: "value arena capacity",
                                        })
                                    }
                                }
                            }
                            None => PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            }),
                        };
                    }
                    // Copy args out of the env so the arena can be borrowed
                    // mutably by the primitive.
                    let args: Vec<ArenaRef> = fields
                        .iter()
                        .filter_map(|r| vm.heap.arena.copy(*r).ok())
                        .collect();
                    let out = crate::backend::registry::invoke(
                        symbol,
                        crate::backend::registry::ProgramView::Core(prog),
                        vm,
                        &args,
                    );
                    for a in args {
                        vm.heap.arena.drop_ref(a);
                    }
                    out
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "unexpected callable kind".into(),
                }),
            }
        }
        Some(Value::BuiltinCallable { op, env, .. }) => {
            // Legacy callables are not produced by the new backend; reject them
            // cleanly if a hand-built value reaches here.
            let _ = (op, env);
            PrimResult::Fault(Fault::User {
                message: "legacy builtin callable in STG runtime".into(),
            })
        }
        Some(Value::Callable {
            fragment,
            env,
            arg: targ,
            ..
        }) => {
            // A value produced by the legacy path (e.g. a hand-built IR or a
            // legacy hole fragment) can still be applied through the new
            // machine by entering its fragment body through the core table.
            let _ = (fragment, env, targ);
            PrimResult::Fault(Fault::User {
                message: "legacy callable in STG runtime".into(),
            })
        }
        Some(Value::ThunkCell(ThunkState::Forced(r))) => {
            // Already forced: deliver the inner ref to the caller by treating
            // it as the result of a zero-cost identity call.
            PrimResult::Value(r)
        }
        _ => PrimResult::Fault(Fault::User {
            message: "value is not callable".into(),
        }),
    }
}
