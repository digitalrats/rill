//! Primitive implementations for the STG runtime.
//!
//! Each arm is a pure runtime function over `(CoreProgram, Vm)` returning a
//! [`PrimResult`]. No arm calls the machine recursively: primitives that need
//! a language closure return `PrimResult::Callback` and resume through
//! [`CallbackState`].

use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};
use rill_core::math::Transcendental;

use crate::arena::{ArenaRef, ThunkState, Value};
use crate::backend::stg::ir::{CoreProgram, CtorKind, FuncId, Prim};
use crate::backend::stg::runtime::{PrimResult, PrimState};
use crate::ir::Fault;
use crate::vm::Vm;

/// Opaque continuation payload for a primitive that is waiting for a callback.
pub(crate) enum CallbackState {
    /// A primitive whose callback needs no extra state.
    Simple,
}

/// The result of allocating a constructor value.
pub(crate) fn alloc_sum<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    tag: u32,
    fields: Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let mut owned = Vec::with_capacity(fields.len());
    for f in &fields {
        match vm.heap.arena.copy(*f) {
            Ok(c) => owned.push(c),
            Err(_) => {
                for c in owned {
                    vm.heap.arena.drop_ref(c);
                }
                return None;
            }
        }
    }
    match vm.heap.arena.alloc(Value::Sum(tag, owned)) {
        Ok(r) => Some(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            None
        }
    }
}

/// Release the children of an owned `Value` (used when an arena allocation is
/// refused).
pub(crate) fn drop_children<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: &Value<T>,
) {
    match v {
        Value::Sum(_, fields) => {
            for f in fields {
                vm.heap.arena.drop_ref(*f);
            }
        }
        Value::Callable { env, arg, cell, .. } => {
            vm.heap.arena.drop_ref(*env);
            if let Some(a) = arg {
                vm.heap.arena.drop_ref(*a);
            }
            if let Some(c) = cell {
                vm.heap.arena.drop_ref(*c);
            }
        }
        Value::BuiltinCallable { env, cell, .. } | Value::StgPrim { env, cell, .. } => {
            vm.heap.arena.drop_ref(*env);
            if let Some(c) = cell {
                vm.heap.arena.drop_ref(*c);
            }
        }
        Value::Map { pairs } => {
            for (k, val) in pairs {
                vm.heap.arena.drop_ref(*k);
                vm.heap.arena.drop_ref(*val);
            }
        }
        Value::Set { elems } => {
            for e in elems {
                vm.heap.arena.drop_ref(*e);
            }
        }
        Value::Array { bounds, elems } => {
            vm.heap.arena.drop_ref(*bounds);
            for e in elems {
                vm.heap.arena.drop_ref(*e);
            }
        }
        Value::ThunkCell(ThunkState::Forced(r)) => vm.heap.arena.drop_ref(*r),
        Value::Cons(h, t) => {
            vm.heap.arena.drop_ref(*h);
            vm.heap.arena.drop_ref(*t);
        }
        _ => {}
    }
}

/// Share an arena ref into a fresh owned claim.
pub(crate) fn copy_owned<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Result<ArenaRef, Fault> {
    vm.heap.arena.copy(r).map_err(|_| Fault::Exhausted {
        what: "value arena capacity",
    })
}

