//! Explicit-frame trampoline machine for the STG core IR.
//!
//! One explicit continuation stack (`Machine::frames`) drives every
//! transition: statements, thunk forcing, function application, case dispatch,
//! projection, and primitive callbacks. No helper calls the machine
//! recursively, so deep folds and callback chains run in constant native stack.
//!
//! `State#`/`World` tokens are ordinary arena values here. `main :: IO t` is an
//! ordinary value and applying it to the world is an ordinary call.

use rill_core::math::Transcendental;

use crate::arena::{ArenaRef, ThunkState, Value};
use crate::backend::stg::ir::{
    CoreBlock, CoreBody, CoreFragment, CoreProgram, FuncId, FuncKind, StgOp, StgStmt,
};
use crate::backend::stg::prim;
use crate::backend::stg::runtime::{self, PrimResult};
use crate::ir::{Alt, Atom, Fault, Term};
use crate::vm::Vm;

/// Where execution resumes inside a block graph after a nested machine
/// transition completes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResumePoint {
    /// The fragment being executed.
    pub(crate) fragment: FragmentRef,
    /// Index of the next statement inside the current block.
    pub(crate) next_stmt: usize,
    /// Register base of the fragment frame.
    pub(crate) base: usize,
    /// The current block index.
    pub(crate) block: usize,
    /// Historical held slot (unused by the current driver).
    pub(crate) held: Option<ArenaRef>,
}

/// A reference to the block graph being executed.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FragmentRef {
    /// A top-level declaration body.
    Decl(usize),
    /// A fragment in `CoreProgram::fragments`.
    Fragment(usize),
}

/// How a callee frame must be unwound when it returns.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Unwind {
    /// Register watermark to restore.
    pub(crate) value_regs_top: usize,
    /// Capture-cell stack length to restore.
    pub(crate) frag_cells_len: usize,
    /// Base of the capture cells that were installed for the callee.
    pub(crate) frag_cells_base: usize,
}

/// One explicit continuation of a running computation.
pub(crate) enum Cont {
    /// Bind a result into a caller register and resume the caller block.
    Bind {
        /// Destination register relative to `base`.
        dst: Option<usize>,
        /// Caller frame base.
        base: usize,
        /// Where the caller resumes.
        resume: ResumePoint,
    },
    /// Dispatch a case on a forced scrutinee.
    Case {
        /// Alternatives to dispatch.
        alts: Vec<Alt>,
        /// Caller frame base.
        base: usize,
        /// Where to resume after dispatch.
        resume: ResumePoint,
    },
    /// Project one field from a forced constructor.
    Project {
        /// Field index.
        field: u32,
        /// Destination register.
        dst: Option<usize>,
        /// Caller frame base.
        base: usize,
        /// Where the caller resumes.
        resume: ResumePoint,
    },
    /// Apply an already-forced callee to an argument.
    ApplyForced {
        /// The argument claim.
        arg: Option<ArenaRef>,
        /// Where the application result goes.
        inner: Box<Cont>,
    },
    /// Force a value to WHNF and re-enter this continuation.
    Force {
        /// Where the WHNF value goes.
        inner: Box<Cont>,
    },
    /// Demand forcing for a pending call.
    Demand {
        /// The pending call specification.
        spec: PendingSpec,
        /// The argument values (owned claims).
        vals: Vec<ArenaRef>,
        /// The index of the argument currently being forced.
        i: usize,
        /// Where the completed call result goes.
        inner: Box<Cont>,
    },
    /// Return the delivered value from the current (builtin) frame.
    Exit,
    /// Top-level result continuation.
    Root,
}

/// The pending operation whose arguments are being demanded.
pub(crate) enum PendingSpec {
    /// Call a function-table entry.
    Call(FuncId),
    /// Run a builtin symbol with an already-collected argument vector.
    Builtin(String),
}

impl Cont {
    /// Release any arena claims owned by this continuation (fault cleanup).
    fn release<T: Transcendental, const BUF: usize>(self, vm: &mut Vm<T, BUF>) {
        match self {
            Cont::Bind { .. }
            | Cont::Case { .. }
            | Cont::Project { .. }
            | Cont::Exit
            | Cont::Root => {}
            Cont::ApplyForced { arg, inner } => {
                if let Some(a) = arg {
                    vm.heap.arena.drop_ref(a);
                }
                inner.release(vm);
            }
            Cont::Force { inner } => inner.release(vm),
            Cont::Demand { vals, inner, .. } => {
                for v in vals {
                    vm.heap.arena.drop_ref(v);
                }
                inner.release(vm);
            }
        }
    }
}

/// One explicit machine frame.
pub(crate) enum Frame {
    /// Deliver a callee result to a continuation after unwinding the callee.
    Return {
        /// The continuation to deliver into.
        cont: Cont,
        /// Cleanup for the callee frame.
        unwind: Unwind,
    },
    /// Memoize the current result into a thunk cell and pass a copy on.
    Update {
        /// The thunk memo cell.
        cell: ArenaRef,
    },
    /// Release an arena claim when reached and pass the value through.
    DropRef(ArenaRef),
}

impl Frame {
    /// Release any arena claims owned by this frame (fault cleanup).
    fn release<T: Transcendental, const BUF: usize>(self, vm: &mut Vm<T, BUF>) {
        match self {
            Frame::Return { cont, .. } => cont.release(vm),
            Frame::Update { .. } => {}
            Frame::DropRef(r) => vm.heap.arena.drop_ref(r),
        }
    }
}

/// The result of one machine transition.
enum Step {
    /// Continue the loop.
    Continue,
    /// The whole computation finished with this value.
    Done(ArenaRef),
    /// Unwind with a fault.
    Fault(Fault),
}

fn fragment_ref_of(prog: &CoreProgram, r: FragmentRef) -> Option<&CoreFragment> {
    match r {
        FragmentRef::Decl(i) => prog.decls.get(i)?.fragment.as_ref(),
        FragmentRef::Fragment(i) => prog.fragments.get(i),
    }
}

fn block_of<'a>(prog: &'a CoreProgram, r: FragmentRef, block: usize) -> Option<&'a CoreBlock> {
    fragment_ref_of(prog, r)?.blocks_ref().get(block)
}

/// Allocate an owned value, releasing its children if the arena is full.
fn alloc_value<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: Value<T>,
) -> Result<ArenaRef, Fault> {
    match vm.heap.arena.alloc(v) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            prim::drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Read a value register (absolute index).
fn get_reg<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>, slot: usize) -> Option<ArenaRef> {
    vm.machine.value_regs.get(slot).copied().flatten()
}

/// Take a value register's claim (absolute index).
fn take_reg<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    slot: usize,
) -> Option<ArenaRef> {
    vm.machine.value_regs.get_mut(slot).and_then(|s| s.take())
}

/// Store a value register (absolute index), dropping the old claim.
fn set_reg<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    slot: usize,
    value: Option<ArenaRef>,
) {
    if slot < vm.machine.value_regs.len() {
        if let Some(old) = vm.machine.value_regs[slot].take() {
            vm.heap.arena.drop_ref(old);
        }
        vm.machine.value_regs[slot] = value;
    } else if let Some(v) = value {
        vm.heap.arena.drop_ref(v);
    }
}

/// Clear a register, dropping its claim.
fn clear_reg<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, slot: usize) {
    if let Some(r) = take_reg(vm, slot) {
        vm.heap.arena.drop_ref(r);
    }
}

/// Ensure the value-register store has room for a frame at `base` of `width`
/// registers. Lazy programs grow the scratch; strict programs report a clean
/// exhaustion fault.
fn reserve_regs<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    base: usize,
    width: usize,
) -> Result<(), Fault> {
    let top = base + width;
    if top > vm.machine.value_regs.len() {
        if prog.suspends_calls {
            let new_len = top.max(vm.machine.value_regs.len().saturating_mul(2).max(64));
            vm.machine.value_regs.resize(new_len, None);
        } else {
            return Err(Fault::Exhausted {
                what: "call scratch (max_call_regs)",
            });
        }
    }
    Ok(())
}

/// Allocate a fresh value slot (a cell) holding `Void`.
fn alloc_cell<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>) -> Result<ArenaRef, Fault> {
    alloc_value(vm, Value::Void)
}

/// Allocate a fresh thunk cell.
fn alloc_thunk_cell<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
) -> Result<ArenaRef, Fault> {
    alloc_value(vm, Value::ThunkCell(ThunkState::Unforced))
}

/// The constructor tag of a WHNF value for `Case` dispatch.
fn value_tag<T: Transcendental>(v: &Value<T>) -> Option<u32> {
    match v {
        Value::Sum(tag, _) => Some(*tag),
        Value::Nil => Some(0),
        Value::Cons(_, _) => Some(1),
        _ => None,
    }
}

