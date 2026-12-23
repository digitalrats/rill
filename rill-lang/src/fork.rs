//! Materialized child-world actions for `forkIO`.
//!
//! A fork must not keep parent-arena refs alive: the parent region may close
//! before the child action is materialized in its own world. This module copies
//! the reachable value graph (including closures, thunks and captured pure
//! values) into an owned, arena-independent image and rebuilds it in the child
//! world's arena. Opaque handles are copied by payload: STM variables are shared
//! through the `StmStore`, while region-local handles are not valid across a
//! world boundary and fault when used.

use std::collections::HashMap;

use rill_core::math::Transcendental;

use crate::arena::{Arena, ArenaRef, HostOpaque, PrimOp, ThunkState, Value};
use crate::ir::Fault;

fn user(msg: impl Into<String>) -> Fault {
    Fault::User {
        message: msg.into(),
    }
}

/// One materialized stream-table entry. Its arena refs are node indices into
/// the fork image.
pub(crate) enum ForkStream {
    Stdout,
    Stderr,
    Stdin {
        lines: Vec<String>,
        pos: usize,
        pushback: Vec<usize>,
    },
    Input {
        elems: Vec<usize>,
        pos: usize,
        pushback: Vec<usize>,
    },
    Source {
        action: usize,
        eof: bool,
        pushback: Vec<usize>,
    },
    Sink {
        handler: usize,
        closed: bool,
    },
    Closed,
}

impl ForkStream {
    fn root_indices(&self, out: &mut Vec<usize>) {
        match self {
            ForkStream::Stdout | ForkStream::Stderr | ForkStream::Closed => {}
            ForkStream::Stdin { pushback, .. } => out.extend_from_slice(pushback),
            ForkStream::Input {
                elems, pushback, ..
            } => {
                out.extend_from_slice(elems);
                out.extend_from_slice(pushback);
            }
            ForkStream::Source {
                action, pushback, ..
            } => {
                out.push(*action);
                out.extend_from_slice(pushback);
            }
            ForkStream::Sink { handler, .. } => out.push(*handler),
        }
    }

    pub(crate) fn rebuild<T: Transcendental>(
        &self,
        refs: &[ArenaRef],
    ) -> crate::program::StreamHandle {
        use crate::program::StreamHandle as S;
        match self {
            ForkStream::Stdout => S::Stdout,
            ForkStream::Stderr => S::Stderr,
            ForkStream::Closed => S::Closed,
            ForkStream::Stdin {
                lines,
                pos,
                pushback,
            } => S::Stdin {
                lines: lines.clone(),
                pos: *pos,
                pushback: pushback.iter().map(|&i| refs[i]).collect(),
            },
            ForkStream::Input {
                elems,
                pos,
                pushback,
            } => S::Input {
                elems: elems.iter().map(|&i| refs[i]).collect(),
                pos: *pos,
                pushback: pushback.iter().map(|&i| refs[i]).collect(),
            },
            ForkStream::Source {
                action,
                eof,
                pushback,
            } => S::Source {
                action: refs[*action],
                eof: *eof,
                pushback: pushback.iter().map(|&i| refs[i]).collect(),
            },
            ForkStream::Sink { handler, closed } => S::Sink {
                handler: refs[*handler],
                closed: *closed,
            },
        }
    }
}

