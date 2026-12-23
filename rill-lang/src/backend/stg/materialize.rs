//! Materialized values: an owned, arena-independent copy of a language value.
//!
//! `MaterializedValue<T>` is what `run_io` returns for a program's payload and
//! what `TestRunner::materialize(any_ref)` produces for an arbitrary live arena
//! ref. It keeps no `ArenaRef`: every child is a recursive owned value, and
//! `Buffer` holds an owned copy of the samples.

use rill_core::math::Transcendental;

use crate::arena::{ArenaRef, Value};

/// An owned, arena-independent value (the result boundary form).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MaterializedValue<T: Transcendental> {
    /// `Int#` payload.
    IntHash(i64),
    /// `Double#` payload.
    DoubleHash(f64),
    /// `Char#` payload.
    CharHash(u32),
    /// `ByteArray#` payload.
    Bytes(Vec<u8>),
    /// Constructor tag plus materialized fields.
    Sum(u32, Vec<MaterializedValue<T>>),
    /// Lazy cons cell (head, tail).
    Cons(Box<MaterializedValue<T>>, Box<MaterializedValue<T>>),
    /// The empty list.
    Nil,
    /// First-class map pairs.
    Map(Vec<(MaterializedValue<T>, MaterializedValue<T>)>),
    /// First-class set elements.
    Set(Vec<MaterializedValue<T>>),
    /// Immutable array: materialized bounds and flat elements.
    Array {
        /// Stored bounds.
        bounds: Box<MaterializedValue<T>>,
        /// Flat elements.
        elems: Vec<MaterializedValue<T>>,
    },
    /// An unboxed tuple `(# a, b, c #)` (compiler-side result shape).
    UnboxedTuple(Vec<MaterializedValue<T>>),
    /// An `Array# e` element store: flat elements.
    ArrayHash(Vec<MaterializedValue<T>>),
    /// A `MutableArray# s e` element store: flat elements.
    MutableArrayHash(Vec<MaterializedValue<T>>),
    /// A copy of a whole-buffer value's samples.
    Buffer(Vec<T>),
    /// An opaque handle payload.
    Opaque(u32),
    /// Divergent computation (bottom).
    Bottom,
    /// A nullary unit-like value sentinel is not needed: `()` is `Sum(0, [])`.
    /// The empty/void sentinel a register may carry before assignment.
    Void,
    /// A state/reference/event signaling RETRY (should not escape `run_io`).
    Retry,
}

impl<T: Transcendental> MaterializedValue<T> {
    /// The `Int#` payload if this is one.
    pub(crate) fn as_int_hash(&self) -> Option<i64> {
        match self {
            MaterializedValue::IntHash(i) => Some(*i),
            _ => None,
        }
    }
}

/// A materialized view used by tests to read a number through one constructor.
pub(crate) fn int_payload<T: Transcendental>(v: &MaterializedValue<T>) -> Option<i64> {
    match v {
        MaterializedValue::IntHash(i) => Some(*i),
        MaterializedValue::Sum(_, fields) => fields.first().and_then(int_payload),
        MaterializedValue::DoubleHash(_) => None,
        _ => None,
    }
}

/// The `Double#` payload of a lifted `Double` (through `D#`).
pub(crate) fn double_payload<T: Transcendental>(v: &MaterializedValue<T>) -> Option<f64> {
    match v {
        MaterializedValue::DoubleHash(f) => Some(*f),
        MaterializedValue::Sum(_, fields) => fields.first().and_then(double_payload),
        _ => None,
    }
}