/// The result of inspecting a value's forcing state.
enum ForceOutcome {
    Whnf(ArenaRef),
    EnterThunk {
        fragment: u32,
        env: ArenaRef,
        arg: Option<ArenaRef>,
        cell: ArenaRef,
    },
    Bottom,
}

/// Mark a thunk cell as `Forcing` (black hole) at the point where the machine
/// actually enters its body. Classification itself is pure: callers that only
/// inspect a value must never burn the thunk's `Unforced` state.
fn mark_forcing<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, cell: ArenaRef) {
    let _ = vm.heap.arena.mutate_slot(cell, |v| {
        if let Value::ThunkCell(st) = v {
            *st = ThunkState::Forcing;
        }
    });
}

fn classify_force<T: Transcendental, const BUF: usize>(
    vm: &Vm<T, BUF>,
    r: ArenaRef,
) -> ForceOutcome {
    let mut cur = r;
    let mut seen: Vec<ArenaRef> = Vec::new();
    loop {
        let Some(v) = vm.heap.arena.get(cur).cloned() else {
            return ForceOutcome::Whnf(cur);
        };
        match v {
            Value::Callable {
                fragment,
                env,
                arg,
                cell: Some(cell),
            } => {
                let state = vm.heap.arena.get(cell).cloned();
                match state {
                    Some(Value::ThunkCell(ThunkState::Forced(res))) => {
                        if seen.contains(&cell) {
                            return ForceOutcome::Bottom;
                        }
                        seen.push(cell);
                        cur = res;
                        continue;
                    }
                    Some(Value::ThunkCell(ThunkState::Bottom)) => {
                        return ForceOutcome::Bottom;
                    }
                    Some(Value::ThunkCell(ThunkState::Unforced)) => {
                        return ForceOutcome::EnterThunk {
                            fragment,
                            env,
                            arg,
                            cell,
                        };
                    }
                    Some(Value::ThunkCell(ThunkState::Forcing)) => {
                        return ForceOutcome::Bottom;
                    }
                    _ => return ForceOutcome::Whnf(cur),
                }
            }
            Value::StgPrim {
                cell: Some(cell), ..
            } => {
                let state = vm.heap.arena.get(cell).cloned();
                match state {
                    Some(Value::ThunkCell(ThunkState::Forced(res))) => {
                        if seen.contains(&cell) {
                            return ForceOutcome::Bottom;
                        }
                        seen.push(cell);
                        cur = res;
                        continue;
                    }
                    Some(Value::ThunkCell(ThunkState::Bottom)) => {
                        return ForceOutcome::Bottom;
                    }
                    Some(Value::ThunkCell(ThunkState::Unforced)) => {
                        if let Value::StgPrim { func, env, arg, .. } =
                            vm.heap.arena.get(cur).cloned().unwrap_or(Value::Nil)
                        {
                            return ForceOutcome::EnterThunk {
                                fragment: u32::MAX - func,
                                env,
                                arg,
                                cell,
                            };
                        }
                        return ForceOutcome::Whnf(cur);
                    }
                    Some(Value::ThunkCell(ThunkState::Forcing)) => {
                        return ForceOutcome::Bottom;
                    }
                    _ => return ForceOutcome::Whnf(cur),
                }
            }
            Value::ThunkCell(ThunkState::Forced(res)) => {
                cur = res;
                continue;
            }
            Value::ThunkCell(ThunkState::Bottom) | Value::ThunkCell(ThunkState::Forcing) => {
                return ForceOutcome::Bottom;
            }
            _ => return ForceOutcome::Whnf(cur),
        }
    }
}

/// Allocate a `Value::Bottom` slot.
fn alloc_bottom<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
) -> Result<ArenaRef, Fault> {
    alloc_value(vm, Value::Bottom)
}

/// The machine driver. The top-level entry runs until the frame stack empties.
struct Driver<'a, T: Transcendental, const BUF: usize> {
    prog: &'a CoreProgram,
    vm: &'a mut Vm<T, BUF>,
    /// Current block graph.
    frag: FragmentRef,
    /// Current block index.
    block: usize,
    /// Current statement index.
    stmt: usize,
    /// Current register base.
    base: usize,
    /// The absolute register last written by a statement in the current
    /// fragment: the body result is the value of this register at `Halt`.
    last_dst: Option<usize>,
}

impl<'a, T: Transcendental, const BUF: usize> Driver<'a, T, BUF> {
    fn new(
        prog: &'a CoreProgram,
        vm: &'a mut Vm<T, BUF>,
        frag: FragmentRef,
        base: usize,
        _seed: Option<ArenaRef>,
    ) -> Self {
        let entry = fragment_ref_of(prog, frag).map(|f| f.entry()).unwrap_or(0);
        Self {
            prog,
            vm,
            frag,
            block: entry,
            stmt: 0,
            base,
            last_dst: None,
        }
    }

    fn resume_point(&self) -> ResumePoint {
        ResumePoint {
            fragment: self.frag,
            next_stmt: self.stmt,
            base: self.base,
            block: self.block,
            held: None,
        }
    }

    fn restore_resume(&mut self, r: ResumePoint) {
        self.frag = r.fragment;
        self.block = r.block;
        self.stmt = r.next_stmt;
        self.base = r.base;
    }

    fn snapshot_unwind(&self) -> Unwind {
        Unwind {
            value_regs_top: self.vm.machine.value_regs_top,
            frag_cells_len: self.vm.machine.frag_cells.len(),
            frag_cells_base: self.vm.machine.frag_cells_base,
        }
    }

    fn apply_unwind(&mut self, u: Unwind) {
        let top = self
            .vm
            .machine
            .value_regs_top
            .min(self.vm.machine.value_regs.len());
        let lo = u.value_regs_top.min(top);
        for i in lo..top {
            if let Some(r) = self.vm.machine.value_regs[i].take() {
                self.vm.heap.arena.drop_ref(r);
            }
        }
        self.vm.machine.value_regs_top = u.value_regs_top;
        let cl = u.frag_cells_len.min(self.vm.machine.frag_cells.len());
        for c in self.vm.machine.frag_cells.drain(cl..) {
            if let Some(c) = c {
                self.vm.heap.arena.drop_ref(c);
            }
        }
        self.vm.machine.frag_cells_base = u.frag_cells_base;
    }

    /// Evaluate an atom into a fresh owned ref.
    fn eval_atom(&mut self, a: &Atom) -> Result<Option<ArenaRef>, Fault> {
        match a {
            Atom::Reg(r) => match get_reg(self.vm, r + self.base) {
                Some(x) => Ok(Some(prim::copy_owned(self.vm, x)?)),
                None => Ok(None),
            },
            Atom::Lit(lit) => Ok(Some(prim::alloc_literal(self.vm, lit)?)),
        }
    }

    /// Enter a fragment body at a fresh register base.
    fn enter_callee(
        &mut self,
        target: FragmentRef,
        env: ArenaRef,
        arg: Option<ArenaRef>,
    ) -> Result<(), Fault> {
        let Some(callee) = fragment_ref_of(self.prog, target).cloned() else {
            return Err(Fault::User {
                message: "missing fragment body".into(),
            });
        };
        let base = self.vm.machine.value_regs_top;
        let width = callee.num_value_regs.max(1);
        reserve_regs(self.prog, self.vm, base, width)?;
        // Clear any stale slots in the new frame range.
        for slot in self.vm.machine.value_regs.iter_mut().skip(base).take(width) {
            *slot = None;
        }
        // Bind capture cells (fresh claims).
        let cell_base = self.vm.machine.frag_cells.len();
        let fields: Vec<ArenaRef> = match self.vm.heap.arena.get(env) {
            Some(Value::Sum(0, fs)) => fs.clone(),
            _ => Vec::new(),
        };
        for f in fields {
            match self.vm.heap.arena.copy(f) {
                Ok(c) => self.vm.machine.frag_cells.push(Some(c)),
                Err(_) => {
                    // Roll back any cells already pushed.
                    for c in self.vm.machine.frag_cells.drain(cell_base..).flatten() {
                        self.vm.heap.arena.drop_ref(c);
                    }
                    return Err(Fault::Exhausted {
                        what: "value arena capacity",
                    });
                }
            }
        }
        self.vm.machine.frag_cells_base = cell_base;
        self.vm.machine.value_regs_top = base + width;
        if let Some(a) = arg {
            match self.vm.heap.arena.copy(a) {
                Ok(c) => self.vm.machine.value_regs[base] = Some(c),
                Err(_) => {
                    for c in self.vm.machine.frag_cells.drain(cell_base..).flatten() {
                        self.vm.heap.arena.drop_ref(c);
                    }
                    self.vm.machine.frag_cells_base = 0;
                    self.vm.machine.value_regs_top = base;
                    return Err(Fault::Exhausted {
                        what: "value arena capacity",
                    });
                }
            }
        }
        self.frag = target;
        self.block = callee.entry();
        self.stmt = 0;
        self.base = base;
        self.last_dst = None;
        if callee.num_value_regs == 0 {
            // Empty register frame: the body's seed is its argument slot.
            self.base = base;
        }
        Ok(())
    }