/// Build a `Sum(0, fields)` argument record for a curried callable.
pub(crate) fn make_env<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    fields: &[ArenaRef],
) -> Result<ArenaRef, Fault> {
    let owned: Vec<ArenaRef> = fields
        .iter()
        .filter_map(|r| vm.heap.arena.copy(*r).ok())
        .collect();
    if owned.len() != fields.len() {
        for c in owned {
            vm.heap.arena.drop_ref(c);
        }
        return Err(Fault::Exhausted {
            what: "value arena capacity",
        });
    }
    match vm.heap.arena.alloc(Value::Sum(0, owned)) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Build a curried primitive callable value.
pub(crate) fn make_prim_closure<T: Transcendental, const BUF: usize>(
    _prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    func: FuncId,
    args: &[ArenaRef],
) -> PrimResult {
    let env = match make_env(vm, args) {
        Ok(e) => e,
        Err(f) => return PrimResult::Fault(f),
    };
    match vm.heap.arena.alloc(Value::StgPrim {
        func: func.0,
        env,
        arg: None,
        cell: None,
    }) {
        Ok(r) => PrimResult::Value(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Build a closure (or a thunk when `lazy`) over a fragment and its captures.
pub(crate) fn make_closure<T: Transcendental, const BUF: usize>(
    _prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    fragment: u32,
    lazy: bool,
    captures: &[ArenaRef],
) -> PrimResult {
    let env = match make_env(vm, captures) {
        Ok(e) => e,
        Err(f) => return PrimResult::Fault(f),
    };
    let cell = if lazy {
        match vm.heap.arena.alloc(Value::ThunkCell(ThunkState::Unforced)) {
            Ok(c) => Some(c),
            Err(_) => {
                vm.heap.arena.drop_ref(env);
                return PrimResult::Fault(Fault::Exhausted {
                    what: "value arena capacity",
                });
            }
        }
    } else {
        None
    };
    match vm.heap.arena.alloc(Value::Callable {
        fragment,
        env,
        arg: None,
        cell,
    }) {
        Ok(r) => PrimResult::Value(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Build a constructor value.
pub(crate) fn run_ctor<T: Transcendental, const BUF: usize>(
    _prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    kind: CtorKind,
    args: &[ArenaRef],
) -> PrimResult {
    match kind {
        CtorKind::Sum(tag) => match alloc_sum(vm, tag, args.to_vec()) {
            Some(r) => PrimResult::Value(r),
            None => PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            }),
        },
        CtorKind::Nil => match vm.heap.arena.alloc(Value::Nil) {
            Ok(r) => PrimResult::Value(r),
            Err(_) => PrimResult::Fault(Fault::Exhausted {
                what: "value arena capacity",
            }),
        },
        CtorKind::LazyCons => {
            let (Some(&h), Some(&t)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "`:` needs two arguments".into(),
                });
            };
            let hc = match copy_owned(vm, h) {
                Ok(c) => c,
                Err(f) => return PrimResult::Fault(f),
            };
            let tc = match copy_owned(vm, t) {
                Ok(c) => c,
                Err(f) => {
                    vm.heap.arena.drop_ref(hc);
                    return PrimResult::Fault(f);
                }
            };
            match vm.heap.arena.alloc(Value::Cons(hc, tc)) {
                Ok(r) => PrimResult::Value(r),
                Err((_, v)) => {
                    drop_children(vm, &v);
                    PrimResult::Fault(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
    }
}

/// Allocate an unlifted `Int#` leaf (a literal atom's value).
fn alloc_int_leaf<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: i64,
) -> Result<ArenaRef, Fault> {
    vm.heap
        .arena
        .alloc(Value::IntHash(v))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })
}

/// Allocate a lifted `Int` (`I# Int#`).
fn alloc_int<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: i64,
) -> Result<ArenaRef, Fault> {
    let payload = vm
        .heap
        .arena
        .alloc(Value::IntHash(v))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })?;
    match vm.heap.arena.alloc(Value::Sum(0, vec![payload])) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Allocate an unlifted `Double#` leaf (a literal atom's value).
fn alloc_double_leaf<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: f64,
) -> Result<ArenaRef, Fault> {
    vm.heap
        .arena
        .alloc(Value::DoubleHash(v))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })
}

/// Allocate a lifted `Double` (`D# Double#`).
fn alloc_double<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: f64,
) -> Result<ArenaRef, Fault> {
    let payload = vm
        .heap
        .arena
        .alloc(Value::DoubleHash(v))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })?;
    match vm.heap.arena.alloc(Value::Sum(0, vec![payload])) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Allocate a lifted `Char` (`C# Char#`).
