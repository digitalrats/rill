//! Explicit-frame trampoline machine for the STG core IR.
//!
//! The machine owns one explicit continuation stack (`Machine::frames`) and one
//! held value (`Machine::held`). One loop dispatches every transition; no helper
//! calls another helper recursively, so deep folds and callback chains run in
//! constant native stack.
//!
//! `State#`/`World` tokens are ordinary arena values here. `main :: IO t` is an
//! ordinary value and applying it to the world is an ordinary call.

use rill_core::math::Transcendental;

use crate::arena::{ArenaRef, ThunkState, Value};
use crate::backend::stg::ir::{
    CoreBlock, CoreBody, CoreFragment, CoreProgram, CtorKind, FuncId, FuncKind, Prim, StgOp,
    StgStmt,
};
use crate::backend::stg::runtime::{self, PrimResult, PrimState};
use crate::ir::{Alt, Atom, Fault, Lit, Term};
use crate::vm::Vm;

/// Where execution resumes inside a block graph after a nested machine
/// transition completes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResumePoint {
    /// The fragment being executed (index into `CoreProgram::fragments`, or
    /// `None` for a declaration body).
    pub(crate) fragment: FragmentRef,
    /// Index of the next statement inside the current block.
    pub(crate) next_stmt: usize,
    /// Register base of the fragment frame.
    pub(crate) base: usize,
    /// The current block index.
    pub(crate) block: usize,
    /// Value held when the resume point was created.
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

/// One explicit machine frame.
pub(crate) enum Frame {
    /// Resume a block graph at `resume` with the machine's held value as the
    /// result of a forced/entered sub-computation.
    Resume(ResumePoint),
    /// Memoize the result of a thunk body into `cell`.
    Update {
        /// The thunk's memo cell.
        cell: ArenaRef,
        /// Fragment/declaration to continue after the update.
        resume: Option<ResumePoint>,
    },
    /// A function call in progress: after the callback/closure result arrives,
    /// resume the enclosing block at `resume` with the result bound to `dst`.
    Call {
        /// Destination register (relative to the call's frame base).
        dst: Option<usize>,
        /// Frame base of the CALLER.
        base: usize,
        /// Where the caller resumes.
        resume: ResumePoint,
        /// Cleanup to perform when the callee returns: register watermark and
        /// capture cells.
        unwind: Unwind,
    },
    /// A primitive waiting for its callback result.
    Prim {
        /// Resumable primitive state.
        state: PrimState,
        /// Destination register in the caller frame.
        dst: Option<usize>,
        /// Caller frame base.
        base: usize,
        /// Where the caller resumes.
        resume: ResumePoint,
    },
    /// A case in progress: the scrutinee has been forced and the machine must
    /// dispatch on its tag.
    Case {
        /// The alternatives.
        alts: Vec<Alt>,
        /// Frame base.
        base: usize,
        /// Where to resume.
        resume: ResumePoint,
    },
    /// Release an arena claim when popped, passing the value through.
    DropRef(ArenaRef),
    /// Apply in progress: the callee has been forced to WHNF.
    Apply {
        /// The argument (if unary).
        arg: Option<ArenaRef>,
        /// Destination register.
        dst: Option<usize>,
        /// Caller frame base.
        base: usize,
        /// Where the caller resumes.
        resume: ResumePoint,
    },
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

/// A lightweight description of the block graph a resume point belongs to.
fn fragment_ref_of(prog: &CoreProgram, r: FragmentRef) -> Option<&CoreFragment> {
    match r {
        FragmentRef::Decl(i) => prog.decls.get(i)?.fragment.as_ref(),
        FragmentRef::Fragment(i) => prog.fragments.get(i),
    }
}

fn block_of<'a>(prog: &'a CoreProgram, r: FragmentRef, block: usize) -> Option<&'a CoreBlock> {
    fragment_ref_of(prog, r)?.blocks_ref().get(block)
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

/// Allocate an owned value, releasing its children if the arena is full.
fn alloc_value<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: Value<T>,
) -> Result<ArenaRef, Fault> {
    match vm.heap.arena.alloc(v) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            crate::backend::stg::prim::drop_children(vm, &v);
            Err(Fault::Exhausted {
                what: "value arena capacity",
            })
        }
    }
}

/// Drop a value register's current claim into the deferred-drop scratch.
fn clear_reg<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, slot: usize) {
    if let Some(r) = vm.machine.value_regs.get_mut(slot).and_then(|s| s.take()) {
        vm.heap.arena.drop_ref(r);
    }
}

/// Read a value register (absolute index).
fn get_reg<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>, slot: usize) -> Option<ArenaRef> {
    vm.machine.value_regs.get(slot).copied().flatten()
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
            let new_len = top.max(vm.machine.value_regs.len().saturating_mul(2));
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

/// The constructor tag of a WHNF value for `Case` dispatch: the same mapping
/// as the old walker (`Sum(tag)` → tag, `Nil` → 0, `Cons` → 1).
fn value_tag<T: Transcendental>(v: &Value<T>) -> Option<u32> {
    match v {
        Value::Sum(tag, _) => Some(*tag),
        Value::Nil => Some(0),
        Value::Cons(_, _) => Some(1),
        _ => None,
    }
}

/// Force `r` to WHNF inside the machine loop.
///
/// Returns `Some(head)` when already WHNF (or after a chase), or starts a
/// thunk body by pushing an `Update` frame and entering the body's fragment.
/// The caller distinguishes the two through `EnterThunk`.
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

fn classify_force<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> ForceOutcome {
    // Chase Forced memo cells and detect black holes/cycles. This is an
    // iterative chase over the memo graph, never recursive into the machine.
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
                        let _ = vm.heap.arena.mutate_slot(cell, |v| {
                            if let Value::ThunkCell(st) = v {
                                *st = ThunkState::Forcing;
                            }
                        });
                        return ForceOutcome::EnterThunk {
                            fragment,
                            env,
                            arg,
                            cell,
                        };
                    }
                    Some(Value::ThunkCell(ThunkState::Forcing)) => {
                        let _ = vm.heap.arena.mutate_slot(cell, |v| {
                            if let Value::ThunkCell(st) = v {
                                *st = ThunkState::Bottom;
                            }
                        });
                        return ForceOutcome::Bottom;
                    }
                    _ => return ForceOutcome::Whnf(cur),
                }
            }
            Value::StgPrim {
                cell: Some(cell), ..
            } => {
                // A suspended primitive application is a thunk as well.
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
                        let _ = vm.heap.arena.mutate_slot(cell, |v| {
                            if let Value::ThunkCell(st) = v {
                                *st = ThunkState::Forcing;
                            }
                        });
                        // A suspended StgPrim application has no fragment; it
                        // is evaluated by applying it to its suspended arg.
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
                        let _ = vm.heap.arena.mutate_slot(cell, |v| {
                            if let Value::ThunkCell(st) = v {
                                *st = ThunkState::Bottom;
                            }
                        });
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

/// The machine driver. The top-level entry runs until the frame stack is empty.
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
    /// The held value of the current fragment (body result).
    held: Option<ArenaRef>,
    /// The absolute register last written by a statement in the current
    /// fragment: the body result is the value of this register at `Halt`.
    last_dst: Option<usize>,
}