    /// Force `value` (owned claim) to WHNF and deliver it into `cont`.
    fn force_to_cont(&mut self, value: ArenaRef, cont: Cont) -> Result<Step, Fault> {
        match classify_force(self.vm, value) {
            ForceOutcome::Whnf(head) => {
                if head == value {
                    self.deliver(cont, Some(value))
                } else {
                    let c = prim::copy_owned(self.vm, head)?;
                    self.vm.heap.arena.drop_ref(value);
                    self.deliver(cont, Some(c))
                }
            }
            ForceOutcome::Bottom => {
                self.vm.heap.arena.drop_ref(value);
                let b = alloc_bottom(self.vm)?;
                self.deliver(cont, Some(b))
            }
            ForceOutcome::EnterThunk {
                fragment,
                env,
                arg,
                cell,
            } => {
                if fragment == u32::MAX || fragment > u32::MAX - 100000 {
                    self.vm.heap.arena.drop_ref(value);
                    return Err(Fault::User {
                        message: "suspended primitive thunk unsupported".into(),
                    });
                }
                mark_forcing(self.vm, cell);
                let unwind = self.snapshot_unwind();
                // The thunk value stays alive until after Update has memoized
                // its cell, then DropRef releases our claim.
                self.vm.machine.frames.push(Frame::Return {
                    cont: Cont::Force {
                        inner: Box::new(cont),
                    },
                    unwind,
                });
                self.vm.machine.frames.push(Frame::DropRef(value));
                self.vm.machine.frames.push(Frame::Update { cell });
                self.enter_callee(FragmentRef::Fragment(fragment as usize), env, arg)?;
                Ok(Step::Continue)
            }
        }
    }

    /// Apply a callee value (owned claim) to an optional argument, delivering
    /// the application result into `cont`.
    fn apply_to_cont(
        &mut self,
        callee: ArenaRef,
        arg: Option<ArenaRef>,
        cont: Cont,
    ) -> Result<Step, Fault> {
        self.force_to_cont(
            callee,
            Cont::ApplyForced {
                arg,
                inner: Box::new(cont),
            },
        )
    }

    /// Apply an already-forced (WHNF) callee value to an optional argument.
    fn apply_whnf_to_cont(
        &mut self,
        callee: ArenaRef,
        arg: Option<ArenaRef>,
        cont: Cont,
    ) -> Result<Step, Fault> {
        let v = self.vm.heap.arena.get(callee).cloned();
        match v {
            Some(Value::Callable {
                fragment,
                env,
                cell: None,
                ..
            }) => {
                let env_copy = match prim::copy_owned(self.vm, env) {
                    Ok(e) => e,
                    Err(f) => {
                        self.vm.heap.arena.drop_ref(callee);
                        if let Some(a) = arg {
                            self.vm.heap.arena.drop_ref(a);
                        }
                        return Err(f);
                    }
                };
                self.vm.heap.arena.drop_ref(callee);
                match self.enter_call_with(
                    FragmentRef::Fragment(fragment as usize),
                    env_copy,
                    arg,
                    cont,
                ) {
                    Ok(()) => {
                        self.vm.heap.arena.drop_ref(env_copy);
                        if let Some(a) = arg {
                            self.vm.heap.arena.drop_ref(a);
                        }
                        Ok(Step::Continue)
                    }
                    Err(f) => {
                        self.vm.heap.arena.drop_ref(env_copy);
                        if let Some(a) = arg {
                            self.vm.heap.arena.drop_ref(a);
                        }
                        Err(f)
                    }
                }
            }
            Some(Value::StgPrim { func, env, .. }) => {
                let def = self.prog.func(FuncId(func)).cloned();
                let Some(def) = def else {
                    self.vm.heap.arena.drop_ref(callee);
                    if let Some(a) = arg {
                        self.vm.heap.arena.drop_ref(a);
                    }
                    return Err(Fault::User {
                        message: format!("missing function entry {func}"),
                    });
                };
                match def.kind.clone() {
                    FuncKind::Closure { fragment, .. } => {
                        let env_copy = match prim::copy_owned(self.vm, env) {
                            Ok(e) => e,
                            Err(f) => {
                                self.vm.heap.arena.drop_ref(callee);
                                if let Some(a) = arg {
                                    self.vm.heap.arena.drop_ref(a);
                                }
                                return Err(f);
                            }
                        };
                        self.vm.heap.arena.drop_ref(callee);
                        match self.enter_call_with(
                            FragmentRef::Fragment(fragment as usize),
                            env_copy,
                            arg,
                            cont,
                        ) {
                            Ok(()) => {
                                self.vm.heap.arena.drop_ref(env_copy);
                                if let Some(a) = arg {
                                    self.vm.heap.arena.drop_ref(a);
                                }
                                Ok(Step::Continue)
                            }
                            Err(f) => {
                                self.vm.heap.arena.drop_ref(env_copy);
                                if let Some(a) = arg {
                                    self.vm.heap.arena.drop_ref(a);
                                }
                                Err(f)
                            }
                        }
                    }
                    FuncKind::Prim(p) => {
                        let fields: Vec<ArenaRef> = match self.vm.heap.arena.get(env) {
                            Some(Value::Sum(0, fs)) => fs.clone(),
                            _ => Vec::new(),
                        };
                        let mut vals: Vec<ArenaRef> = Vec::with_capacity(fields.len() + 1);
                        for f in &fields {
                            match prim::copy_owned(self.vm, *f) {
                                Ok(c) => vals.push(c),
                                Err(f) => {
                                    for x in vals {
                                        self.vm.heap.arena.drop_ref(x);
                                    }
                                    self.vm.heap.arena.drop_ref(callee);
                                    if let Some(a) = arg {
                                        self.vm.heap.arena.drop_ref(a);
                                    }
                                    return Err(f);
                                }
                            }
                        }
                        if let Some(a) = arg {
                            vals.push(a);
                        }
                        self.vm.heap.arena.drop_ref(callee);
                        if vals.len() < def.arity {
                            let new_env = match prim::make_env(self.vm, &vals) {
                                Ok(e) => e,
                                Err(f) => {
                                    for v in vals {
                                        self.vm.heap.arena.drop_ref(v);
                                    }
                                    return Err(f);
                                }
                            };
                            for v in vals {
                                self.vm.heap.arena.drop_ref(v);
                            }
                            let grown = alloc_value(
                                self.vm,
                                Value::StgPrim {
                                    func,
                                    env: new_env,
                                    arg: None,
                                    cell: None,
                                },
                            )?;
                            return self.deliver(cont, Some(grown));
                        }
                        let out = prim::run(self.prog, self.vm, &p, &vals);
                        for v in vals {
                            self.vm.heap.arena.drop_ref(v);
                        }
                        self.finish_func_output(out, cont)
                    }
                    FuncKind::Builtin { symbol } => {
                        let fields: Vec<ArenaRef> = match self.vm.heap.arena.get(env) {
                            Some(Value::Sum(0, fs)) => fs.clone(),
                            _ => Vec::new(),
                        };
                        let mut vals: Vec<ArenaRef> = Vec::with_capacity(fields.len() + 1);
                        for f in &fields {
                            match prim::copy_owned(self.vm, *f) {
                                Ok(c) => vals.push(c),
                                Err(f) => {
                                    for x in vals {
                                        self.vm.heap.arena.drop_ref(x);
                                    }
                                    self.vm.heap.arena.drop_ref(callee);
                                    if let Some(a) = arg {
                                        self.vm.heap.arena.drop_ref(a);
                                    }
                                    return Err(f);
                                }
                            }
                        }
                        if let Some(a) = arg {
                            vals.push(a);
                        }
                        self.vm.heap.arena.drop_ref(callee);
                        if vals.len() < def.arity {
                            let new_env = match prim::make_env(self.vm, &vals) {
                                Ok(e) => e,
                                Err(f) => {
                                    for v in vals {
                                        self.vm.heap.arena.drop_ref(v);
                                    }
                                    return Err(f);
                                }
                            };
                            for v in vals {
                                self.vm.heap.arena.drop_ref(v);
                            }
                            let grown = alloc_value(
                                self.vm,
                                Value::StgPrim {
                                    func,
                                    env: new_env,
                                    arg: None,
                                    cell: None,
                                },
                            )?;
                            return self.deliver(cont, Some(grown));
                        }
                        self.begin_demand(PendingSpec::Builtin(symbol), vals, 0, cont)
                    }
                }
            }
            Some(Value::ThunkCell(ThunkState::Forced(res))) => {
                let c = prim::copy_owned(self.vm, res)?;
                self.vm.heap.arena.drop_ref(callee);
                if let Some(a) = arg {
                    self.vm.heap.arena.drop_ref(a);
                }
                self.apply_to_cont(c, None, cont)
            }
            Some(Value::Bottom) => {
                self.vm.heap.arena.drop_ref(callee);
                if let Some(a) = arg {
                    self.vm.heap.arena.drop_ref(a);
                }
                let b = alloc_bottom(self.vm)?;
                self.deliver(cont, Some(b))
            }
            Some(Value::Builtin { instance, .. }) => {
                let forced_arg = match arg {
                    Some(a) => Some(force_whnf_top(self.prog, self.vm, a)?),
                    None => None,
                };
                let out = crate::backend::stg::prim::run_builtin_instance(
                    self.vm,
                    instance as usize,
                    forced_arg,
                );
                self.vm.heap.arena.drop_ref(callee);
                if let Some(a) = arg {
                    if Some(a) != forced_arg {
                        self.vm.heap.arena.drop_ref(a);
                    }
                }
                match out {
                    Ok(v) => self.deliver(cont, Some(v)),
                    Err(f) => Err(f),
                }
            }
            Some(Value::BuiltinCallable { .. }) => {
                self.vm.heap.arena.drop_ref(callee);
                if let Some(a) = arg {
                    self.vm.heap.arena.drop_ref(a);
                }
                Err(Fault::User {
                    message: "legacy builtin callable in STG Apply".into(),
                })
            }
            _ => {
                self.vm.heap.arena.drop_ref(callee);
                if let Some(a) = arg {
                    self.vm.heap.arena.drop_ref(a);
                }
                self.deliver(cont, None)
            }
        }
    }