/// One node in a materialized fork graph. All child references are node
/// indices into the same image, so sharing and thunk-cell cycles survive the
/// copy.
pub(crate) enum ForkNode {
    IntHash(i64),
    DoubleHash(f64),
    CharHash(u32),
    String(String),
    Bytes(Vec<u8>),
    Void,
    Bottom,
    Retry,
    Nil,
    Sum(u32, Vec<usize>),
    Cons(usize, usize),
    Map(Vec<(usize, usize)>),
    Set(Vec<usize>),
    Array {
        bounds: usize,
        elems: Vec<usize>,
    },
    UnboxedTuple1(usize),
    UnboxedTuple2(usize, usize),
    UnboxedTuple3(usize, usize, usize),
    ArrayHash {
        elems: Vec<usize>,
    },
    MutableArrayHash {
        elems: Vec<usize>,
        region: u32,
    },
    Callable {
        fragment: u32,
        env: usize,
        arg: Option<usize>,
        cell: Option<usize>,
    },
    BuiltinCallable {
        op: PrimOp,
        env: usize,
        cell: Option<usize>,
    },
    StgPrim {
        func: u32,
        env: usize,
        arg: Option<usize>,
        cell: Option<usize>,
    },
    ThunkCell(ForkThunk),
    Opaque(u32),
    HostOpaque(HostOpaque),
}

pub(crate) enum ForkThunk {
    Unforced,
    Forcing,
    Forced(usize),
    Bottom,
}

/// A complete materialized fork action plus the child world's stream/console
/// snapshot.
pub(crate) struct ForkJob {
    nodes: Vec<ForkNode>,
    pub(crate) action_root: usize,
    pub(crate) streams: Vec<ForkStream>,
    pub(crate) stdout: Vec<String>,
    pub(crate) stderr: Vec<String>,
    pub(crate) params: rill_core::Params,
    pub(crate) params_dirty: Vec<bool>,
    pub(crate) params_meta: Vec<crate::ir::ParamDef>,
    pub(crate) param_names: HashMap<String, usize>,
}

struct Builder {
    nodes: Vec<ForkNode>,
    memo: HashMap<ArenaRef, usize>,
}