fn alloc_char<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: u32,
) -> Result<ArenaRef, Fault> {
    let payload = vm
        .heap
        .arena
        .alloc(Value::IntHash(v as i64))
        .map_err(|_| Fault::Exhausted {
            what: "value arena capacity",
        })?;
    match vm.heap.arena.alloc(Value::Sum(0, vec![payload])) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// The `Int#` payload of a lifted `Int`.
fn un_int<T: Transcendental>(arena: &crate::arena::Arena<Value<T>>, r: ArenaRef) -> Option<i64> {
    match arena.get(r)? {
        Value::IntHash(i) => Some(*i),
        Value::Sum(_, payload) => match arena.get(*payload.first()?)? {
            Value::IntHash(i) => Some(*i),
            _ => None,
        },
        _ => None,
    }
}

/// The `Double#` payload of a lifted `Double`.
fn un_double<T: Transcendental>(arena: &crate::arena::Arena<Value<T>>, r: ArenaRef) -> Option<f64> {
    match arena.get(r)? {
        Value::DoubleHash(f) => Some(*f),
        Value::Sum(_, payload) => match arena.get(*payload.first()?)? {
            Value::DoubleHash(f) => Some(*f),
            _ => None,
        },
        _ => None,
    }
}

/// The `Char#` code point of a lifted `Char`.
fn un_char<T: Transcendental>(arena: &crate::arena::Arena<Value<T>>, r: ArenaRef) -> Option<u32> {
    match arena.get(r)? {
        Value::CharHash(c) => Some(*c),
        Value::IntHash(c) => u32::try_from(*c).ok(),
        Value::Sum(_, payload) => match arena.get(*payload.first()?)? {
            Value::CharHash(c) => Some(*c),
            Value::IntHash(c) => u32::try_from(*c).ok(),
            _ => None,
        },
        _ => None,
    }
}

/// Decode an `Integer` sum to its exact value.
fn un_integer<T: Transcendental>(
    arena: &crate::arena::Arena<Value<T>>,
    r: ArenaRef,
) -> Option<BigInt> {
    let Value::Sum(tag, payload) = arena.get(r)? else {
        return None;
    };
    let head = arena.get(*payload.first()?)?;
    match (*tag, head) {
        (0, Value::IntHash(i)) => Some(BigInt::from(*i)),
        (1, Value::Bytes(b)) => Some(BigInt::from_bytes_be(num_bigint::Sign::Plus, b)),
        (2, Value::Bytes(b)) => Some(BigInt::from_bytes_be(num_bigint::Sign::Minus, b)),
        _ => None,
    }
}

/// Allocate an `Integer` sum from an exact value.
fn alloc_integer<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: BigInt,
) -> Result<ArenaRef, Fault> {
    let (tag, payload) = match v.to_i64() {
        Some(i) => (0u32, Value::IntHash(i)),
        None if v.sign() == num_bigint::Sign::Minus => {
            let mut bytes = v.magnitude().to_bytes_be();
            while !bytes.len().is_multiple_of(8) {
                bytes.insert(0, 0);
            }
            (2u32, Value::Bytes(Box::new(bytes)))
        }
        None => {
            let mut bytes = v.magnitude().to_bytes_be();
            while !bytes.len().is_multiple_of(8) {
                bytes.insert(0, 0);
            }
            (1u32, Value::Bytes(Box::new(bytes)))
        }
    };
    let payload_ref = vm.heap.arena.alloc(payload).map_err(|_| Fault::Exhausted {
        what: "value arena capacity",
    })?;
    match vm.heap.arena.alloc(Value::Sum(tag, vec![payload_ref])) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Allocate an atom literal as the EXISTING `#`-typed payload (`Int#`/`Double#`/
/// `Char#`/`ByteArray#`), never as a lifted constructor: lifting is the
/// constructor's job (`I#`/`D#`/`C#`).
pub(crate) fn alloc_literal<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    lit: &crate::ir::Lit,
) -> Result<ArenaRef, Fault> {
    match lit {
        crate::ir::Lit::Int(i) => alloc_int_leaf(vm, *i),
        crate::ir::Lit::Double(f) => alloc_double_leaf(vm, *f),
        crate::ir::Lit::Char(c) => {
            vm.heap
                .arena
                .alloc(Value::IntHash(*c as i64))
                .map_err(|_| Fault::Exhausted {
                    what: "value arena capacity",
                })
        }
        crate::ir::Lit::Bytes(b) => vm
            .heap
            .arena
            .alloc(Value::Bytes(Box::new(b.clone())))
            .map_err(|_| Fault::Exhausted {
                what: "value arena capacity",
            }),
    }
}

/// Run one primitive operation.
pub(crate) fn run<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    prim: &Prim,
    args: &[ArenaRef],
) -> PrimResult {
    let _ = prog;
    match prim {
        Prim::AddInt | Prim::SubInt | Prim::MulInt => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Int operation needs two operands".into(),
                });
            };
            let (x, y) = (un_int(&vm.heap.arena, a), un_int(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let v = match prim {
                        Prim::AddInt => x.wrapping_add(y),
                        Prim::SubInt => x.wrapping_sub(y),
                        Prim::MulInt => x.wrapping_mul(y),
                        _ => unreachable!(),
                    };
                    match alloc_int(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Int` arithmetic needs `Int` operands".into(),
                }),
            }
        }
        Prim::EqInt | Prim::LtInt => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Int comparison needs two operands".into(),
                });
            };
            let (x, y) = (un_int(&vm.heap.arena, a), un_int(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let b = match prim {
                        Prim::EqInt => x == y,
                        Prim::LtInt => x < y,
                        _ => unreachable!(),
                    };
                    let v = Value::bool(b);
                    match vm.heap.arena.alloc(v) {
                        Ok(r) => PrimResult::Value(r),
                        Err((_, v)) => {
                            drop_children(vm, &v);
                            PrimResult::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Int` comparison needs `Int` operands".into(),
                }),
            }
        }
        Prim::AddDouble | Prim::SubDouble | Prim::MulDouble | Prim::DivDouble => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Double operation needs two operands".into(),
                });
            };
            let (x, y) = (un_double(&vm.heap.arena, a), un_double(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => {
                    let v = match prim {
                        Prim::AddDouble => x + y,
                        Prim::SubDouble => x - y,
                        Prim::MulDouble => x * y,
                        Prim::DivDouble => x / y,
                        _ => unreachable!(),
                    };
                    match alloc_double(vm, v) {
                        Ok(r) => PrimResult::Value(r),
                        Err(f) => PrimResult::Fault(f),
                    }
                }
                _ => PrimResult::Fault(Fault::User {
                    message: "`Double` arithmetic needs `Double` operands".into(),
                }),
            }
        }
        Prim::EqDouble => {
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "binary Double comparison needs two operands".into(),
                });
            };
            let (x, y) = (un_double(&vm.heap.arena, a), un_double(&vm.heap.arena, b));
            match (x, y) {
                (Some(x), Some(y)) => match vm.heap.arena.alloc(Value::bool(x == y)) {
                    Ok(r) => PrimResult::Value(r),
                    Err((_, v)) => {
                        drop_children(vm, &v);
                        PrimResult::Fault(Fault::Exhausted {
                            what: "value arena capacity",
                        })
                    }
                },
                _ => PrimResult::Fault(Fault::User {
                    message: "`Double` comparison needs `Double` operands".into(),
                }),
            }
        }
        Prim::Fault | Prim::FaultPrim => {
            let msg = args
                .first()
                .and_then(|r| Value::<T>::text_of(&vm.heap.arena, *r))
                .unwrap_or_else(|| "error".to_string());
            PrimResult::Fault(Fault::User { message: msg })
        }
        Prim::SetError => PrimResult::Fault(Fault::NonExhaustive),
        Prim::ArrayHoleFault => PrimResult::Fault(Fault::ArrayHole),
        Prim::Compare(_) => {
            // Literal pattern tests compare atoms structurally; implement the
            // common numeric cases first (full structural order lands with the
            // numeric/collection port).
            let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
                return PrimResult::Fault(Fault::User {
                    message: "compare needs two operands".into(),
                });
            };
            let cmp = if let (Some(x), Some(y)) =
                (un_int(&vm.heap.arena, a), un_int(&vm.heap.arena, b))
            {
                x.cmp(&y) as i8
            } else if let (Some(x), Some(y)) =
                (un_double(&vm.heap.arena, a), un_double(&vm.heap.arena, b))
            {
                x.total_cmp(&y) as i8
            } else {
                return PrimResult::Fault(Fault::User {
                    message: "compare: unsupported operand kinds".into(),
                });
            };
            let b = match prim {
                Prim::Compare(crate::ir::CmpOp::Eq) => cmp == 0,
                Prim::Compare(crate::ir::CmpOp::Ne) => cmp != 0,
                Prim::Compare(crate::ir::CmpOp::Lt) => cmp < 0,
                Prim::Compare(crate::ir::CmpOp::Gt) => cmp > 0,
                Prim::Compare(crate::ir::CmpOp::Le) => cmp <= 0,
                Prim::Compare(crate::ir::CmpOp::Ge) => cmp >= 0,
                _ => unreachable!(),
            };
            match vm.heap.arena.alloc(Value::bool(b)) {
                Ok(r) => PrimResult::Value(r),
                Err((_, v)) => {
                    drop_children(vm, &v);
                    PrimResult::Fault(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        Prim::StringLit(text) => {
            // A language-side String is a [Char] cons chain: each Char is
            // `C# Char#` (tag 0 over the code point), and the chain ends in Nil.
            let mut elems: Vec<ArenaRef> = Vec::with_capacity(text.chars().count());
            for ch in text.chars() {
                let payload = match vm.heap.arena.alloc(Value::IntHash(ch as u32 as i64)) {
                    Ok(r) => r,
                    Err(_) => {
                        for e in elems {
                            vm.heap.arena.drop_ref(e);
                        }
                        return PrimResult::Fault(Fault::Exhausted {
                            what: "value arena capacity",
                        });
                    }
                };
                let cell = match vm.heap.arena.alloc(Value::Sum(0, vec![payload])) {
                    Ok(r) => r,
                    Err((_, v)) => {
                        drop_children(vm, &v);
                        for e in elems {
                            vm.heap.arena.drop_ref(e);
                        }
                        return PrimResult::Fault(Fault::Exhausted {
                            what: "value arena capacity",
                        });
                    }
                };
                elems.push(cell);
            }
            let mut tail = match vm.heap.arena.alloc(Value::Nil) {
                Ok(r) => r,
                Err(_) => {
                    for e in elems {
                        vm.heap.arena.drop_ref(e);
                    }
                    return PrimResult::Fault(Fault::Exhausted {
                        what: "value arena capacity",
                    });
                }
            };
            while let Some(head) = elems.pop() {
                match vm.heap.arena.alloc(Value::Cons(head, tail)) {
                    Ok(c) => tail = c,
                    Err((_, v)) => {
                        drop_children(vm, &v);
                        for e in elems {
                            vm.heap.arena.drop_ref(e);
                        }
                        return PrimResult::Fault(Fault::Exhausted {
                            what: "value arena capacity",
                        });
                    }
                }
            }
            PrimResult::Value(tail)
        }
        Prim::ReadParam(idx) => {
            let name = prog.param_names.get(*idx).map(|s| s.as_str()).unwrap_or("");
            let v = match vm.world.param_value(name) {
                rill_core::traits::ParamValue::Float(f) => f as f64,
                rill_core::traits::ParamValue::Int(i) => i as f64,
                _ => 0.0,
            };
            match vm.heap.arena.alloc(Value::DoubleHash(v)) {
                Ok(r) => PrimResult::Value(r),
                Err(_) => PrimResult::Fault(Fault::Exhausted {
                    what: "value arena capacity",
                }),
            }
        }
        other => {
            let _ = (
                alloc_char::<T, BUF>,
                alloc_integer::<T, BUF>,
                un_char::<T>,
                un_integer::<T>,
                Zero::is_zero(&BigInt::ZERO),
            );
            PrimResult::Fault(Fault::User {
                message: format!("primitive {:?} is not implemented yet", other),
            })
        }
    }
}

/// Resume a primitive after its callback returned.
pub(crate) fn resume_callback<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    prim: &Prim,
    state: &mut CallbackState,
    result: ArenaRef,
) -> PrimResult {
    match state {
        CallbackState::Simple => {
            let _ = (prog, vm, prim, result);
            PrimResult::Fault(Fault::User {
                message: "callback continuation not implemented".into(),
            })
        }
    }
}

/// Call a host FFI function/constructor entry.
pub(crate) fn run_host<T: Transcendental, const BUF: usize>(
    _prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    symbol: &str,
    _args: &[ArenaRef],
) -> PrimResult {
    let _ = vm;
    PrimResult::Fault(Fault::User {
        message: format!("host FFI entry `{symbol}` is not available in this backend yet"),
    })
}