    /// Push a Return frame and enter a closure fragment.
    fn enter_call_with(
        &mut self,
        target: FragmentRef,
        env: ArenaRef,
        arg: Option<ArenaRef>,
        cont: Cont,
    ) -> Result<(), Fault> {
        let unwind = self.snapshot_unwind();
        self.vm.machine.frames.push(Frame::Return { cont, unwind });
        if let Err(f) = self.enter_callee(target, env, arg) {
            self.vm.machine.frames.pop();
            return Err(f);
        }
        Ok(())
    }

    /// Start demand forcing for a call's arguments.
    fn begin_demand(
        &mut self,
        spec: PendingSpec,
        mut vals: Vec<ArenaRef>,
        start: usize,
        inner: Cont,
    ) -> Result<Step, Fault> {
        let mask: Vec<bool> = match &spec {
            PendingSpec::Call(func) => {
                let Some(def) = self.prog.func(*func) else {
                    for v in vals {
                        self.vm.heap.arena.drop_ref(v);
                    }
                    return Err(Fault::User {
                        message: format!("missing function entry {func:?}"),
                    });
                };
                runtime::demand_mask(def)
            }
            PendingSpec::Builtin(symbol) => {
                crate::backend::registry::demand_mask(symbol, vals.len())
            }
        };
        let mut i = start;
        while i < vals.len() {
            if !mask.get(i).copied().unwrap_or(true) {
                i += 1;
                continue;
            }
            let v = vals[i];
            match classify_force(self.vm, v) {
                ForceOutcome::Whnf(head) => {
                    if head != v {
                        let c = match prim::copy_owned(self.vm, head) {
                            Ok(c) => c,
                            Err(f) => {
                                for x in vals {
                                    self.vm.heap.arena.drop_ref(x);
                                }
                                return Err(f);
                            }
                        };
                        self.vm.heap.arena.drop_ref(v);
                        vals[i] = c;
                    }
                    i += 1;
                }
                ForceOutcome::Bottom => {
                    self.vm.heap.arena.drop_ref(v);
                    let b = alloc_bottom(self.vm)?;
                    vals[i] = b;
                    i += 1;
                }
                ForceOutcome::EnterThunk {
                    fragment,
                    env,
                    arg,
                    cell,
                } => {
                    if fragment == u32::MAX || fragment > u32::MAX - 100000 {
                        for x in vals {
                            self.vm.heap.arena.drop_ref(x);
                        }
                        return Err(Fault::User {
                            message: "suspended primitive thunk unsupported".into(),
                        });
                    }
                    mark_forcing(self.vm, cell);
                    let unwind = self.snapshot_unwind();
                    self.vm.machine.frames.push(Frame::Return {
                        cont: Cont::Demand {
                            spec,
                            vals,
                            i,
                            inner: Box::new(inner),
                        },
                        unwind,
                    });
                    self.vm.machine.frames.push(Frame::Update { cell });
                    return match self.enter_callee(
                        FragmentRef::Fragment(fragment as usize),
                        env,
                        arg,
                    ) {
                        Ok(()) => Ok(Step::Continue),
                        Err(f) => Err(f),
                    };
                }
            }
        }
        // Any bottom operand means the whole strict call is bottom.
        let any_bottom = vals
            .iter()
            .any(|v| matches!(self.vm.heap.arena.get(*v), Some(Value::Bottom)));
        if any_bottom {
            for v in vals {
                self.vm.heap.arena.drop_ref(v);
            }
            let b = alloc_bottom(self.vm)?;
            return self.deliver(inner, Some(b));
        }
        self.dispatch_complete(spec, vals, inner)
    }

    /// Dispatch a fully-demanded call.
    fn dispatch_complete(
        &mut self,
        spec: PendingSpec,
        vals: Vec<ArenaRef>,
        inner: Cont,
    ) -> Result<Step, Fault> {
        match spec {
            PendingSpec::Builtin(symbol) => self.dispatch_prim(symbol, vals, inner),
            PendingSpec::Call(func) => {
                let def = self.prog.func(func).cloned();
                let Some(def) = def else {
                    for v in vals {
                        self.vm.heap.arena.drop_ref(v);
                    }
                    return Err(Fault::User {
                        message: format!("missing function entry {func:?}"),
                    });
                };
                match def.kind.clone() {
                    FuncKind::Closure { fragment, lazy } => {
                        let env = match prim::make_env(self.vm, &vals) {
                            Ok(e) => e,
                            Err(f) => {
                                for v in vals {
                                    self.vm.heap.arena.drop_ref(v);
                                }
                                return Err(f);
                            }
                        };
                        for v in vals {
                            self.vm.heap.arena.drop_ref(v);
                        }
                        let cell = if lazy {
                            match alloc_thunk_cell(self.vm) {
                                Ok(c) => Some(c),
                                Err(f) => {
                                    self.vm.heap.arena.drop_ref(env);
                                    return Err(f);
                                }
                            }
                        } else {
                            None
                        };
                        let closure = match alloc_value(
                            self.vm,
                            Value::Callable {
                                fragment,
                                env,
                                arg: None,
                                cell,
                            },
                        ) {
                            Ok(r) => r,
                            Err(f) => return Err(f),
                        };
                        self.deliver(inner, Some(closure))
                    }
                    FuncKind::Prim(p) => {
                        let out = prim::run(self.prog, self.vm, &p, &vals);
                        for v in vals {
                            self.vm.heap.arena.drop_ref(v);
                        }
                        self.finish_func_output(out, inner)
                    }
                    FuncKind::Builtin { symbol } => {
                        if vals.len() < def.arity {
                            let env = match prim::make_env(self.vm, &vals) {
                                Ok(e) => e,
                                Err(f) => {
                                    for v in vals {
                                        self.vm.heap.arena.drop_ref(v);
                                    }
                                    return Err(f);
                                }
                            };
                            for v in vals {
                                self.vm.heap.arena.drop_ref(v);
                            }
                            let callable = alloc_value(
                                self.vm,
                                Value::StgPrim {
                                    func: func.0,
                                    env,
                                    arg: None,
                                    cell: None,
                                },
                            )?;
                            self.deliver(inner, Some(callable))
                        } else {
                            self.dispatch_prim(symbol, vals, inner)
                        }
                    }
                }
            }
        }
    }

    fn finish_func_output(&mut self, out: PrimResult, inner: Cont) -> Result<Step, Fault> {
        match out {
            PrimResult::Value(v) => self.deliver(inner, Some(v)),
            PrimResult::Fault(f) => Err(f),
        }
    }