impl Builder {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            memo: HashMap::new(),
        }
    }

    fn visit<T: Transcendental>(
        &mut self,
        arena: &Arena<Value<T>>,
        r: ArenaRef,
    ) -> Result<usize, Fault> {
        if let Some(&idx) = self.memo.get(&r) {
            return Ok(idx);
        }
        let Some(value) = arena.get(r) else {
            return Err(user("forkIO action contains a dangling value"));
        };
        let idx = self.nodes.len();
        // Reserve the index before descending so a cyclic thunk graph resolves
        // back to this node. The placeholder is replaced once children are
        // visited.
        self.nodes.push(ForkNode::Void);
        self.memo.insert(r, idx);
        let node = match value {
            Value::IntHash(i) => ForkNode::IntHash(*i),
            Value::DoubleHash(d) => ForkNode::DoubleHash(*d),
            Value::CharHash(c) => ForkNode::CharHash(*c),
            Value::String(s) => ForkNode::String(s.clone()),
            Value::Bytes(b) => ForkNode::Bytes((**b).clone()),
            Value::Void => ForkNode::Void,
            Value::Bottom => ForkNode::Bottom,
            Value::Retry => ForkNode::Retry,
            Value::Nil => ForkNode::Nil,
            Value::Sum(tag, fields) => {
                let mut out = Vec::with_capacity(fields.len());
                for &f in fields {
                    out.push(self.visit(arena, f)?);
                }
                ForkNode::Sum(*tag, out)
            }
            Value::Cons(h, t) => {
                let h = self.visit(arena, *h)?;
                let t = self.visit(arena, *t)?;
                ForkNode::Cons(h, t)
            }
            Value::Map { pairs } => {
                let mut out = Vec::with_capacity(pairs.len());
                for &(k, v) in pairs {
                    out.push((self.visit(arena, k)?, self.visit(arena, v)?));
                }
                ForkNode::Map(out)
            }
            Value::Set { elems } => {
                let mut out = Vec::with_capacity(elems.len());
                for &e in elems {
                    out.push(self.visit(arena, e)?);
                }
                ForkNode::Set(out)
            }
            Value::Array { bounds, elems } => {
                let bounds = self.visit(arena, *bounds)?;
                let mut out = Vec::with_capacity(elems.len());
                for &e in elems {
                    out.push(self.visit(arena, e)?);
                }
                ForkNode::Array { bounds, elems: out }
            }
            Value::UnboxedTuple1(a) => ForkNode::UnboxedTuple1(self.visit(arena, *a)?),
            Value::UnboxedTuple2(a, b) => {
                ForkNode::UnboxedTuple2(self.visit(arena, *a)?, self.visit(arena, *b)?)
            }
            Value::UnboxedTuple3(a, b, c) => ForkNode::UnboxedTuple3(
                self.visit(arena, *a)?,
                self.visit(arena, *b)?,
                self.visit(arena, *c)?,
            ),
            Value::ArrayHash { elems } => {
                let mut out = Vec::with_capacity(elems.len());
                for &e in elems {
                    out.push(self.visit(arena, e)?);
                }
                ForkNode::ArrayHash { elems: out }
            }
            Value::MutableArrayHash { elems, region } => {
                let mut out = Vec::with_capacity(elems.len());
                for &e in elems {
                    out.push(self.visit(arena, e)?);
                }
                ForkNode::MutableArrayHash {
                    elems: out,
                    region: *region,
                }
            }
            Value::Callable {
                fragment,
                env,
                arg,
                cell,
            } => ForkNode::Callable {
                fragment: *fragment,
                env: self.visit(arena, *env)?,
                arg: match arg {
                    Some(a) => Some(self.visit(arena, *a)?),
                    None => None,
                },
                cell: match cell {
                    Some(c) => Some(self.visit(arena, *c)?),
                    None => None,
                },
            },
            Value::BuiltinCallable { op, env, cell } => ForkNode::BuiltinCallable {
                op: *op,
                env: self.visit(arena, *env)?,
                cell: match cell {
                    Some(c) => Some(self.visit(arena, *c)?),
                    None => None,
                },
            },
            Value::StgPrim {
                func,
                env,
                arg,
                cell,
            } => ForkNode::StgPrim {
                func: *func,
                env: self.visit(arena, *env)?,
                arg: match arg {
                    Some(a) => Some(self.visit(arena, *a)?),
                    None => None,
                },
                cell: match cell {
                    Some(c) => Some(self.visit(arena, *c)?),
                    None => None,
                },
            },
            Value::ThunkCell(state) => ForkNode::ThunkCell(match state {
                ThunkState::Unforced => ForkThunk::Unforced,
                ThunkState::Forcing => ForkThunk::Forcing,
                ThunkState::Forced(r) => ForkThunk::Forced(self.visit(arena, *r)?),
                ThunkState::Bottom => ForkThunk::Bottom,
            }),
            Value::Opaque(id) => ForkNode::Opaque(*id),
            Value::HostOpaque(h) => ForkNode::HostOpaque(h.clone()),
            Value::Buffer(_) => {
                return Err(user("forkIO cannot capture a signal buffer across worlds"))
            }
            Value::Builtin { .. } => {
                return Err(user(
                    "forkIO cannot capture a builtin instance across worlds",
                ))
            }
        };
        self.nodes[idx] = node;
        Ok(idx)
    }
}