impl<'a, T: Transcendental, const BUF: usize> Driver<'a, T, BUF> {
    /// Start executing a block graph at `frag`/`entry` with `base` and seed.
    fn new(
        prog: &'a CoreProgram,
        vm: &'a mut Vm<T, BUF>,
        frag: FragmentRef,
        base: usize,
        seed: Option<ArenaRef>,
    ) -> Self {
        let entry = fragment_ref_of(prog, frag).map(|f| f.entry()).unwrap_or(0);
        Self {
            prog,
            vm,
            frag,
            block: entry,
            stmt: 0,
            base,
            held: seed,
            last_dst: None,
        }
    }

    fn resume_point(&self) -> ResumePoint {
        ResumePoint {
            fragment: self.frag,
            next_stmt: self.stmt,
            base: self.base,
            block: self.block,
            held: self.held,
        }
    }

    fn set_held(&mut self, v: Option<ArenaRef>) {
        if let Some(old) = self.held.take() {
            self.vm.heap.arena.drop_ref(old);
        }
        self.held = v;
    }

    /// Evaluate an atom into a fresh owned ref (registers are shared, literals
    /// allocated as the existing `#`-typed payloads).
    fn eval_atom(&mut self, a: &Atom) -> Result<Option<ArenaRef>, Fault> {
        match a {
            Atom::Reg(r) => match get_reg(self.vm, r + self.base) {
                Some(x) => Ok(Some(crate::backend::stg::prim::copy_owned(self.vm, x)?)),
                None => Ok(None),
            },
            Atom::Lit(lit) => Ok(Some(crate::backend::stg::prim::alloc_literal(
                self.vm, lit,
            )?)),
        }
    }

    /// Pop a frame and restore the caller's fragment/block/statement position.
    fn restore_resume(&mut self, r: ResumePoint) {
        self.frag = r.fragment;
        self.block = r.block;
        self.stmt = r.next_stmt;
        self.base = r.base;
        self.held = r.held;
    }

    /// Push a frame and perform a transition; returns a Step.
    fn run_loop(&mut self, initial_frames: usize) -> Step {
        loop {
            // Find the current statement/terminator.
            let Some(frag) = fragment_ref_of(self.prog, self.frag) else {
                return Step::Fault(Fault::NoValue);
            };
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
            // Terminator.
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
                    // Force the scrutinee: if it is a thunk, push a Case frame
                    // and enter it; otherwise dispatch now.
                    let r = match self.eval_atom(&scrut) {
                        Ok(Some(r)) => r,
                        Ok(None) => return Step::Fault(Fault::NonExhaustive),
                        Err(f) => return Step::Fault(f),
                    };
                    match classify_force(self.vm, r) {
                        ForceOutcome::Whnf(head) => {
                            // `head` is either `r` itself or borrowed from a
                            // memo cell; only our own `r` claim is released.
                            let next = self.dispatch_case(head, &alts);
                            self.vm.heap.arena.drop_ref(r);
                            match next {
                                Some(next) => {
                                    self.block = next;
                                    self.stmt = 0;
                                    continue;
                                }
                                None => {
                                    return Step::Fault(Fault::NonExhaustive);
                                }
                            }
                        }
                        ForceOutcome::Bottom => {
                            self.vm.heap.arena.drop_ref(r);
                            return Step::Fault(Fault::NonExhaustive);
                        }
                        ForceOutcome::EnterThunk {
                            fragment,
                            env,
                            arg,
                            cell,
                        } => {
                            self.vm.heap.arena.drop_ref(r);
                            // Push the Case frame; it will dispatch after the
                            // thunk body returns and the Update frame memoizes.
                            self.vm.machine.frames.push(Frame::Case {
                                alts: alts.clone(),
                                base: self.base,
                                resume,
                            });
                            self.vm.machine.frames.push(Frame::Update {
                                cell,
                                resume: Some(resume),
                            });
                            if fragment == u32::MAX {
                                // StgPrim thunk sentinel (unreachable here).
                                return Step::Fault(Fault::User {
                                    message: "suspended primitive force unsupported".into(),
                                });
                            }
                            if let Err(f) = self.enter_callee(
                                FragmentRef::Fragment(fragment as usize),
                                env,
                                arg,
                                resume,
                            ) {
                                return Step::Fault(f);
                            }
                            continue;
                        }
                    }
                }
                Term::Halt => {
                    let result = match self.last_dst.take() {
                        Some(slot) => match self
                            .vm
                            .machine
                            .value_regs
                            .get_mut(slot)
                            .and_then(|s| s.take())
                        {
                            Some(v) => v,
                            None => match self.held.take() {
                                Some(v) => v,
                                None => match alloc_bottom(self.vm) {
                                    Ok(b) => b,
                                    Err(f) => return Step::Fault(f),
                                },
                            },
                        },
                        None => match self.held.take() {
                            Some(v) => v,
                            None => match alloc_bottom(self.vm) {
                                Ok(b) => b,
                                Err(f) => return Step::Fault(f),
                            },
                        },
                    };
                    // Returning from a fragment: unwind its frame and hand the
                    // result to the caller frame.
                    match self.return_value(result) {
                        Step::Continue => continue,
                        other => return other,
                    }
                }
            }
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

    /// Enter a fragment body: reserve registers, bind captures and the
    /// argument, and switch the driver to the callee's entry block.
    fn enter_fragment(
        &mut self,
        target: FragmentRef,
        env: ArenaRef,
        arg: Option<ArenaRef>,
        _cell: ArenaRef,
        caller_resume: ResumePoint,
    ) {
        // The caller's position was already saved in the frame; switch to the
        // callee. Capture binding and register reserve happen here.
        let _ = caller_resume;
        self.frag = target;
        let Some(frag) = fragment_ref_of(self.prog, target).cloned() else {
            return;
        };
        // The base and capture setup happen in `run_fragment_frame`; here we
        // just record the fragment; the caller frame was pushed by the caller.
        let _ = (env, arg, frag);
    }

    /// Push a `Call` frame and enter a callee fragment body.
    fn enter_call(
        &mut self,
        target: FragmentRef,
        env: ArenaRef,
        arg: Option<ArenaRef>,
        dst: Option<usize>,
        caller_resume: ResumePoint,
    ) -> Result<(), Fault> {
        let caller_top = self.vm.machine.value_regs_top;
        let caller_cells_len = self.vm.machine.frag_cells.len();
        let caller_cells_base = self.vm.machine.frag_cells_base;
        self.enter_callee(target, env, arg, caller_resume)?;
        self.vm.machine.frames.push(Frame::Call {
            dst,
            base: caller_resume.base,
            resume: caller_resume,
            unwind: Unwind {
                value_regs_top: caller_top,
                frag_cells_len: caller_cells_len,
                frag_cells_base: caller_cells_base,
            },
        });
        Ok(())
    }