    /// Run a primitive with its already-demanded owned argument claims.
    fn dispatch_prim(
        &mut self,
        symbol: String,
        args: Vec<ArenaRef>,
        inner: Cont,
    ) -> Result<Step, Fault> {
        let out = runtime::run_symbol(&symbol, self.prog, self.vm, &args);
        for a in args {
            self.vm.heap.arena.drop_ref(a);
        }
        match out {
            PrimResult::Value(v) => self.deliver(inner, Some(v)),
            PrimResult::Fault(f) => Err(f),
        }
    }

    /// Deliver an owned result into a continuation.
    fn deliver(&mut self, cont: Cont, result: Option<ArenaRef>) -> Result<Step, Fault> {
        match cont {
            Cont::Bind { dst, base, resume } => {
                match (dst, result) {
                    (Some(d), Some(v)) => {
                        set_reg(self.vm, d + base, Some(v));
                        self.last_dst = Some(d + base);
                    }
                    (Some(d), None) => {
                        set_reg(self.vm, d + base, None);
                    }
                    (None, Some(v)) => self.vm.heap.arena.drop_ref(v),
                    (None, None) => {}
                }
                self.restore_resume(resume);
                Ok(Step::Continue)
            }
            Cont::Case { alts, base, resume } => {
                let Some(result) = result else {
                    return Err(Fault::NonExhaustive);
                };
                let next = self.dispatch_case(result, &alts);
                self.vm.heap.arena.drop_ref(result);
                match next {
                    Some(n) => {
                        self.restore_resume(resume);
                        self.base = base;
                        self.block = n;
                        self.stmt = 0;
                        Ok(Step::Continue)
                    }
                    None => Err(Fault::NonExhaustive),
                }
            }
            Cont::Project {
                field,
                dst,
                base,
                resume,
            } => {
                let Some(result) = result else {
                    set_reg(self.vm, dst.map(|d| d + base).unwrap_or(usize::MAX), None);
                    self.restore_resume(resume);
                    return Ok(Step::Continue);
                };
                let kind = self.vm.heap.arena.get(result).cloned();
                let is_bottom = matches!(kind, Some(Value::Bottom));
                let out = match &kind {
                    Some(Value::Sum(_, fields)) => fields.get(field as usize).copied(),
                    Some(Value::Cons(h, t)) => match field {
                        0 => Some(*h),
                        1 => Some(*t),
                        _ => None,
                    },
                    // Unboxed tuple components are projected by index.
                    Some(Value::UnboxedTuple1(a)) => (field == 0).then_some(*a),
                    Some(Value::UnboxedTuple2(a, b)) => match field {
                        0 => Some(*a),
                        1 => Some(*b),
                        _ => None,
                    },
                    Some(Value::UnboxedTuple3(a, b, c)) => match field {
                        0 => Some(*a),
                        1 => Some(*b),
                        2 => Some(*c),
                        _ => None,
                    },
                    Some(Value::Bottom) => None,
                    _ => None,
                };
                let owned = match out {
                    Some(fr) => match prim::copy_owned(self.vm, fr) {
                        Ok(c) => Some(c),
                        Err(f) => {
                            self.vm.heap.arena.drop_ref(result);
                            return Err(f);
                        }
                    },
                    None => None,
                };
                self.vm.heap.arena.drop_ref(result);
                if is_bottom {
                    let b = alloc_bottom(self.vm)?;
                    if let Some(d) = dst {
                        set_reg(self.vm, d + base, Some(b));
                        self.last_dst = Some(d + base);
                    } else {
                        self.vm.heap.arena.drop_ref(b);
                    }
                } else if let Some(d) = dst {
                    set_reg(self.vm, d + base, owned);
                    if get_reg(self.vm, d + base).is_some() {
                        self.last_dst = Some(d + base);
                    }
                } else if let Some(o) = owned {
                    self.vm.heap.arena.drop_ref(o);
                }
                self.restore_resume(resume);
                Ok(Step::Continue)
            }
            Cont::Force { inner } => match result {
                Some(v) => self.force_to_cont(v, *inner),
                None => self.deliver(*inner, None),
            },
            Cont::ApplyForced { arg, inner } => match result {
                Some(callee) => self.apply_whnf_to_cont(callee, arg, *inner),
                None => {
                    if let Some(a) = arg {
                        self.vm.heap.arena.drop_ref(a);
                    }
                    self.deliver(*inner, None)
                }
            },
            Cont::Demand {
                spec,
                mut vals,
                i,
                inner,
            } => {
                let Some(result) = result else {
                    for v in vals {
                        self.vm.heap.arena.drop_ref(v);
                    }
                    return self.deliver(*inner, None);
                };
                let old = vals[i];
                vals[i] = result;
                self.vm.heap.arena.drop_ref(old);
                // A thunk body may itself evaluate to a suspended application
                // (WHNF is another thunk): re-demand the SAME position until a
                // real head is reached.
                self.begin_demand(spec, vals, i, *inner)
            }
            Cont::Exit => {
                let v = match result {
                    Some(v) => v,
                    None => alloc_bottom(self.vm)?,
                };
                Ok(self.return_value(v))
            }
            Cont::Root => match result {
                Some(v) => Ok(Step::Done(v)),
                None => {
                    let b = alloc_bottom(self.vm)?;
                    Ok(Step::Done(b))
                }
            },
        }
    }

    fn dispatch_case(&self, head: ArenaRef, alts: &[Alt]) -> Option<usize> {
        let tag = self.vm.heap.arena.get(head).and_then(value_tag);
        for alt in alts {
            match (alt.tag, tag) {
                (Some(want), Some(got)) if want == got => return Some(alt.target),
                (None, _) => return Some(alt.target),
                _ => {}
            }
        }
        None
    }

    /// Hand a finished fragment value to the caller frame on top of the stack.
    fn return_value(&mut self, mut result: ArenaRef) -> Step {
        loop {
            let Some(frame) = self.vm.machine.frames.pop() else {
                return Step::Done(result);
            };
            match frame {
                Frame::DropRef(r) => {
                    self.vm.heap.arena.drop_ref(r);
                    continue;
                }
                Frame::Update { cell } => {
                    match self.vm.heap.arena.get(cell).cloned() {
                        Some(Value::ThunkCell(ThunkState::Forcing)) => {
                            let _ = self.vm.heap.arena.mutate_slot(cell, |v| {
                                if let Value::ThunkCell(st) = v {
                                    *st = ThunkState::Forced(result);
                                }
                            });
                        }
                        Some(Value::ThunkCell(ThunkState::Bottom)) => {
                            self.vm.heap.arena.drop_ref(result);
                        }
                        _ => {
                            // Already forced by re-entrancy: drop the new body
                            // result and reuse the memoized one.
                            self.vm.heap.arena.drop_ref(result);
                        }
                    }
                    let head = match self.vm.heap.arena.get(cell).cloned() {
                        Some(Value::ThunkCell(ThunkState::Forced(res))) => Some(res),
                        _ => None,
                    };
                    result = match head.and_then(|h| self.vm.heap.arena.copy(h).ok()) {
                        Some(c) => c,
                        None => match alloc_bottom(self.vm) {
                            Ok(b) => b,
                            Err(f) => return Step::Fault(f),
                        },
                    };
                    continue;
                }
                Frame::Return { cont, unwind } => {
                    self.apply_unwind(unwind);
                    match self.deliver(cont, Some(result)) {
                        Ok(Step::Continue) => return Step::Continue,
                        Ok(other) => return other,
                        Err(f) => return Step::Fault(f),
                    }
                }
            }
        }
    }