/// Decode a materialized `Integer` sum (`IS`/`IP`/`IN`) into a `BigInt`.
pub(crate) fn integer_bigint<T: Transcendental>(
    v: &MaterializedValue<T>,
) -> Option<num_bigint::BigInt> {
    match v {
        MaterializedValue::Sum(tag, fields) => {
            let head = fields.first()?;
            match (tag, head) {
                (0, MaterializedValue::IntHash(i)) => Some(num_bigint::BigInt::from(*i)),
                (1, MaterializedValue::Bytes(b)) => {
                    Some(num_bigint::BigInt::from_bytes_be(num_bigint::Sign::Plus, b))
                }
                (2, MaterializedValue::Bytes(b)) => Some(num_bigint::BigInt::from_bytes_be(
                    num_bigint::Sign::Minus,
                    b,
                )),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The host text of a materialized `[Char]` cons chain.
pub(crate) fn materialized_text<T: Transcendental>(v: &MaterializedValue<T>) -> Option<String> {
    match v {
        MaterializedValue::Nil => Some(String::new()),
        MaterializedValue::Cons(head, tail) => {
            let cp = match head.as_ref() {
                MaterializedValue::Sum(0, fields) if !fields.is_empty() => {
                    fields.first().and_then(int_payload)
                }
                _ => None,
            }?;
            let mut out = String::new();
            out.push(char::from_u32(cp as u32).unwrap_or(char::REPLACEMENT_CHARACTER));
            out.push_str(&materialized_text(tail.as_ref())?);
            Some(out)
        }
        _ => None,
    }
}

/// Materialize a live arena ref into an owned value, forcing it to WHNF first
/// through the machine's ordinary forcing entry.
pub(crate) fn materialize<T: Transcendental, const BUF: usize>(
    prog: &crate::backend::stg::ir::CoreProgram,
    vm: &mut crate::vm::Vm<T, BUF>,
    r: ArenaRef,
) -> Result<MaterializedValue<T>, crate::ir::Fault> {
    let head = crate::backend::stg::machine::force_for_materialize(prog, vm, r)?;
    let out = materialize_ref(prog, vm, head)?;
    if head != r {
        vm.heap.arena.drop_ref(head);
    }
    Ok(out)
}

/// Materialize a live arena ref into an owned value, forcing every visited
/// node (including lazy cons tails) to WHNF through the machine.
pub(crate) fn materialize_ref<T: Transcendental, const BUF: usize>(
    prog: &crate::backend::stg::ir::CoreProgram,
    vm: &mut crate::vm::Vm<T, BUF>,
    r: ArenaRef,
) -> Result<MaterializedValue<T>, crate::ir::Fault> {
    use crate::ir::Fault;
    // An explicit work stack avoids native-stack recursion on long lists and
    // arrays: each task is a node to visit or a parent to assemble after its
    // children have been converted into their slots.
    enum Task {
        Visit {
            r: ArenaRef,
            slot: usize,
        },
        BuildSum {
            slot: usize,
            tag: u32,
            children: Vec<usize>,
        },
        BuildCons {
            slot: usize,
            head_slot: usize,
            tail_slot: usize,
        },
        BuildArray {
            slot: usize,
            bounds_slot: usize,
            children: Vec<usize>,
        },
        BuildMap {
            slot: usize,
            children: Vec<usize>,
        },
        BuildSet {
            slot: usize,
            children: Vec<usize>,
        },
        BuildUnboxedTuple {
            slot: usize,
            children: Vec<usize>,
        },
        BuildArrayHash {
            slot: usize,
            mutable: bool,
            children: Vec<usize>,
        },
    }
    let mut slots: Vec<Option<MaterializedValue<T>>> = Vec::new();
    let alloc_slot = |slots: &mut Vec<Option<MaterializedValue<T>>>| -> usize {
        slots.push(None);
        slots.len() - 1
    };
    let root_slot = alloc_slot(&mut slots);
    let mut extra_drops: Vec<ArenaRef> = Vec::new();
    let mut tasks: Vec<Task> = vec![Task::Visit { r, slot: root_slot }];
    while let Some(task) = tasks.pop() {
        match task {
            Task::Visit { r, slot } => {
                // Force the node to WHNF: a lazy cons tail (or suspended
                // field) is a thunk whose body builds the next constructor.
                let head = crate::backend::stg::machine::force_for_materialize(prog, vm, r)?;
                let v = vm.heap.arena.get(head).cloned();
                if head != r {
                    // The forced head is owned by the thunk memo cell as well
                    // as this claim; release our claim when the visit ends.
                    extra_drops.push(head);
                }
                match v {
                    Some(Value::IntHash(i)) => {
                        slots[slot] = Some(MaterializedValue::IntHash(i));
                    }
                    Some(Value::DoubleHash(f)) => {
                        slots[slot] = Some(MaterializedValue::DoubleHash(f));
                    }
                    Some(Value::CharHash(c)) => {
                        slots[slot] = Some(MaterializedValue::CharHash(c));
                    }
                    Some(Value::Bytes(b)) => {
                        slots[slot] = Some(MaterializedValue::Bytes((*b).clone()));
                    }
                    Some(Value::Sum(tag, fields)) => {
                        if fields.is_empty() {
                            slots[slot] = Some(MaterializedValue::Sum(tag, Vec::new()));
                        } else {
                            let mut children = Vec::with_capacity(fields.len());
                            for _ in 0..fields.len() {
                                children.push(alloc_slot(&mut slots));
                            }
                            tasks.push(Task::BuildSum {
                                slot,
                                tag,
                                children: children.clone(),
                            });
                            for (child_slot, &fr) in children.iter().zip(fields.iter()).rev() {
                                tasks.push(Task::Visit {
                                    r: fr,
                                    slot: *child_slot,
                                });
                            }
                        }
                    }
                    Some(Value::Nil) => {
                        slots[slot] = Some(MaterializedValue::Nil);
                    }
                    Some(Value::Cons(h, t)) => {
                        let head_slot = alloc_slot(&mut slots);
                        let tail_slot = alloc_slot(&mut slots);
                        tasks.push(Task::BuildCons {
                            slot,
                            head_slot,
                            tail_slot,
                        });
                        tasks.push(Task::Visit {
                            r: t,
                            slot: tail_slot,
                        });
                        tasks.push(Task::Visit {
                            r: h,
                            slot: head_slot,
                        });
                    }
                    Some(Value::Array { bounds, elems }) => {
                        let bounds_slot = alloc_slot(&mut slots);
                        let mut children = Vec::with_capacity(elems.len());
                        for _ in 0..elems.len() {
                            children.push(alloc_slot(&mut slots));
                        }
                        tasks.push(Task::BuildArray {
                            slot,
                            bounds_slot,
                            children: children.clone(),
                        });
                        for (child_slot, &er) in children.iter().zip(elems.iter()).rev() {
                            tasks.push(Task::Visit {
                                r: er,
                                slot: *child_slot,
                            });
                        }
                        tasks.push(Task::Visit {
                            r: bounds,
                            slot: bounds_slot,
                        });
                    }
                    Some(Value::Map { pairs }) => {
                        let mut children = Vec::with_capacity(pairs.len() * 2);
                        for _ in 0..pairs.len() * 2 {
                            children.push(alloc_slot(&mut slots));
                        }
                        tasks.push(Task::BuildMap {
                            slot,
                            children: children.clone(),
                        });
                        for (i, &(k, val)) in pairs.iter().enumerate().rev() {
                            let ks = children[i * 2];
                            let vs = children[i * 2 + 1];
                            tasks.push(Task::Visit { r: val, slot: vs });
                            tasks.push(Task::Visit { r: k, slot: ks });
                        }
                    }
                    Some(Value::Set { elems }) => {
                        let mut children = Vec::with_capacity(elems.len());
                        for _ in 0..elems.len() {
                            children.push(alloc_slot(&mut slots));
                        }
                        tasks.push(Task::BuildSet {
                            slot,
                            children: children.clone(),
                        });
                        for (child_slot, &er) in children.iter().zip(elems.iter()).rev() {
                            tasks.push(Task::Visit {
                                r: er,
                                slot: *child_slot,
                            });
                        }
                    }
                    Some(Value::Buffer(handle)) => {
                        let mut samples = vec![T::ZERO; handle.len()];
                        handle.with_data(|d| samples.copy_from_slice(&d[..handle.len()]));
                        slots[slot] = Some(MaterializedValue::Buffer(samples));
                    }
                    Some(Value::Opaque(id)) => {
                        slots[slot] = Some(MaterializedValue::Opaque(id));
                    }
                    Some(Value::HostOpaque(_)) => {
                        return Err(Fault::NotMaterializable {
                            what: "host opaque",
                        });
                    }
                    Some(Value::Bottom) => {
                        slots[slot] = Some(MaterializedValue::Bottom);
                    }
                    Some(Value::Void) => {
                        slots[slot] = Some(MaterializedValue::Void);
                    }
                    Some(Value::Retry) => {
                        slots[slot] = Some(MaterializedValue::Retry);
                    }
                    Some(Value::UnboxedTuple1(a)) => {
                        let a_slot = alloc_slot(&mut slots);
                        tasks.push(Task::BuildUnboxedTuple {
                            slot,
                            children: vec![a_slot],
                        });
                        tasks.push(Task::Visit { r: a, slot: a_slot });
                    }
                    Some(Value::UnboxedTuple2(a, b)) => {
                        let a_slot = alloc_slot(&mut slots);
                        let b_slot = alloc_slot(&mut slots);
                        tasks.push(Task::BuildUnboxedTuple {
                            slot,
                            children: vec![a_slot, b_slot],
                        });
                        tasks.push(Task::Visit { r: b, slot: b_slot });
                        tasks.push(Task::Visit { r: a, slot: a_slot });
                    }
                    Some(Value::UnboxedTuple3(a, b, c)) => {
                        let a_slot = alloc_slot(&mut slots);
                        let b_slot = alloc_slot(&mut slots);
                        let c_slot = alloc_slot(&mut slots);
                        tasks.push(Task::BuildUnboxedTuple {
                            slot,
                            children: vec![a_slot, b_slot, c_slot],
                        });
                        tasks.push(Task::Visit { r: c, slot: c_slot });
                        tasks.push(Task::Visit { r: b, slot: b_slot });
                        tasks.push(Task::Visit { r: a, slot: a_slot });
                    }
                    Some(Value::ArrayHash { elems }) => {
                        let mut children = Vec::with_capacity(elems.len());
                        for _ in 0..elems.len() {
                            children.push(alloc_slot(&mut slots));
                        }
                        tasks.push(Task::BuildArrayHash {
                            slot,
                            mutable: false,
                            children: children.clone(),
                        });
                        for (child_slot, &er) in children.iter().zip(elems.iter()).rev() {
                            tasks.push(Task::Visit {
                                r: er,
                                slot: *child_slot,
                            });
                        }
                    }
                    Some(Value::MutableArrayHash { elems, .. }) => {
                        let mut children = Vec::with_capacity(elems.len());
                        for _ in 0..elems.len() {
                            children.push(alloc_slot(&mut slots));
                        }
                        tasks.push(Task::BuildArrayHash {
                            slot,
                            mutable: true,
                            children: children.clone(),
                        });
                        for (child_slot, &er) in children.iter().zip(elems.iter()).rev() {
                            tasks.push(Task::Visit {
                                r: er,
                                slot: *child_slot,
                            });
                        }
                    }
                    Some(Value::ThunkCell(_)) => {
                        return Err(Fault::NotMaterializable { what: "thunk cell" });
                    }
                    Some(Value::Callable { .. }) => {
                        return Err(Fault::NotMaterializable { what: "callable" });
                    }
                    Some(Value::BuiltinCallable { .. }) => {
                        return Err(Fault::NotMaterializable {
                            what: "builtin callable",
                        });
                    }
                    Some(Value::Builtin { .. }) => {
                        return Err(Fault::NotMaterializable { what: "builtin" });
                    }
                    Some(Value::StgPrim { .. }) => {
                        return Err(Fault::NotMaterializable {
                            what: "stg primitive",
                        });
                    }
                    Some(Value::String(_)) => {
                        return Err(Fault::NotMaterializable {
                            what: "unlifted string",
                        });
                    }
                    None => {
                        return Err(Fault::NotMaterializable {
                            what: "dangling arena ref",
                        });
                    }
                }
            }
            Task::BuildSum {
                slot,
                tag,
                children,
            } => {
                let fields = children
                    .into_iter()
                    .map(|c| slots[c].take().expect("child materialized"))
                    .collect();
                slots[slot] = Some(MaterializedValue::Sum(tag, fields));
            }
            Task::BuildCons {
                slot,
                head_slot,
                tail_slot,
            } => {
                let h = slots[head_slot].take().expect("head materialized");
                let t = slots[tail_slot].take().expect("tail materialized");
                slots[slot] = Some(MaterializedValue::Cons(Box::new(h), Box::new(t)));
            }
            Task::BuildArray {
                slot,
                bounds_slot,
                children,
            } => {
                let bounds = slots[bounds_slot].take().expect("bounds materialized");
                let elems = children
                    .into_iter()
                    .map(|c| slots[c].take().expect("element materialized"))
                    .collect();
                slots[slot] = Some(MaterializedValue::Array {
                    bounds: Box::new(bounds),
                    elems,
                });
            }
            Task::BuildMap { slot, children } => {
                let mut pairs = Vec::with_capacity(children.len() / 2);
                let mut it = children.into_iter();
                while let (Some(ks), Some(vs)) = (it.next(), it.next()) {
                    let k = slots[ks].take().expect("key materialized");
                    let v = slots[vs].take().expect("value materialized");
                    pairs.push((k, v));
                }
                slots[slot] = Some(MaterializedValue::Map(pairs));
            }
            Task::BuildSet { slot, children } => {
                let elems = children
                    .into_iter()
                    .map(|c| slots[c].take().expect("element materialized"))
                    .collect();
                slots[slot] = Some(MaterializedValue::Set(elems));
            }
            Task::BuildUnboxedTuple { slot, children } => {
                let fields = children
                    .into_iter()
                    .map(|c| slots[c].take().expect("component materialized"))
                    .collect();
                slots[slot] = Some(MaterializedValue::UnboxedTuple(fields));
            }
            Task::BuildArrayHash {
                slot,
                mutable,
                children,
            } => {
                let elems = children
                    .into_iter()
                    .map(|c| slots[c].take().expect("element materialized"))
                    .collect();
                slots[slot] = Some(if mutable {
                    MaterializedValue::MutableArrayHash(elems)
                } else {
                    MaterializedValue::ArrayHash(elems)
                });
            }
        }
    }
    for r in extra_drops {
        vm.heap.arena.drop_ref(r);
    }
    Ok(slots[root_slot].take().expect("root materialized"))
}