impl ForkJob {
    /// Materialize `action` and the parent world's stream/console snapshot.
    pub(crate) fn capture_typed<T: Transcendental, const BUF: usize>(
        vm: &crate::vm::Vm<T, BUF>,
        action: ArenaRef,
    ) -> Result<Self, Fault> {
        let mut b = Builder::new();
        let action_root = b.visit(&vm.heap.arena, action)?;
        let mut streams = Vec::with_capacity(vm.world.streams.len());
        for h in &vm.world.streams {
            use crate::program::StreamHandle as S;
            let mapped = match h {
                S::Stdout => ForkStream::Stdout,
                S::Stderr => ForkStream::Stderr,
                S::Closed => ForkStream::Closed,
                S::Stdin {
                    lines,
                    pos,
                    pushback,
                } => {
                    let mut ps = Vec::with_capacity(pushback.len());
                    for &r in pushback {
                        ps.push(b.visit(&vm.heap.arena, r)?);
                    }
                    ForkStream::Stdin {
                        lines: lines.clone(),
                        pos: *pos,
                        pushback: ps,
                    }
                }
                S::Input {
                    elems,
                    pos,
                    pushback,
                } => {
                    let mut es = Vec::with_capacity(elems.len());
                    for &r in elems {
                        es.push(b.visit(&vm.heap.arena, r)?);
                    }
                    let mut ps = Vec::with_capacity(pushback.len());
                    for &r in pushback {
                        ps.push(b.visit(&vm.heap.arena, r)?);
                    }
                    ForkStream::Input {
                        elems: es,
                        pos: *pos,
                        pushback: ps,
                    }
                }
                S::Source {
                    action,
                    eof,
                    pushback,
                } => {
                    let action = b.visit(&vm.heap.arena, *action)?;
                    let mut ps = Vec::with_capacity(pushback.len());
                    for &r in pushback {
                        ps.push(b.visit(&vm.heap.arena, r)?);
                    }
                    ForkStream::Source {
                        action,
                        eof: *eof,
                        pushback: ps,
                    }
                }
                S::Sink { handler, closed } => ForkStream::Sink {
                    handler: b.visit(&vm.heap.arena, *handler)?,
                    closed: *closed,
                },
            };
            streams.push(mapped);
        }
        Ok(Self {
            nodes: b.nodes,
            action_root,
            streams,
            stdout: vm.world.stdout.clone(),
            stderr: vm.world.stderr.clone(),
            params: vm.world.params.clone(),
            params_dirty: vm.world.params_dirty.clone(),
            params_meta: vm.world.params_meta.clone(),
            param_names: vm.world.param_names.clone(),
        })
    }