    /// Push a frame and execute the current block graph until a transition
    /// needs the outer loop or the computation ends.
    fn run_loop(&mut self) -> Step {
        loop {
            let Some(frag) = fragment_ref_of(self.prog, self.frag) else {
                return Step::Fault(Fault::NoValue);
            };
            // A BUILTIN BODY: the only difference from a block graph is the
            // body source. The closure's accumulated arguments are its capture
            // cells (plus the incoming argument register), and the fragment's
            // TYPE states how many arrows remain. An application that leaves
            // arrows outstanding returns an ordinary closure over the same
            // fragment with the grown env; a saturated one runs the symbol's
            // registry entry.
            if let Some(symbol) = frag.builtin_symbol() {
                let symbol = symbol.to_string();
                let mut vals: Vec<ArenaRef> = Vec::new();
                let cell_lo = self.vm.machine.frag_cells_base;
                let cells: Vec<ArenaRef> = self
                    .vm
                    .machine
                    .frag_cells
                    .get(cell_lo..)
                    .unwrap_or(&[])
                    .iter()
                    .flatten()
                    .copied()
                    .collect();
                for c in cells {
                    match prim::copy_owned(self.vm, c) {
                        Ok(x) => vals.push(x),
                        Err(f) => {
                            for x in vals {
                                self.vm.heap.arena.drop_ref(x);
                            }
                            return Step::Fault(f);
                        }
                    }
                }
                if let Some(a) = get_reg(self.vm, self.base) {
                    match prim::copy_owned(self.vm, a) {
                        Ok(x) => vals.push(x),
                        Err(f) => {
                            for x in vals {
                                self.vm.heap.arena.drop_ref(x);
                            }
                            return Step::Fault(f);
                        }
                    }
                }
                let remaining = crate::backend::registry::host_arity(&symbol, self.vm)
                    .unwrap_or_else(|| crate::types::ty::flatten_thunk(&frag.ty).0.len());
                if vals.len() < remaining {
                    let env = match prim::make_env(self.vm, &vals) {
                        Ok(e) => e,
                        Err(f) => {
                            for x in vals {
                                self.vm.heap.arena.drop_ref(x);
                            }
                            return Step::Fault(f);
                        }
                    };
                    for x in vals {
                        self.vm.heap.arena.drop_ref(x);
                    }
                    let fragment = match self.frag {
                        FragmentRef::Fragment(i) => i as u32,
                        FragmentRef::Decl(_) => {
                            self.vm.heap.arena.drop_ref(env);
                            return Step::Fault(Fault::User {
                                message: "a builtin body cannot be a declaration".into(),
                            });
                        }
                    };
                    let closure = match alloc_value(
                        self.vm,
                        Value::Callable {
                            fragment,
                            env,
                            arg: None,
                            cell: None,
                        },
                    ) {
                        Ok(c) => c,
                        Err(f) => return Step::Fault(f),
                    };
                    match self.return_value(closure) {
                        Step::Continue => continue,
                        other => return other,
                    }
                }
                // Force the operands to WHNF (except for the lazy list
                // constructors) and run the symbol through the registry.
                return match self.begin_demand(PendingSpec::Builtin(symbol), vals, 0, Cont::Exit) {
                    Ok(Step::Continue) => continue,
                    Ok(other) => other,
                    Err(f) => Step::Fault(f),
                };
            }
            let Some(block) = frag.blocks_ref().get(self.block) else {
                return Step::Fault(Fault::Exhausted {
                    what: "block index out of range",
                });
            };
            if self.stmt < block.stmts.len() {
                let stmt = block.stmts[self.stmt].clone();
                self.stmt += 1;
                let dst_abs = stmt.dst.map(|d| d + self.base);
                match self.exec_stmt(&stmt) {
                    Ok(Some(step)) => match step {
                        Step::Continue => {
                            if let Some(d) = dst_abs {
                                if get_reg(self.vm, d).is_some() {
                                    self.last_dst = Some(d);
                                }
                            }
                            continue;
                        }
                        other => return other,
                    },
                    Ok(None) => {
                        if let Some(d) = dst_abs {
                            if get_reg(self.vm, d).is_some() {
                                self.last_dst = Some(d);
                            }
                        }
                        continue;
                    }
                    Err(f) => return Step::Fault(f),
                }
            }
            match &block.term {
                Term::Jump(n) => {
                    self.block = *n;
                    self.stmt = 0;
                    continue;
                }
                Term::Case { scrut, alts } => {
                    let alts = alts.clone();
                    let scrut = scrut.clone();
                    let resume = self.resume_point();
                    let base = self.base;
                    let r = match self.eval_atom(&scrut) {
                        Ok(Some(r)) => r,
                        Ok(None) => return Step::Fault(Fault::NonExhaustive),
                        Err(f) => return Step::Fault(f),
                    };
                    let cont = Cont::Case { alts, base, resume };
                    match self.force_to_cont(r, cont) {
                        Ok(Step::Continue) => continue,
                        Ok(other) => return other,
                        Err(f) => return Step::Fault(f),
                    }
                }
                Term::Halt => {
                    let result = if let Some(slot) = self.last_dst.take() {
                        match take_reg(self.vm, slot) {
                            Some(v) => v,
                            None => {
                                let bslot = self.base;
                                match take_reg(self.vm, bslot) {
                                    Some(v) => v,
                                    None => match alloc_bottom(self.vm) {
                                        Ok(b) => b,
                                        Err(f) => return Step::Fault(f),
                                    },
                                }
                            }
                        }
                    } else {
                        let bslot = self.base;
                        match take_reg(self.vm, bslot) {
                            Some(v) => v,
                            None => match alloc_bottom(self.vm) {
                                Ok(b) => b,
                                Err(f) => return Step::Fault(f),
                            },
                        }
                    };
                    match self.return_value(result) {
                        Step::Continue => continue,
                        other => return other,
                    }
                }
            }
        }
    }