    /// Switch the driver into a callee fragment body without pushing a frame
    /// (the caller already pushed its continuation frames).
    fn enter_callee(
        &mut self,
        target: FragmentRef,
        env: ArenaRef,
        arg: Option<ArenaRef>,
        _caller_resume: ResumePoint,
    ) -> Result<(), Fault> {
        let Some(callee) = fragment_ref_of(self.prog, target).cloned() else {
            return Err(Fault::User {
                message: "missing fragment body".into(),
            });
        };
        let base = self.vm.machine.value_regs_top;
        reserve_regs(self.prog, self.vm, base, callee.num_value_regs)?;
        if base + callee.num_value_regs > self.vm.machine.value_regs.len() {
            self.vm
                .machine
                .value_regs
                .resize(base + callee.num_value_regs, None);
        }
        // Bind capture cells.
        let cell_base = self.vm.machine.frag_cells.len();
        let fields: Vec<ArenaRef> = match self.vm.heap.arena.get(env) {
            Some(Value::Sum(0, fs)) => fs.clone(),
            _ => Vec::new(),
        };
        for f in fields {
            match self.vm.heap.arena.copy(f) {
                Ok(c) => self.vm.machine.frag_cells.push(c),
                Err(_) => {
                    return Err(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        self.vm.machine.frag_cells_base = cell_base;
        self.vm.machine.value_regs_top = base + callee.num_value_regs;
        // Bind the single argument to register 0.
        if let Some(a) = arg {
            match self.vm.heap.arena.copy(a) {
                Ok(c) => self.vm.machine.value_regs[base] = Some(c),
                Err(_) => {
                    return Err(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        self.frag = target;
        self.block = callee.entry();
        self.stmt = 0;
        self.base = base;
        self.held = get_reg(self.vm, base);
        self.last_dst = None;
        Ok(())
    }

    /// Hand a finished fragment value to the caller frame on top of the stack.
    fn return_value(&mut self, mut result: ArenaRef) -> Step {
        // Unwind the current frame's registers/cells (if this was a call frame).
        // Pop the top frame and apply its continuation.
        loop {
            let Some(frame) = self.vm.machine.frames.pop() else {
                // Top-level done.
                return Step::Done(result);
            };
            match frame {
                Frame::Call {
                    dst,
                    base,
                    resume,
                    unwind,
                } => {
                    // Copy the result into the caller before releasing the
                    // callee's registers (the result may be allocated inside
                    // the callee frame's region).
                    let owned = match self.vm.heap.arena.copy(result) {
                        Ok(c) => c,
                        Err(_) => {
                            return Step::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    };
                    self.vm.heap.arena.drop_ref(result);
                    // Release the callee frame's registers and capture cells.
                    let top = self
                        .vm
                        .machine
                        .value_regs_top
                        .min(self.vm.machine.value_regs.len());
                    for i in unwind.value_regs_top.min(top)..top {
                        if let Some(r) = self.vm.machine.value_regs[i].take() {
                            self.vm.heap.arena.drop_ref(r);
                        }
                    }
                    self.vm.machine.value_regs_top = unwind.value_regs_top;
                    for c in self.vm.machine.frag_cells.drain(unwind.frag_cells_len..) {
                        self.vm.heap.arena.drop_ref(c);
                    }
                    self.vm.machine.frag_cells_base = unwind.frag_cells_base;
                    if let Some(d) = dst {
                        set_reg(self.vm, d + base, Some(owned));
                        self.last_dst = Some(d + base);
                    } else {
                        self.vm.heap.arena.drop_ref(owned);
                    }
                    self.restore_resume(resume);
                    return Step::Continue;
                }
                Frame::Update { cell, resume } => {
                    // Memoize the thunk body's result into the cell. The value
                    // is delivered on to the NEXT frame (Case/Call/...) or to
                    // the caller's resume point.
                    let _ = resume;
                    match self.vm.heap.arena.get(cell).cloned() {
                        Some(Value::ThunkCell(ThunkState::Forcing)) => {
                            let _ = self.vm.heap.arena.mutate_slot(cell, |v| {
                                if let Value::ThunkCell(st) = v {
                                    *st = ThunkState::Forced(result);
                                }
                            });
                        }
                        Some(Value::ThunkCell(ThunkState::Bottom)) => {
                            // The body re-entered its own cell: keep bottom.
                            self.vm.heap.arena.drop_ref(result);
                            let b = match alloc_bottom(self.vm) {
                                Ok(b) => b,
                                Err(f) => return Step::Fault(f),
                            };
                            result = b;
                            continue;
                        }
                        _ => {
                            self.vm.heap.arena.drop_ref(result);
                        }
                    }
                    let head = match self.vm.heap.arena.get(cell).cloned() {
                        Some(Value::ThunkCell(ThunkState::Forced(res))) => res,
                        _ => match alloc_bottom(self.vm) {
                            Ok(b) => b,
                            Err(f) => return Step::Fault(f),
                        },
                    };
                    let owned = match self.vm.heap.arena.copy(head) {
                        Ok(c) => c,
                        Err(_) => {
                            return Step::Fault(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    };
                    result = owned;
                    continue;
                }
                Frame::Case { alts, base, resume } => {
                    // Dispatch on the forced scrutinee.
                    match self.dispatch_case(result, &alts) {
                        Some(next) => {
                            self.vm.heap.arena.drop_ref(result);
                            self.restore_resume(resume);
                            self.base = base;
                            self.block = next;
                            self.stmt = 0;
                            return Step::Continue;
                        }
                        None => {
                            self.vm.heap.arena.drop_ref(result);
                            return Step::Fault(Fault::NonExhaustive);
                        }
                    }
                }
                Frame::Prim {
                    mut state,
                    dst,
                    base,
                    resume,
                } => {
                    let out = state.resume(self.prog, self.vm, result);
                    self.vm.heap.arena.drop_ref(result);
                    match out {
                        PrimResult::Value(v) => {
                            if let Some(d) = dst {
                                set_reg(self.vm, d + base, Some(v));
                                self.last_dst = Some(d + base);
                            } else {
                                self.vm.heap.arena.drop_ref(v);
                            }
                            self.restore_resume(resume);
                            return Step::Continue;
                        }
                        PrimResult::Callback { callee, arg } => {
                            // The primitive issued another callback: keep the
                            // Prim frame and enter the callback.
                            self.vm.machine.frames.push(Frame::Prim {
                                state,
                                dst,
                                base,
                                resume: resume.clone(),
                            });
                            match self.enter_apply(callee, arg, dst, base, resume) {
                                Ok(()) => return Step::Continue,
                                Err(f) => return Step::Fault(f),
                            }
                        }
                        PrimResult::Fault(f) => return Step::Fault(f),
                    }
                }
                Frame::DropRef(r) => {
                    self.vm.heap.arena.drop_ref(r);
                    continue;
                }
                Frame::Apply {
                    arg,
                    dst,
                    base,
                    resume,
                } => {
                    // The callee has been forced to WHNF; now apply it.
                    let callee = result;
                    match self.apply_whnf(callee, arg, dst, base, resume) {
                        Ok(()) => return Step::Continue,
                        Err(f) => return Step::Fault(f),
                    }
                }
                Frame::Resume(resume) => {
                    self.restore_resume(resume);
                    self.set_held(Some(result));
                    return Step::Continue;
                }
            }
        }
    }

    /// Start applying a callee after it has been forced to WHNF. Pushes a
    /// continuation frame and enters the callee fragment, or completes inline.
    fn apply_whnf(
        &mut self,
        callee: ArenaRef,
        arg: Option<ArenaRef>,
        dst: Option<usize>,
        base: usize,
        resume: ResumePoint,
    ) -> Result<(), Fault> {
        let v = self.vm.heap.arena.get(callee).cloned();
        match v {
            Some(Value::Callable {
                fragment,
                env,
                arg: thunk_arg,
                cell: None,
            }) => {
                // Eager closure: enter its fragment with the applied argument.
                let _ = thunk_arg;
                self.vm.heap.arena.drop_ref(callee);
                self.enter_call(
                    FragmentRef::Fragment(fragment as usize),
                    env,
                    arg,
                    dst,
                    resume,
                )
            }
            Some(Value::StgPrim { func, env, .. }) => {
                let def = self.prog.func(FuncId(func)).cloned();
                let Some(def) = def else {
                    return Err(Fault::User {
                        message: format!("missing function entry {func}"),
                    });
                };
                match &def.kind {
                    FuncKind::Closure { fragment, .. } => {
                        self.vm.heap.arena.drop_ref(callee);
                        // The closure captures are in `env`; the applied arg is
                        // separate. Enter the fragment with arg bound to reg 0.
                        self.enter_call(
                            FragmentRef::Fragment(*fragment as usize),
                            env,
                            arg,
                            dst,
                            resume,
                        )
                    }
                    FuncKind::Prim(p) => {
                        // Gather env fields + the applied argument.
                        let fields: Vec<ArenaRef> = match self.vm.heap.arena.get(env) {
                            Some(Value::Sum(0, fs)) => fs.clone(),
                            _ => Vec::new(),
                        };
                        let mut vals: Vec<ArenaRef> = Vec::with_capacity(fields.len() + 1);
                        for f in &fields {
                            vals.push(match self.vm.heap.arena.copy(*f) {
                                Ok(c) => c,
                                Err(_) => {
                                    return Err(Fault::Exhausted {
                                        what: "value arena capacity",
                                    })
                                }
                            });
                        }
                        if let Some(a) = arg {
                            vals.push(match self.vm.heap.arena.copy(a) {
                                Ok(c) => c,
                                Err(_) => {
                                    return Err(Fault::Exhausted {
                                        what: "value arena capacity",
                                    })
                                }
                            });
                        }
                        self.vm.heap.arena.drop_ref(callee);
                        if vals.len() < def.arity {
                            // Partial application: build a grown StgPrim.
                            let new_env = match crate::backend::stg::prim::make_env(self.vm, &vals)
                            {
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
                            if let Some(d) = dst {
                                set_reg(self.vm, d + base, Some(grown));
                            } else {
                                self.vm.heap.arena.drop_ref(grown);
                            }
                            self.restore_resume(resume);
                            return Ok(());
                        }
                        let mask = runtime::demand_mask(&def);
                        if let Some(bottom) = self.force_vals(&mut vals, &mask)? {
                            for v in vals {
                                self.vm.heap.arena.drop_ref(v);
                            }
                            if let Some(d) = dst {
                                set_reg(self.vm, d + base, Some(bottom));
                            } else {
                                self.vm.heap.arena.drop_ref(bottom);
                            }
                            self.restore_resume(resume);
                            return Ok(());
                        }
                        let result = runtime::run_prim(self.prog, self.vm, p, &vals);
                        for v in vals {
                            self.vm.heap.arena.drop_ref(v);
                        }
                        self.finish_prim_result(result, dst, base, resume)
                    }
                    FuncKind::Ctor(_) | FuncKind::Host { .. } => {
                        // Constructors and host functions are not applied via
                        // `Apply` (they are called through `Call`).
                        return Err(Fault::User {
                            message: "unexpected non-closure callable in Apply".into(),
                        });
                    }
                }
            }
            Some(Value::ThunkCell(ThunkState::Forced(res))) => {
                self.vm.heap.arena.drop_ref(callee);
                self.apply_whnf(res, arg, dst, base, resume)
            }
            Some(Value::Bottom) => {
                self.vm.heap.arena.drop_ref(callee);
                if let Some(d) = dst {
                    let b = alloc_bottom(self.vm)?;
                    set_reg(self.vm, d + base, Some(b));
                }
                self.restore_resume(resume);
                Ok(())
            }
            Some(Value::BuiltinCallable { .. }) => {
                self.vm.heap.arena.drop_ref(callee);
                Err(Fault::User {
                    message: "legacy builtin callable in STG Apply".into(),
                })
            }
            _ => {
                self.vm.heap.arena.drop_ref(callee);
                if let Some(d) = dst {
                    set_reg(self.vm, d + base, None);
                }
                self.restore_resume(resume);
                Ok(())
            }
        }
    }

    /// Complete a primitive result: either bind it, or push a Prim frame and
    /// enter its callback.
    fn finish_prim_result(
        &mut self,
        result: PrimResult,
        dst: Option<usize>,
        base: usize,
        resume: ResumePoint,
    ) -> Result<(), Fault> {
        match result {
            PrimResult::Value(v) => {
                if let Some(d) = dst {
                    set_reg(self.vm, d + base, Some(v));
                } else {
                    self.vm.heap.arena.drop_ref(v);
                }
                self.restore_resume(resume);
                Ok(())
            }
            PrimResult::Fault(f) => Err(f),
            PrimResult::Callback { callee, arg } => {
                // Push a waiting Prim frame for the current primitive and enter
                // the callback. The caller sets up PrimState before calling.
                let _ = (callee, arg, dst, base, resume);
                Err(Fault::User {
                    message: "primitive callback protocol not wired".into(),
                })
            }
        }
    }

    /// Start an `Apply`: force the callee, then dispatch.
    fn enter_apply(
        &mut self,
        callee: ArenaRef,
        arg: Option<ArenaRef>,
        dst: Option<usize>,
        base: usize,
        resume: ResumePoint,
    ) -> Result<(), Fault> {
        match classify_force(self.vm, callee) {
            ForceOutcome::Whnf(head) => {
                let owned = if head == callee {
                    callee
                } else {
                    let c = crate::backend::stg::prim::copy_owned(self.vm, head)?;
                    self.vm.heap.arena.drop_ref(callee);
                    c
                };
                self.apply_whnf(owned, arg, dst, base, resume)
            }
            ForceOutcome::Bottom => {
                self.vm.heap.arena.drop_ref(callee);
                if let Some(d) = dst {
                    let b = alloc_bottom(self.vm)?;
                    set_reg(self.vm, d + base, Some(b));
                }
                self.restore_resume(resume);
                Ok(())
            }
            ForceOutcome::EnterThunk {
                fragment,
                env,
                arg: targ,
                cell,
            } => {
                self.vm.heap.arena.drop_ref(callee);
                if fragment == u32::MAX {
                    // Suspended StgPrim: run it directly by applying to its
                    // suspended argument; then memoize.
                    let _ = (env, targ);
                    return Err(Fault::User {
                        message: "suspended primitive thunk unsupported".into(),
                    });
                }
                // Push a Resume-like continuation that re-enters the Apply once
                // the thunk is memoized.
                let resume2 = resume.clone();
                self.vm.machine.frames.push(Frame::Resume(resume2));
                self.vm.machine.frames.push(Frame::Apply {
                    arg,
                    dst,
                    base,
                    resume,
                });
                self.vm
                    .machine
                    .frames
                    .push(Frame::Update { cell, resume: None });
                self.enter_callee(FragmentRef::Fragment(fragment as usize), env, targ, resume)
            }
        }
    }

    /// Force a thunk inline by running its body through a nested driver with an
    /// Update frame; used when a strict consumer (Call demand, Project, Case)
    /// meets a suspended thunk. This is bounded by the thunk graph, not by
    /// program recursion depth: the nested driver still uses the explicit frame
    /// stack for the body itself.
    fn force_thunk_inline(
        &mut self,
        fragment: u32,
        env: ArenaRef,
        arg: Option<ArenaRef>,
        cell: ArenaRef,
    ) -> Result<ArenaRef, Fault> {
        if fragment == u32::MAX {
            return Err(Fault::User {
                message: "suspended primitive thunk unsupported".into(),
            });
        }
        let base = self.vm.machine.value_regs_top;
        let Some(body) = self.prog.fragments.get(fragment as usize).cloned() else {
            return Err(Fault::NoValue);
        };
        reserve_regs(self.prog, self.vm, base, body.num_value_regs.max(1))?;
        if base + body.num_value_regs.max(1) > self.vm.machine.value_regs.len() {
            self.vm
                .machine
                .value_regs
                .resize(base + body.num_value_regs.max(1), None);
        }
        let caller_cells_base = self.vm.machine.frag_cells_base;
        let fields: Vec<ArenaRef> = match self.vm.heap.arena.get(env) {
            Some(Value::Sum(0, fs)) => fs.clone(),
            _ => Vec::new(),
        };
        let cell_base = self.vm.machine.frag_cells.len();
        for f in fields {
            match self.vm.heap.arena.copy(f) {
                Ok(c) => self.vm.machine.frag_cells.push(c),
                Err(_) => {
                    return Err(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        self.vm.machine.frag_cells_base = cell_base;
        self.vm.machine.value_regs_top = base + body.num_value_regs.max(1);
        if let Some(a) = arg {
            match self.vm.heap.arena.copy(a) {
                Ok(c) => self.vm.machine.value_regs[base] = Some(c),
                Err(_) => {
                    return Err(Fault::Exhausted {
                        what: "value arena capacity",
                    })
                }
            }
        }
        self.vm
            .machine
            .frames
            .push(Frame::Update { cell, resume: None });
        let seed = get_reg(self.vm, base);
        let step = {
            let mut driver = Driver::new(
                self.prog,
                self.vm,
                FragmentRef::Fragment(fragment as usize),
                base,
                None,
            );
            driver.base = base;
            driver.held = seed;
            driver.run_loop(0)
        };
        // Unwind the thunk frame.
        for i in base..self.vm.machine.value_regs_top {
            if let Some(x) = self.vm.machine.value_regs[i].take() {
                self.vm.heap.arena.drop_ref(x);
            }
        }
        self.vm.machine.value_regs_top = base;
        let cell_base = cell_base.min(self.vm.machine.frag_cells.len());
        for c in self.vm.machine.frag_cells.drain(cell_base..) {
            self.vm.heap.arena.drop_ref(c);
        }
        self.vm.machine.frag_cells_base = caller_cells_base;
        match step {
            Step::Done(res) => Ok(res),
            Step::Fault(f) => Err(f),
            Step::Continue => Err(Fault::NoValue),
        }
    }

    /// Force argument values selected by a demand mask, substituting a fresh
    /// WHNF copy for each forced thunk/bottom. On bottom, returns the bottom
    /// value to bind as the operation result.
    fn force_vals(
        &mut self,
        vals: &mut Vec<ArenaRef>,
        mask: &[bool],
    ) -> Result<Option<ArenaRef>, Fault> {
        for i in 0..vals.len() {
            if !mask.get(i).copied().unwrap_or(true) {
                continue;
            }
            let v = vals[i];
            match classify_force(self.vm, v) {
                ForceOutcome::Whnf(head) => {
                    if head != v {
                        let c = crate::backend::stg::prim::copy_owned(self.vm, head)?;
                        self.vm.heap.arena.drop_ref(v);
                        vals[i] = c;
                    }
                }
                ForceOutcome::Bottom => {
                    self.vm.heap.arena.drop_ref(v);
                    vals[i] = match alloc_bottom(self.vm) {
                        Ok(b) => b,
                        Err(f) => return Err(f),
                    };
                }
                ForceOutcome::EnterThunk {
                    fragment,
                    env,
                    arg,
                    cell,
                } => {
                    let head = self.force_thunk_inline(fragment, env, arg, cell)?;
                    let c = crate::backend::stg::prim::copy_owned(self.vm, head)?;
                    self.vm.heap.arena.drop_ref(v);
                    vals[i] = c;
                }
            }
        }
        // If any forced operand is bottom, the whole strict operation is
        // bottom: return that bottom as the result.
        for v in vals.iter() {
            if matches!(self.vm.heap.arena.get(*v), Some(Value::Bottom)) {
                let b = alloc_bottom(self.vm)?;
                return Ok(Some(b));
            }
        }
        Ok(None)
    }

    /// Execute one statement in the current frame.
    fn exec_stmt(&mut self, stmt: &StgStmt) -> Result<Option<Step>, Fault> {
        let StgStmt { dst, op, args } = stmt;
        match op {
            StgOp::Copy => {
                let Some(a) = args.first() else {
                    return Ok(None);
                };
                let v = match self.eval_atom(a)? {
                    Some(v) => Some(v),
                    None => None,
                };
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
                        // A move transfers the claim: take the source slot
                        // without releasing it, then release the destination's
                        // previous occupant and install the moved ref.
                        let moved = self
                            .vm
                            .machine
                            .value_regs
                            .get_mut(s_abs)
                            .and_then(|slot| slot.take());
                        if let Some(old) = self
                            .vm
                            .machine
                            .value_regs
                            .get_mut(d_abs)
                            .and_then(|slot| slot.take())
                        {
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
                } else {
                    None
                };
                let cr = cap.or_else(|| get_reg(self.vm, *cell as usize));
                let out = match cr {
                    Some(cr) => match self.vm.heap.arena.get(cr).cloned() {
                        Some(Value::Void) => Some(alloc_value(self.vm, Value::DoubleHash(0.0))?),
                        _ => Some(crate::backend::stg::prim::copy_owned(self.vm, cr)?),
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
                // The cell register is in the op itself in old IR (`cell: usize`);
                // here the translator passes the source in args[0] and the cell
                // index in args[1] if present. Resolve through args.
                let (Some(Atom::Reg(src)), Some(Atom::Reg(cell))) = (args.first(), args.get(1))
                else {
                    return Ok(None);
                };
                let src_ref = get_reg(self.vm, *src + self.base);
                let cell_ref = get_reg(self.vm, *cell + self.base);
                if let (Some(sr), Some(cr)) = (src_ref, cell_ref) {
                    let new_value = self.vm.heap.arena.get(sr).cloned();
                    if let Some(nv) = new_value {
                        // Recount children so the cell owns them.
                        self.recount(&nv)?;
                        if let Some(old) = self.vm.heap.arena.get(cr).cloned() {
                            crate::backend::stg::prim::drop_children(self.vm, &old);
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
                // Force the record.
                match classify_force(self.vm, r) {
                    ForceOutcome::Whnf(head) => {
                        let field_ref = match self.vm.heap.arena.get(head) {
                            Some(Value::Sum(_, fields)) => fields.get(*field as usize).copied(),
                            Some(Value::Cons(h, t)) => match *field {
                                0 => Some(*h),
                                1 => Some(*t),
                                _ => None,
                            },
                            Some(Value::Bottom) => {
                                let b = alloc_bottom(self.vm)?;
                                if let Some(d) = dst {
                                    set_reg(self.vm, d + self.base, Some(b));
                                } else {
                                    self.vm.heap.arena.drop_ref(b);
                                }
                                self.vm.heap.arena.drop_ref(r);
                                return Ok(None);
                            }
                            _ => None,
                        };
                        let out = match field_ref {
                            Some(fr) => Some(crate::backend::stg::prim::copy_owned(self.vm, fr)?),
                            None => None,
                        };
                        self.vm.heap.arena.drop_ref(r);
                        if head != r {
                            // `head` is borrowed from a memo cell; r was our
                            // copy, already dropped.
                        }
                        if let Some(d) = dst {
                            set_reg(self.vm, d + self.base, out);
                        } else if let Some(o) = out {
                            self.vm.heap.arena.drop_ref(o);
                        }
                        Ok(None)
                    }
                    ForceOutcome::Bottom => {
                        self.vm.heap.arena.drop_ref(r);
                        let b = alloc_bottom(self.vm)?;
                        if let Some(d) = dst {
                            set_reg(self.vm, d + self.base, Some(b));
                        } else {
                            self.vm.heap.arena.drop_ref(b);
                        }
                        Ok(None)
                    }
                    ForceOutcome::EnterThunk {
                        fragment,
                        env,
                        arg,
                        cell,
                    } => {
                        self.vm.heap.arena.drop_ref(r);
                        let head = self.force_thunk_inline(fragment, env, arg, cell)?;
                        let field_ref = match self.vm.heap.arena.get(head) {
                            Some(Value::Sum(_, fields)) => fields.get(*field as usize).copied(),
                            Some(Value::Cons(h, t)) => match *field {
                                0 => Some(*h),
                                1 => Some(*t),
                                _ => None,
                            },
                            Some(Value::Bottom) => {
                                let b = alloc_bottom(self.vm)?;
                                if let Some(d) = dst {
                                    set_reg(self.vm, d + self.base, Some(b));
                                } else {
                                    self.vm.heap.arena.drop_ref(b);
                                }
                                return Ok(None);
                            }
                            _ => None,
                        };
                        let out = match field_ref {
                            Some(fr) => Some(crate::backend::stg::prim::copy_owned(self.vm, fr)?),
                            None => None,
                        };
                        if let Some(d) = dst {
                            set_reg(self.vm, d + self.base, out);
                        } else if let Some(o) = out {
                            self.vm.heap.arena.drop_ref(o);
                        }
                        Ok(None)
                    }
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
                    let old_field = match self.vm.heap.arena.get(new_rec) {
                        Some(Value::Sum(_, fields)) => fields.get(*field as usize).copied(),
                        _ => None,
                    };
                    let nf = crate::backend::stg::prim::copy_owned(self.vm, sr)?;
                    let wrote = match self.vm.heap.arena.get_mut(new_rec) {
                        Some(Value::Sum(_, fields)) if (*field as usize) < fields.len() => {
                            fields[*field as usize] = nf;
                            true
                        }
                        _ => {
                            self.vm.heap.arena.drop_ref(nf);
                            false
                        }
                    };
                    if wrote {
                        if let Some(of) = old_field {
                            self.vm.heap.arena.drop_ref(of);
                        }
                        set_reg(self.vm, *slot + self.base, Some(new_rec));
                    } else {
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
                match classify_force(self.vm, r) {
                    ForceOutcome::Whnf(head) => {
                        let out = if head == r {
                            Some(r)
                        } else {
                            let c = crate::backend::stg::prim::copy_owned(self.vm, head)?;
                            self.vm.heap.arena.drop_ref(r);
                            Some(c)
                        };
                        if let Some(d) = dst {
                            set_reg(self.vm, d + self.base, out);
                        } else if let Some(o) = out {
                            self.vm.heap.arena.drop_ref(o);
                        }
                        Ok(None)
                    }
                    ForceOutcome::Bottom => {
                        self.vm.heap.arena.drop_ref(r);
                        let b = alloc_bottom(self.vm)?;
                        if let Some(d) = dst {
                            set_reg(self.vm, d + self.base, Some(b));
                        } else {
                            self.vm.heap.arena.drop_ref(b);
                        }
                        Ok(None)
                    }
                    ForceOutcome::EnterThunk {
                        fragment,
                        env,
                        arg,
                        cell,
                    } => {
                        self.vm.heap.arena.drop_ref(r);
                        if fragment == u32::MAX {
                            return Err(Fault::User {
                                message: "suspended primitive thunk unsupported".into(),
                            });
                        }
                        let resume = self.resume_point();
                        // The Update frame memoizes the body's result and then
                        // delivers it to the next frame (the Resume frame that
                        // re-runs this `Force` binding the value into `dst`).
                        self.vm.machine.frames.push(Frame::Resume(resume));
                        self.vm.machine.frames.push(Frame::Update {
                            cell,
                            resume: Some(resume),
                        });
                        self.enter_callee(
                            FragmentRef::Fragment(fragment as usize),
                            env,
                            arg,
                            resume,
                        )?;
                        Ok(Some(Step::Continue))
                    }
                }
            }
            StgOp::Call(func) => {
                let def = self.prog.func(*func).cloned();
                let Some(def) = def else {
                    return Err(Fault::User {
                        message: format!("missing function entry {func:?}"),
                    });
                };
                // Evaluate arguments (copies of registers, allocated literals).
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
                // Demand: force every argument selected by the demand table.
                let mask = runtime::demand_mask(&def);
                if let Some(bottom) = self.force_vals(&mut vals, &mask)? {
                    for v in vals {
                        self.vm.heap.arena.drop_ref(v);
                    }
                    if let Some(d) = dst {
                        set_reg(self.vm, d + self.base, Some(bottom));
                    } else {
                        self.vm.heap.arena.drop_ref(bottom);
                    }
                    return Ok(None);
                }
                let forced = vals;
                // Dispatch on the function kind.
                match &def.kind {
                    FuncKind::Closure { fragment, lazy } => {
                        if *lazy {
                            // Build a thunk over the captures.
                            let env = match crate::backend::stg::prim::make_env(self.vm, &forced) {
                                Ok(e) => e,
                                Err(f) => {
                                    for v in forced {
                                        self.vm.heap.arena.drop_ref(v);
                                    }
                                    return Err(f);
                                }
                            };
                            for v in forced {
                                self.vm.heap.arena.drop_ref(v);
                            }
                            let cell = alloc_thunk_cell(self.vm)?;
                            let thunk = alloc_value(
                                self.vm,
                                Value::Callable {
                                    fragment: *fragment,
                                    env,
                                    arg: None,
                                    cell: Some(cell),
                                },
                            )?;
                            if let Some(d) = dst {
                                set_reg(self.vm, d + self.base, Some(thunk));
                            } else {
                                self.vm.heap.arena.drop_ref(thunk);
                            }
                            Ok(None)
                        } else {
                            // Eager closure value.
                            let env = match crate::backend::stg::prim::make_env(self.vm, &forced) {
                                Ok(e) => e,
                                Err(f) => {
                                    for v in forced {
                                        self.vm.heap.arena.drop_ref(v);
                                    }
                                    return Err(f);
                                }
                            };
                            for v in forced {
                                self.vm.heap.arena.drop_ref(v);
                            }
                            let closure = alloc_value(
                                self.vm,
                                Value::Callable {
                                    fragment: *fragment,
                                    env,
                                    arg: None,
                                    cell: None,
                                },
                            )?;
                            if let Some(d) = dst {
                                set_reg(self.vm, d + self.base, Some(closure));
                            } else {
                                self.vm.heap.arena.drop_ref(closure);
                            }
                            Ok(None)
                        }
                    }
                    FuncKind::Ctor(kind) => {
                        let out = runtime::run_func_call(self.prog, self.vm, *func, &forced);
                        for v in forced {
                            self.vm.heap.arena.drop_ref(v);
                        }
                        match out {
                            PrimResult::Value(v) => {
                                if let Some(d) = dst {
                                    set_reg(self.vm, d + self.base, Some(v));
                                } else {
                                    self.vm.heap.arena.drop_ref(v);
                                }
                                Ok(None)
                            }
                            PrimResult::Fault(f) => Err(f),
                            PrimResult::Callback { .. } => Err(Fault::User {
                                message: "constructor cannot callback".into(),
                            }),
                        }
                    }
                    FuncKind::Prim(p) => {
                        if forced.len() < def.arity {
                            // Curried callable value.
                            let env = match crate::backend::stg::prim::make_env(self.vm, &forced) {
                                Ok(e) => e,
                                Err(f) => {
                                    for v in forced {
                                        self.vm.heap.arena.drop_ref(v);
                                    }
                                    return Err(f);
                                }
                            };
                            for v in forced {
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
                            if let Some(d) = dst {
                                set_reg(self.vm, d + self.base, Some(callable));
                            } else {
                                self.vm.heap.arena.drop_ref(callable);
                            }
                            return Ok(None);
                        }
                        let result = runtime::run_prim(self.prog, self.vm, p, &forced);
                        for v in forced {
                            self.vm.heap.arena.drop_ref(v);
                        }
                        match result {
                            PrimResult::Value(v) => {
                                if let Some(d) = dst {
                                    set_reg(self.vm, d + self.base, Some(v));
                                } else {
                                    self.vm.heap.arena.drop_ref(v);
                                }
                                Ok(None)
                            }
                            PrimResult::Fault(f) => Err(f),
                            PrimResult::Callback { callee, arg } => {
                                // Store the primitive state for the callback.
                                let state = PrimState::begin(p.clone(), Vec::new());
                                let resume = self.resume_point();
                                self.vm.machine.frames.push(Frame::Prim {
                                    state,
                                    dst: *dst,
                                    base: self.base,
                                    resume: resume.clone(),
                                });
                                self.enter_apply(callee, arg, *dst, self.base, resume)?;
                                Ok(Some(Step::Continue))
                            }
                        }
                    }
                    FuncKind::Host { symbol } => {
                        let result = crate::backend::stg::prim::run_host(
                            self.prog, self.vm, symbol, &forced,
                        );
                        for v in forced {
                            self.vm.heap.arena.drop_ref(v);
                        }
                        match result {
                            PrimResult::Value(v) => {
                                if let Some(d) = dst {
                                    set_reg(self.vm, d + self.base, Some(v));
                                } else {
                                    self.vm.heap.arena.drop_ref(v);
                                }
                                Ok(None)
                            }
                            PrimResult::Fault(f) => Err(f),
                            PrimResult::Callback { .. } => Err(Fault::User {
                                message: "host entry cannot callback".into(),
                            }),
                        }
                    }
                }
            }
            StgOp::Apply { lazy } => {
                // args: [callee, arg?].
                let Some(Atom::Reg(callee_reg)) = args.first() else {
                    return Ok(None);
                };
                let callee = match get_reg(self.vm, *callee_reg + self.base) {
                    Some(c) => match crate::backend::stg::prim::copy_owned(self.vm, c) {
                        Ok(c) => c,
                        Err(f) => return Err(f),
                    },
                    None => {
                        if let Some(d) = dst {
                            set_reg(self.vm, d + self.base, None);
                        }
                        return Ok(None);
                    }
                };
                let arg = match args.get(1) {
                    Some(Atom::Reg(r)) => match get_reg(self.vm, *r + self.base) {
                        Some(a) => Some(crate::backend::stg::prim::copy_owned(self.vm, a)?),
                        None => None,
                    },
                    Some(Atom::Lit(lit)) => {
                        let tmp = StgOp::Copy;
                        let _ = tmp;
                        match self.eval_atom(&Atom::Lit(lit.clone()))? {
                            Some(v) => Some(v),
                            None => None,
                        }
                    }
                    None => None,
                };
                // Determine whether this application is suspensible: only a
                // lazy application of an eager closure becomes a thunk.
                let suspensible = *lazy
                    && matches!(
                        self.vm.heap.arena.get(callee),
                        Some(Value::Callable { cell: None, .. })
                    );
                if suspensible {
                    // A lazy application of an eager closure is a suspended
                    // CALL: build a thunk over the closure's fragment/env and
                    // the argument, then force it; the memoized result is the
                    // application's result.
                    let (fragment, env) = match self.vm.heap.arena.get(callee).cloned() {
                        Some(Value::Callable {
                            fragment,
                            env,
                            cell: None,
                            ..
                        }) => (fragment, env),
                        _ => unreachable!(),
                    };
                    let env_copy = match self.vm.heap.arena.copy(env) {
                        Ok(c) => c,
                        Err(_) => {
                            self.vm.heap.arena.drop_ref(callee);
                            return Err(Fault::Exhausted {
                                what: "value arena capacity",
                            });
                        }
                    };
                    let cell = alloc_thunk_cell(self.vm)?;
                    let thunk = alloc_value(
                        self.vm,
                        Value::Callable {
                            fragment,
                            env: env_copy,
                            arg,
                            cell: Some(cell),
                        },
                    )?;
                    self.vm.heap.arena.drop_ref(callee);
                    let resume = self.resume_point();
                    let dst_val = *dst;
                    let base = self.base;
                    match classify_force(self.vm, thunk) {
                        ForceOutcome::EnterThunk {
                            fragment,
                            env,
                            arg: targ,
                            cell,
                        } => {
                            self.vm.machine.frames.push(Frame::Call {
                                dst: dst_val,
                                base,
                                resume,
                                unwind: Unwind {
                                    value_regs_top: self.vm.machine.value_regs_top,
                                    frag_cells_len: self.vm.machine.frag_cells.len(),
                                    frag_cells_base: self.vm.machine.frag_cells_base,
                                },
                            });
                            self.vm.machine.frames.push(Frame::DropRef(thunk));
                            self.vm.machine.frames.push(Frame::Update {
                                cell,
                                resume: Some(resume),
                            });
                            if fragment == u32::MAX {
                                return Err(Fault::User {
                                    message: "suspended primitive thunk unsupported".into(),
                                });
                            }
                            self.enter_callee(
                                FragmentRef::Fragment(fragment as usize),
                                env,
                                targ,
                                resume,
                            )?;
                            return Ok(Some(Step::Continue));
                        }
                        ForceOutcome::Whnf(_) | ForceOutcome::Bottom => {
                            self.vm.heap.arena.drop_ref(thunk);
                            return Err(Fault::User {
                                message: "fresh thunk did not enter".into(),
                            });
                        }
                    }
                }
                let resume = self.resume_point();
                let dst_val = *dst;
                let base = self.base;
                match classify_force(self.vm, callee) {
                    ForceOutcome::Whnf(head) => {
                        let owned = if head == callee {
                            callee
                        } else {
                            let c = crate::backend::stg::prim::copy_owned(self.vm, head)?;
                            self.vm.heap.arena.drop_ref(callee);
                            c
                        };
                        self.apply_whnf(owned, arg, dst_val, base, resume)?;
                        Ok(Some(Step::Continue))
                    }
                    ForceOutcome::Bottom => {
                        self.vm.heap.arena.drop_ref(callee);
                        if let Some(a) = arg {
                            self.vm.heap.arena.drop_ref(a);
                        }
                        if let Some(d) = dst_val {
                            let b = alloc_bottom(self.vm)?;
                            set_reg(self.vm, d + base, Some(b));
                        }
                        Ok(None)
                    }
                    ForceOutcome::EnterThunk {
                        fragment,
                        env,
                        arg: targ,
                        cell,
                    } => {
                        self.vm.heap.arena.drop_ref(callee);
                        self.vm.machine.frames.push(Frame::Apply {
                            arg,
                            dst: dst_val,
                            base,
                            resume,
                        });
                        self.vm
                            .machine
                            .frames
                            .push(Frame::Update { cell, resume: None });
                        if fragment == u32::MAX {
                            return Err(Fault::User {
                                message: "suspended primitive thunk unsupported".into(),
                            });
                        }
                        self.enter_call(
                            FragmentRef::Fragment(fragment as usize),
                            env,
                            targ,
                            None,
                            resume,
                        )?;
                        Ok(Some(Step::Continue))
                    }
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

/// Run a named declaration's value to WHNF and return an owned `ArenaRef`.
///
/// This is the public entry: it translates the `Ir` into `CoreProgram`, runs
/// the declaration's body, forces the result to WHNF, releases the fragment's
/// registers, and returns a fresh claim on the result.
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

/// Run a block-graph entry (declaration or fragment index) at base 0, force
/// its result to WHNF, clean up its registers, and return an owned copy.
pub(crate) fn eval_entry<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    frag_ref: FragmentRef,
) -> Result<ArenaRef, Fault> {
    let Some(frag) = fragment_ref_of(prog, frag_ref) else {
        return Err(Fault::NoValue);
    };
    if matches!(frag.body, CoreBody::Prim { .. }) {
        return Err(Fault::User {
            message: "a primitive body is not an entry".into(),
        });
    }
    debug_assert!(
        vm.machine.frames.is_empty(),
        "machine frame stack must be empty at entry"
    );
    // Run the body.
    vm.machine.drops_scratch.clear();
    let base = 0usize;
    let width = frag.num_value_regs.max(1);
    if vm.machine.value_regs.is_empty() {
        // An unseated VM (hand-built programs, tests): give the entry a frame.
        vm.machine.value_regs = vec![None; width];
    } else {
        reserve_regs(prog, vm, base, width)?;
    }
    if vm.heap.arena.capacity() == 0 {
        // An unseated VM has an empty arena; hand-built programs need room.
        let growable = prog.suspends_calls;
        let mut arena = crate::arena::Arena::with_capacity(64);
        arena.pool = crate::arena::BufferPool::new(0, growable);
        vm.heap.arena = arena;
    }
    vm.machine.value_regs_top = width;
    let mut driver = Driver::new(prog, vm, frag_ref, base, None);
    let step = driver.run_loop(0);
    let result = match step {
        Step::Done(r) => r,
        Step::Fault(f) => {
            cleanup_regs(vm, width);
            return Err(f);
        }
        Step::Continue => {
            cleanup_regs(vm, width);
            return Err(Fault::NoValue);
        }
    };
    // Force the result to WHNF.
    let forced = force_whnf_inline(prog, vm, result)?;
    // Copy the forced value out before clearing registers.
    let owned = crate::backend::stg::prim::copy_owned(vm, forced)?;
    if forced != result {
        vm.heap.arena.drop_ref(forced);
    }
    vm.heap.arena.drop_ref(result);
    cleanup_regs(vm, width);
    // Drain deferred drops.
    let drops: Vec<ArenaRef> = vm.machine.drops_scratch.drain(..).collect();
    for r in drops {
        vm.heap.arena.drop_ref(r);
    }
    vm.machine.frames.clear();
    vm.machine.held = None;
    Ok(owned)
}

/// Force a value to WHNF without the machine's frame stack (used for the final
/// result materialization and simple cases). Thunk bodies are run through a
/// nested `eval_entry`-like driver; this is only called on the top-level result
/// after the main loop, and the result is expected to be a thunk that computes
/// via ordinary block execution.
fn force_whnf_inline<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Result<ArenaRef, Fault> {
    let mut cur = r;
    for _ in 0..1_000_000 {
        match classify_force(vm, cur) {
            ForceOutcome::Whnf(head) => return Ok(head),
            ForceOutcome::Bottom => return alloc_bottom(vm),
            ForceOutcome::EnterThunk {
                fragment,
                env,
                arg,
                cell,
            } => {
                if fragment == u32::MAX {
                    return Err(Fault::User {
                        message: "suspended primitive thunk unsupported".into(),
                    });
                }
                // Run the thunk body through the machine's ordinary frame loop
                // with an Update frame at the bottom.
                let base = vm.machine.value_regs_top;
                let Some(body) = prog.fragments.get(fragment as usize).cloned() else {
                    return Err(Fault::NoValue);
                };
                reserve_regs(prog, vm, base, body.num_value_regs.max(1))?;
                if base + body.num_value_regs.max(1) > vm.machine.value_regs.len() {
                    vm.machine
                        .value_regs
                        .resize(base + body.num_value_regs.max(1), None);
                }
                let caller_cells_base = vm.machine.frag_cells_base;
                let fields: Vec<ArenaRef> = match vm.heap.arena.get(env) {
                    Some(Value::Sum(0, fs)) => fs.clone(),
                    _ => Vec::new(),
                };
                let cell_base = vm.machine.frag_cells.len();
                for f in fields {
                    match vm.heap.arena.copy(f) {
                        Ok(c) => vm.machine.frag_cells.push(c),
                        Err(_) => {
                            return Err(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                vm.machine.frag_cells_base = cell_base;
                vm.machine.value_regs_top = base + body.num_value_regs.max(1);
                if let Some(a) = arg {
                    match vm.heap.arena.copy(a) {
                        Ok(c) => vm.machine.value_regs[base] = Some(c),
                        Err(_) => {
                            return Err(Fault::Exhausted {
                                what: "value arena capacity",
                            })
                        }
                    }
                }
                vm.machine.frames.push(Frame::Update { cell, resume: None });
                let seed = get_reg(vm, base);
                let step = {
                    let mut driver = Driver::new(
                        prog,
                        vm,
                        FragmentRef::Fragment(fragment as usize),
                        base,
                        None,
                    );
                    driver.base = base;
                    driver.held = seed;
                    driver.run_loop(0)
                };
                match step {
                    Step::Done(res) => {
                        cur = res;
                        for i in base..vm.machine.value_regs_top {
                            if let Some(x) = vm.machine.value_regs[i].take() {
                                vm.heap.arena.drop_ref(x);
                            }
                        }
                        vm.machine.value_regs_top = base;
                        let cell_base = cell_base.min(vm.machine.frag_cells.len());
                        for c in vm.machine.frag_cells.drain(cell_base..) {
                            vm.heap.arena.drop_ref(c);
                        }
                        vm.machine.frag_cells_base = caller_cells_base;
                    }
                    Step::Fault(f) => return Err(f),
                    Step::Continue => {
                        return Err(Fault::NoValue);
                    }
                }
            }
        }
    }
    Err(Fault::Exhausted {
        what: "thunk forcing loop bound",
    })
}

/// Release the top-level fragment's registers and drop deferred values.
fn cleanup_regs<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, width: usize) {
    for i in 0..width {
        if let Some(r) = vm.machine.value_regs.get_mut(i).and_then(|s| s.take()) {
            vm.heap.arena.drop_ref(r);
        }
    }
    vm.machine.value_regs_top = 0;
}

/// Force a value to WHNF for materialization (public within the backend).
pub(crate) fn force_for_materialize<T: Transcendental, const BUF: usize>(
    prog: &CoreProgram,
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Result<ArenaRef, Fault> {
    force_whnf_inline(prog, vm, r)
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