    /// Rebuild the image into `arena`, returning one `ArenaRef` per node. Root
    /// nodes (the action and every stream-table ref) own an initial claim; all
    /// other nodes are kept alive by the edges that reference them.
    pub(crate) fn rebuild_into<T: Transcendental>(
        &self,
        arena: &mut Arena<Value<T>>,
    ) -> Result<Vec<ArenaRef>, Fault> {
        let mut refs = Vec::with_capacity(self.nodes.len());
        for _ in 0..self.nodes.len() {
            match arena.alloc(Value::Bottom) {
                Ok(r) => refs.push(r),
                Err(_) => {
                    for r in refs {
                        arena.drop_ref(r);
                    }
                    return Err(Fault::Exhausted {
                        what: "value arena capacity",
                    });
                }
            }
        }
        let mut roots = vec![false; self.nodes.len()];
        roots[self.action_root] = true;
        let mut stream_roots = Vec::new();
        for s in &self.streams {
            s.root_indices(&mut stream_roots);
        }
        for idx in stream_roots {
            roots[idx] = true;
        }
        let copy = |arena: &mut Arena<Value<T>>, idx: usize| -> Result<ArenaRef, Fault> {
            arena
                .copy(refs[idx])
                .map_err(|_| user("fork rebuild could not share a value"))
        };
        for (i, node) in self.nodes.iter().enumerate() {
            let value = match node {
                ForkNode::IntHash(v) => Value::IntHash(*v),
                ForkNode::DoubleHash(v) => Value::DoubleHash(*v),
                ForkNode::CharHash(v) => Value::CharHash(*v),
                ForkNode::String(v) => Value::String(v.clone()),
                ForkNode::Bytes(v) => Value::Bytes(Box::new(v.clone())),
                ForkNode::Void => Value::Void,
                ForkNode::Bottom => Value::Bottom,
                ForkNode::Retry => Value::Retry,
                ForkNode::Nil => Value::Nil,
                ForkNode::Sum(tag, fields) => {
                    let mut out = Vec::with_capacity(fields.len());
                    for &f in fields {
                        out.push(copy(arena, f)?);
                    }
                    Value::Sum(*tag, out)
                }
                ForkNode::Cons(h, t) => Value::Cons(copy(arena, *h)?, copy(arena, *t)?),
                ForkNode::Map(pairs) => {
                    let mut out = Vec::with_capacity(pairs.len());
                    for &(k, v) in pairs {
                        out.push((copy(arena, k)?, copy(arena, v)?));
                    }
                    Value::Map { pairs: out }
                }
                ForkNode::Set(elems) => {
                    let mut out = Vec::with_capacity(elems.len());
                    for &e in elems {
                        out.push(copy(arena, e)?);
                    }
                    Value::Set { elems: out }
                }
                ForkNode::Array { bounds, elems } => {
                    let bounds = copy(arena, *bounds)?;
                    let mut out = Vec::with_capacity(elems.len());
                    for &e in elems {
                        out.push(copy(arena, e)?);
                    }
                    Value::Array { bounds, elems: out }
                }
                ForkNode::UnboxedTuple1(a) => Value::UnboxedTuple1(copy(arena, *a)?),
                ForkNode::UnboxedTuple2(a, b) => {
                    Value::UnboxedTuple2(copy(arena, *a)?, copy(arena, *b)?)
                }
                ForkNode::UnboxedTuple3(a, b, c) => {
                    Value::UnboxedTuple3(copy(arena, *a)?, copy(arena, *b)?, copy(arena, *c)?)
                }
                ForkNode::ArrayHash { elems } => {
                    let mut out = Vec::with_capacity(elems.len());
                    for &e in elems {
                        out.push(copy(arena, e)?);
                    }
                    Value::ArrayHash { elems: out }
                }
                ForkNode::MutableArrayHash { elems, region } => {
                    let mut out = Vec::with_capacity(elems.len());
                    for &e in elems {
                        out.push(copy(arena, e)?);
                    }
                    Value::MutableArrayHash {
                        elems: out,
                        region: *region,
                    }
                }
                ForkNode::Callable {
                    fragment,
                    env,
                    arg,
                    cell,
                } => Value::Callable {
                    fragment: *fragment,
                    env: copy(arena, *env)?,
                    arg: match arg {
                        Some(a) => Some(copy(arena, *a)?),
                        None => None,
                    },
                    cell: match cell {
                        Some(c) => Some(copy(arena, *c)?),
                        None => None,
                    },
                },
                ForkNode::BuiltinCallable { op, env, cell } => Value::BuiltinCallable {
                    op: *op,
                    env: copy(arena, *env)?,
                    cell: match cell {
                        Some(c) => Some(copy(arena, *c)?),
                        None => None,
                    },
                },
                ForkNode::StgPrim {
                    func,
                    env,
                    arg,
                    cell,
                } => Value::StgPrim {
                    func: *func,
                    env: copy(arena, *env)?,
                    arg: match arg {
                        Some(a) => Some(copy(arena, *a)?),
                        None => None,
                    },
                    cell: match cell {
                        Some(c) => Some(copy(arena, *c)?),
                        None => None,
                    },
                },
                ForkNode::ThunkCell(state) => Value::ThunkCell(match state {
                    ForkThunk::Unforced => ThunkState::Unforced,
                    ForkThunk::Forcing => ThunkState::Forcing,
                    ForkThunk::Forced(r) => ThunkState::Forced(copy(arena, *r)?),
                    ForkThunk::Bottom => ThunkState::Bottom,
                }),
                ForkNode::Opaque(id) => Value::Opaque(*id),
                ForkNode::HostOpaque(h) => Value::HostOpaque(h.clone()),
            };
            arena
                .mutate_slot(refs[i], |slot| *slot = value)
                .map_err(|_| user("fork rebuild lost an arena slot"))?;
        }
        // Every node starts with an initial claim. Keep it only on roots; for
        // the others the incoming edges created above are their ownership.
        for (i, r) in refs.iter().enumerate() {
            if !roots[i] {
                arena.drop_ref(*r);
            }
        }
        Ok(refs)
    }
}