    /// Execute one statement in the current frame.
    fn exec_stmt(&mut self, stmt: &StgStmt) -> Result<Option<Step>, Fault> {
        let StgStmt { dst, op, args } = stmt;
        match op {
            StgOp::Copy => {
                let Some(a) = args.first() else {
                    return Ok(None);
                };
                let v = self.eval_atom(a)?;
                if let Some(d) = dst {
                    set_reg(self.vm, d + self.base, v);
                } else if let Some(v) = v {
                    self.vm.heap.arena.drop_ref(v);
                }
                Ok(None)
            }
            StgOp::Move => {
                if let (Some(d), Some(Atom::Reg(s))) = (dst, args.first()) {
                    let d_abs = d + self.base;
                    let s_abs = s + self.base;
                    if d_abs != s_abs {
                        let moved = take_reg(self.vm, s_abs);
                        if let Some(old) = take_reg(self.vm, d_abs) {
                            self.vm.heap.arena.drop_ref(old);
                        }
                        if d_abs < self.vm.machine.value_regs.len() {
                            self.vm.machine.value_regs[d_abs] = moved;
                        } else if let Some(m) = moved {
                            self.vm.heap.arena.drop_ref(m);
                        }
                    }
                }
                Ok(None)
            }
            StgOp::Drop => {
                if let Some(Atom::Reg(s)) = args.first() {
                    clear_reg(self.vm, s + self.base);
                }
                Ok(None)
            }
            StgOp::BindCell => {
                let c = alloc_cell(self.vm)?;
                if let Some(d) = dst {
                    set_reg(self.vm, d + self.base, Some(c));
                } else {
                    self.vm.heap.arena.drop_ref(c);
                }
                Ok(None)
            }
            StgOp::ReadCell(cell) => {
                let cap = if self.vm.machine.frag_cells_base < self.vm.machine.frag_cells.len() {
                    self.vm
                        .machine
                        .frag_cells
                        .get(self.vm.machine.frag_cells_base + *cell as usize)
                        .copied()
                        .flatten()
                } else {
                    None
                };
                let cr = cap.or_else(|| get_reg(self.vm, *cell as usize));
                let out = match cr {
                    Some(cr) => match self.vm.heap.arena.get(cr).cloned() {
                        Some(Value::Void) => Some(alloc_value(self.vm, Value::DoubleHash(0.0))?),
                        _ => Some(prim::copy_owned(self.vm, cr)?),
                    },
                    None => None,
                };
                if let Some(d) = dst {
                    set_reg(self.vm, d + self.base, out);
                } else if let Some(o) = out {
                    self.vm.heap.arena.drop_ref(o);
                }
                Ok(None)
            }
            StgOp::WriteCell => {
                let (Some(Atom::Reg(src)), Some(Atom::Reg(cell))) = (args.first(), args.get(1))
                else {
                    return Ok(None);
                };
                let src_ref = get_reg(self.vm, *src + self.base);
                let cell_ref = get_reg(self.vm, *cell + self.base);
                if let (Some(sr), Some(cr)) = (src_ref, cell_ref) {
                    let new_value = self.vm.heap.arena.get(sr).cloned();
                    if let Some(nv) = new_value {
                        self.recount(&nv)?;
                        if let Some(old) = self.vm.heap.arena.get(cr).cloned() {
                            prim::drop_children(self.vm, &old);
                        }
                        let _ = self.vm.heap.arena.mutate_slot(cr, |slot| {
                            *slot = nv;
                        });
                    }
                }
                Ok(None)
            }
            StgOp::Project(field) => {
                let Some(a) = args.first() else {
                    return Ok(None);
                };
                let Some(r) = self.eval_atom(a)? else {
                    if let Some(d) = dst {
                        set_reg(self.vm, d + self.base, None);
                    }
                    return Ok(None);
                };
                let resume = self.resume_point();
                let base = self.base;
                let cont = Cont::Project {
                    field: *field,
                    dst: *dst,
                    base,
                    resume,
                };
                match self.force_to_cont(r, cont) {
                    Ok(Step::Continue) => Ok(Some(Step::Continue)),
                    Ok(other) => Ok(Some(other)),
                    Err(f) => Err(f),
                }
            }
            StgOp::UpdateField(field) => {
                let (Some(Atom::Reg(slot)), Some(Atom::Reg(src))) = (args.first(), args.get(1))
                else {
                    return Ok(None);
                };
                let (rec, sr) = (
                    get_reg(self.vm, *slot + self.base),
                    get_reg(self.vm, *src + self.base),
                );
                if let (Some(rec), Some(sr)) = (rec, sr) {
                    let new_rec = match self.vm.heap.arena.mutate(rec) {
                        Ok(r) => r,
                        Err(_) => return Ok(None),
                    };
                    if new_rec != rec {
                        // `mutate` returned a fresh copy; install it in the slot.
                        set_reg(self.vm, *slot + self.base, Some(new_rec));
                    }
                    let old_field = match self.vm.heap.arena.get(new_rec) {
                        Some(Value::Sum(_, fields)) => fields.get(*field as usize).copied(),
                        _ => None,
                    };
                    let nf = prim::copy_owned(self.vm, sr)?;
                    let wrote = match self.vm.heap.arena.get_mut(new_rec) {
                        Some(Value::Sum(_, fields)) if (*field as usize) < fields.len() => {
                            let old = fields[*field as usize];
                            fields[*field as usize] = nf;
                            if let Some(of) = old_field {
                                let _ = of;
                            }
                            self.vm.heap.arena.drop_ref(old);
                            true
                        }
                        _ => {
                            self.vm.heap.arena.drop_ref(nf);
                            false
                        }
                    };
                    if !wrote {
                        set_reg(self.vm, *slot + self.base, None);
                    }
                }
                Ok(None)
            }
            StgOp::Unwrap => {
                if let Some(a) = args.first() {
                    let v = self.eval_atom(a)?;
                    if let Some(d) = dst {
                        set_reg(self.vm, d + self.base, v);
                    } else if let Some(v) = v {
                        self.vm.heap.arena.drop_ref(v);
                    }
                }
                Ok(None)
            }
            StgOp::Force => {
                let Some(a) = args.first() else {
                    return Ok(None);
                };
                let Some(r) = self.eval_atom(a)? else {
                    if let Some(d) = dst {
                        set_reg(self.vm, d + self.base, None);
                    }
                    return Ok(None);
                };
                let resume = self.resume_point();
                let base = self.base;
                let cont = Cont::Bind {
                    dst: *dst,
                    base,
                    resume,
                };
                match self.force_to_cont(r, cont) {
                    Ok(Step::Continue) => Ok(Some(Step::Continue)),
                    Ok(other) => Ok(Some(other)),
                    Err(f) => Err(f),
                }
            }
            StgOp::Call(func) => {
                let mut vals: Vec<ArenaRef> = Vec::with_capacity(args.len());
                for a in args {
                    match self.eval_atom(a)? {
                        Some(v) => vals.push(v),
                        None => {
                            for v in vals {
                                self.vm.heap.arena.drop_ref(v);
                            }
                            if let Some(d) = dst {
                                set_reg(self.vm, d + self.base, None);
                            }
                            return Ok(None);
                        }
                    }
                }
                let resume = self.resume_point();
                let base = self.base;
                let cont = Cont::Bind {
                    dst: *dst,
                    base,
                    resume,
                };
                match self.begin_demand(PendingSpec::Call(*func), vals, 0, cont) {
                    Ok(Step::Continue) => Ok(Some(Step::Continue)),
                    Ok(other) => Ok(Some(other)),
                    Err(f) => Err(f),
                }
            }
            StgOp::Apply { lazy } => {
                let Some(Atom::Reg(callee_reg)) = args.first() else {
                    return Ok(None);
                };
                let callee = match get_reg(self.vm, *callee_reg + self.base) {
                    Some(c) => prim::copy_owned(self.vm, c)?,
                    None => {
                        if let Some(d) = dst {
                            set_reg(self.vm, d + self.base, None);
                        }
                        return Ok(None);
                    }
                };
                let arg = match args.get(1) {
                    Some(Atom::Reg(r)) => match get_reg(self.vm, *r + self.base) {
                        Some(a) => Some(prim::copy_owned(self.vm, a)?),
                        None => None,
                    },
                    Some(Atom::Lit(lit)) => self.eval_atom(&Atom::Lit(lit.clone()))?,
                    None => None,
                };
                let suspensible = *lazy
                    && matches!(
                        self.vm.heap.arena.get(callee),
                        Some(Value::Callable { cell: None, .. })
                    );
                if suspensible {
                    let (fragment, env) = match self.vm.heap.arena.get(callee).cloned() {
                        Some(Value::Callable {
                            fragment,
                            env,
                            cell: None,
                            ..
                        }) => (fragment, env),
                        _ => unreachable!(),
                    };
                    let env_copy = match prim::copy_owned(self.vm, env) {
                        Ok(c) => c,
                        Err(f) => {
                            self.vm.heap.arena.drop_ref(callee);
                            if let Some(a) = arg {
                                self.vm.heap.arena.drop_ref(a);
                            }
                            return Err(f);
                        }
                    };
                    let cell = match alloc_thunk_cell(self.vm) {
                        Ok(c) => c,
                        Err(f) => {
                            self.vm.heap.arena.drop_ref(env_copy);
                            self.vm.heap.arena.drop_ref(callee);
                            if let Some(a) = arg {
                                self.vm.heap.arena.drop_ref(a);
                            }
                            return Err(f);
                        }
                    };
                    let thunk = match alloc_value(
                        self.vm,
                        Value::Callable {
                            fragment,
                            env: env_copy,
                            arg,
                            cell: Some(cell),
                        },
                    ) {
                        Ok(t) => t,
                        Err(f) => {
                            self.vm.heap.arena.drop_ref(callee);
                            return Err(f);
                        }
                    };
                    self.vm.heap.arena.drop_ref(callee);
                    if let Some(d) = dst {
                        set_reg(self.vm, d + self.base, Some(thunk));
                    } else {
                        self.vm.heap.arena.drop_ref(thunk);
                    }
                    return Ok(None);
                }
                let resume = self.resume_point();
                let base = self.base;
                let cont = Cont::Bind {
                    dst: *dst,
                    base,
                    resume,
                };
                match self.apply_to_cont(callee, arg, cont) {
                    Ok(Step::Continue) => Ok(Some(Step::Continue)),
                    Ok(other) => Ok(Some(other)),
                    Err(f) => Err(f),
                }
            }
        }
    }

    /// Recount the children of a value cloned into a cell.
    fn recount(&mut self, v: &Value<T>) -> Result<(), Fault> {
        match v {
            Value::Sum(_, fields) => {
                for f in fields {
                    if self.vm.heap.arena.copy(*f).is_err() {
                        return Err(Fault::Exhausted {
                            what: "value arena capacity",
                        });
                    }
                }
            }
            Value::Callable { env, arg, cell, .. } => {
                let _ = self.vm.heap.arena.copy(*env);
                if let Some(a) = arg {
                    let _ = self.vm.heap.arena.copy(*a);
                }
                if let Some(c) = cell {
                    let _ = self.vm.heap.arena.copy(*c);
                }
            }
            Value::StgPrim { env, arg, cell, .. } => {
                let _ = self.vm.heap.arena.copy(*env);
                if let Some(a) = arg {
                    let _ = self.vm.heap.arena.copy(*a);
                }
                if let Some(c) = cell {
                    let _ = self.vm.heap.arena.copy(*c);
                }
            }
            Value::Cons(h, t) => {
                let _ = self.vm.heap.arena.copy(*h);
                let _ = self.vm.heap.arena.copy(*t);
            }
            Value::Array { bounds, elems } => {
                let _ = self.vm.heap.arena.copy(*bounds);
                for e in elems {
                    let _ = self.vm.heap.arena.copy(*e);
                }
            }
            Value::UnboxedTuple1(a) => {
                let _ = self.vm.heap.arena.copy(*a);
            }
            Value::UnboxedTuple2(a, b) => {
                let _ = self.vm.heap.arena.copy(*a);
                let _ = self.vm.heap.arena.copy(*b);
            }
            Value::UnboxedTuple3(a, b, c) => {
                let _ = self.vm.heap.arena.copy(*a);
                let _ = self.vm.heap.arena.copy(*b);
                let _ = self.vm.heap.arena.copy(*c);
            }
            Value::ArrayHash { elems } | Value::MutableArrayHash { elems, .. } => {
                for e in elems {
                    let _ = self.vm.heap.arena.copy(*e);
                }
            }
            Value::Set { elems } => {
                for e in elems {
                    let _ = self.vm.heap.arena.copy(*e);
                }
            }
            Value::Map { pairs } => {
                for (k, val) in pairs {
                    let _ = self.vm.heap.arena.copy(*k);
                    let _ = self.vm.heap.arena.copy(*val);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Release everything owned by a failed machine run.
fn cleanup_after_fault<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, width: usize) {
    let top = vm.machine.value_regs_top.min(vm.machine.value_regs.len());
    let _ = width;
    for i in 0..top {
        if let Some(r) = vm.machine.value_regs[i].take() {
            vm.heap.arena.drop_ref(r);
        }
    }
    for c in vm.machine.frag_cells.drain(..).flatten() {
        vm.heap.arena.drop_ref(c);
    }
    while let Some(frame) = vm.machine.frames.pop() {
        frame.release(vm);
    }
    vm.machine.value_regs_top = 0;
    vm.machine.frag_cells_base = 0;
    vm.machine.drops_scratch.clear();
}

/// Force a value to WHNF through the explicit-frame loop (top-level entry).
/// The result is either the input ref itself (if already WHNF), or an owned
/// claim on the forced head. Does not release the input claim.
pub(crate) fn force_whnf_top<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Result<ArenaRef, Fault> {
    loop {
        match classify_force(vm, r) {
            ForceOutcome::Whnf(head) => return Ok(head),
            ForceOutcome::Bottom => return alloc_bottom(vm),
            ForceOutcome::EnterThunk {
                fragment,
                env,
                arg,
                cell,
            } => {
                if fragment == u32::MAX || fragment > u32::MAX - 100000 {
                    return Err(Fault::User {
                        message: "suspended primitive thunk unsupported".into(),
                    });
                }
                mark_forcing(vm, cell);
                let unwind = Unwind {
                    value_regs_top: vm.machine.value_regs_top,
                    frag_cells_len: vm.machine.frag_cells.len(),
                    frag_cells_base: vm.machine.frag_cells_base,
                };
                vm.machine.frames.push(Frame::Return {
                    cont: Cont::Root,
                    unwind,
                });
                vm.machine.frames.push(Frame::Update { cell });
                let mut driver = Driver::new(
                    prog,
                    vm,
                    FragmentRef::Fragment(fragment as usize),
                    vm.machine.value_regs_top,
                    None,
                );
                if let Err(f) =
                    driver.enter_callee(FragmentRef::Fragment(fragment as usize), env, arg)
                {
                    cleanup_after_fault(driver.vm, 0);
                    return Err(f);
                }
                match driver.run_loop() {
                    Step::Done(res) => {
                        // The memoized head is already an owned copy; chase it
                        // further if it is itself a thunk.
                        return Ok(res);
                    }
                    Step::Fault(f) => {
                        cleanup_after_fault(driver.vm, 0);
                        return Err(f);
                    }
                    Step::Continue => {
                        cleanup_after_fault(driver.vm, 0);
                        return Err(Fault::NoValue);
                    }
                }
            }
        }
    }
}

/// Run a named declaration's value to WHNF and return an owned `ArenaRef`.
pub(crate) fn eval<T: Transcendental, const BUF: usize>(
    ir: &crate::ir::Ir,
    vm: &mut Vm<T, BUF>,
    name: &str,
) -> Result<ArenaRef, Fault> {
    let prog = CoreProgram::from_ir(ir);
    eval_program(&prog, vm, name)
}

/// Run a named declaration from an already-translated core program.
pub(crate) fn eval_program<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    name: &str,
) -> Result<ArenaRef, Fault> {
    let decl_idx = prog
        .decls
        .iter()
        .position(|d| d.name == name)
        .ok_or(Fault::User {
            message: format!("`{name}` is not a declaration of this module"),
        })?;
    let Some(frag) = prog.decls[decl_idx].fragment.as_ref() else {
        return Err(Fault::User {
            message: format!("`{name}` has no standalone lowering"),
        });
    };
    if frag.num_capture_cells != 0 {
        return Err(Fault::User {
            message: format!("`{name}` has captures and cannot be run as an entry"),
        });
    }
    eval_entry(prog, vm, FragmentRef::Decl(decl_idx))
}

/// Run a block-graph entry at base 0, force its result to WHNF, clean up its
/// registers, and return an owned copy.
pub(crate) fn eval_entry<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    frag_ref: FragmentRef,
) -> Result<ArenaRef, Fault> {
    let Some(frag) = fragment_ref_of(prog, frag_ref) else {
        return Err(Fault::NoValue);
    };
    if matches!(frag.body, CoreBody::Builtin { .. }) {
        return Err(Fault::User {
            message: "a primitive body is not an entry".into(),
        });
    }
    debug_assert!(
        vm.machine.frames.is_empty(),
        "machine frame stack must be empty at entry"
    );
    let width = frag.num_value_regs.max(1);
    if vm.machine.value_regs.is_empty() {
        vm.machine.value_regs = vec![None; width];
    } else {
        reserve_regs(prog, vm, 0, width)?;
    }
    if vm.heap.arena.capacity() == 0 {
        let growable = prog.suspends_calls;
        let mut arena = crate::arena::Arena::with_capacity(64);
        arena.pool = crate::arena::BufferPool::new(0, growable);
        vm.heap.arena = arena;
    }
    vm.machine.value_regs_top = width;
    let mut driver = Driver::new(prog, vm, frag_ref, 0, None);
    let result = match driver.run_loop() {
        Step::Done(r) => r,
        Step::Fault(f) => {
            cleanup_after_fault(driver.vm, width);
            return Err(f);
        }
        Step::Continue => {
            cleanup_after_fault(driver.vm, width);
            return Err(Fault::NoValue);
        }
    };
    // Force the result (and every nested thunk head) to WHNF through the
    // explicit-frame loop, never a recursive helper.
    let mut forced = result;
    let mut own_forced = false;
    loop {
        match force_whnf_top(prog, vm, forced) {
            Ok(head) => {
                let next = if head == forced {
                    head
                } else {
                    // head is an owned claim from force_whnf_top; `forced` is
                    // either the original entry result or a previous loop
                    // result that we own.
                    if forced != result || own_forced {
                        vm.heap.arena.drop_ref(forced);
                    }
                    own_forced = true;
                    head
                };
                // If the head is itself a thunk cell/callable, chase again.
                match classify_force(vm, next) {
                    ForceOutcome::EnterThunk { .. } => {
                        forced = next;
                        continue;
                    }
                    ForceOutcome::Bottom => {
                        let b = match alloc_bottom(vm) {
                            Ok(b) => b,
                            Err(f) => {
                                cleanup_after_fault(vm, width);
                                return Err(f);
                            }
                        };
                        if own_forced || forced != result {
                            vm.heap.arena.drop_ref(forced);
                        }
                        if next != b {
                            vm.heap.arena.drop_ref(next);
                        }
                        forced = b;
                        own_forced = true;
                        break;
                    }
                    ForceOutcome::Whnf(_) => {
                        forced = next;
                        break;
                    }
                }
            }
            Err(f) => {
                cleanup_after_fault(vm, width);
                return Err(f);
            }
        }
    }
    // `forced` is now an owned claim (possibly the original result claim when
    // the entry returned an already-WHNF value directly).
    let owned = if own_forced || forced != result {
        match prim::copy_owned(vm, forced) {
            Ok(c) => {
                vm.heap.arena.drop_ref(forced);
                c
            }
            Err(f) => {
                cleanup_after_fault(vm, width);
                return Err(f);
            }
        }
    } else {
        match prim::copy_owned(vm, result) {
            Ok(c) => {
                vm.heap.arena.drop_ref(result);
                c
            }
            Err(f) => {
                cleanup_after_fault(vm, width);
                return Err(f);
            }
        }
    };
    // Release the top-level entry frame registers.
    let top = vm.machine.value_regs_top.min(vm.machine.value_regs.len());
    for i in 0..top {
        if let Some(r) = vm.machine.value_regs[i].take() {
            vm.heap.arena.drop_ref(r);
        }
    }
    vm.machine.frames.clear();
    vm.machine.value_regs_top = 0;
    vm.machine.frag_cells.truncate(vm.machine.frag_cells_base);
    Ok(owned)
}

/// Force a value to WHNF for materialization.
pub(crate) fn force_for_materialize<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Result<ArenaRef, Fault> {
    let mut cur = r;
    loop {
        let head = force_whnf_top(prog, vm, cur)?;
        if matches!(classify_force(vm, head), ForceOutcome::EnterThunk { .. }) {
            cur = head;
            continue;
        }
        return Ok(head);
    }
}

/// Test-only entry for hand-built `CoreProgram`s.
#[cfg(test)]
pub(crate) fn run_core_for_tests<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    name: &str,
) -> Result<ArenaRef, Fault> {
    eval_program(prog, vm, name)
}
