//! IR evaluator: the block-only executor.

use num_bigint::{BigInt, BigUint};
use num_rational::BigRational;
use num_traits::{ToPrimitive, Zero};
use rill_core::math::vector::ScalarVector4;
use rill_core::math::Transcendental;
use rill_core::traits::ProcessError;

use crate::arena::{Arena, ArenaRef, ThunkState, Value};
use crate::ir::{
    Alt, Atom, BinArith, CmpOp, Fault, FragmentIr, Ir, Lit, Op, Rhs, Stmt, Term, UnOp, ValueBlock,
    ValueBuiltinOp,
};
use crate::program::{StCell, StreamHandle, WorldState, STREAM_HANDLE_TAG, WORLD_TOKEN};

pub(crate) fn param_to_f64(pv: &rill_core::traits::ParamValue) -> f64 {
    match pv {
        rill_core::traits::ParamValue::Float(v) => *v as f64,
        rill_core::traits::ParamValue::Int(v) => *v as f64,
        _ => 0.0,
    }
}

/// The runtime value of the parameter declared at `idx` in
/// [`Ir::params`](crate::ir::Ir::params), resolved **by name**: the IR keeps a
/// positional declaration table (name, default, range), but the value store is
/// the world's name-addressed [`rill_core::Params`] map — one lookup, no
/// special case.
pub(crate) fn param_at<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &WorldState<T, BUF>,
    idx: usize,
) -> f64 {
    match ir.params.get(idx) {
        Some(decl) => param_to_f64(&world.param_value(&decl.name)),
        None => 0.0,
    }
}

/// Write the named parameters of the instance just created from `recipe`.
///
/// A factory builds the algorithm in its DEFAULT state, so everything the
/// program supplies arrives here, by NAME: a constant from the recipe, and a
/// live `?name`/`read_param` driver read from the world's bag. The same write
/// path serves both, so a parameter is one concept with one delivery path.
///
/// Called once per CREATED instance. A built-in whose configuration is
/// STRUCTURAL (`eq_parametric`: the band list sizes the coefficient/history
/// vectors) declares no names and was configured by its factory, so there is
/// nothing to write.
pub(crate) fn apply_builtin_params<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    instance: u32,
    recipe: usize,
) {
    let spec = &ir.builtins[recipe];
    let names = crate::types::ffi::foreign_param_names(&spec.name);
    let idx = instance as usize;

    for (arg_pos, v) in spec.params.iter().enumerate() {
        let Some(name) = names.get(arg_pos) else {
            continue;
        };
        let pv = rill_core::traits::ParamValue::Float(*v as f32);
        if let Some(inst) = world.builtins.get_mut(idx).and_then(|s| s.as_mut()) {
            let _ = inst.algo.write_parameter(name, pv);
        }
    }
    for &(arg_pos, param_idx) in &spec.param_bindings {
        let Some(name) = names.get(arg_pos) else {
            continue;
        };
        let v = world.param_value(&ir.params[param_idx].name);
        if let Some(inst) = world.builtins.get_mut(idx).and_then(|s| s.as_mut()) {
            let _ = inst.algo.write_parameter(name, v);
        }
    }
}

/// Run a program: execute its top-level value track at base 0 once to
/// completion and capture the result register into [`world.main`].
///
/// This is the single execution mode of a rill-lang program. It evaluates ALL
/// of the program's semantics (whole-buffer `Value::Buffer` ops, value ops,
/// effectful `IO` actions built as values) by walking the top-level track — the
/// program's own `value_blocks` at base 0, exactly like a fragment body but
/// WITHOUT a call frame. There is NO env record, NO `run_call`, NO fragment
/// wrapper: the entry is a plain top-level binding. The walk runs ONCE to the
/// entry's terminal and the result register is captured into the world's
/// `main` — there is no per-block tick loop to iterate.
/// Returns a `ProcessError` when the run latched one (a collection capacity
/// overflow — a user error, not a build bug).
///
/// The run length is [`BUF`]: the whole-buffer operations fill a full block, so
/// `block_len` must equal the length the block was written with.
/// The `decls` half of a test `Ir` that describes ONE entry's instructions.
///
/// Production keeps instructions on the declaration that owns them; a
/// hand-written test states the same fact through this helper instead of
/// re-deriving the ownership rule at every literal.
/// The type a HAND-BUILT test `DeclIr` carries, when the test only exercises
/// instruction execution.
///
/// `DeclIr::ty` is the entry CONTRACT — `ProgramRunner` reads it to decide
/// whether `main` is an `IO t` action. These tests call [`exec_entry`] directly,
/// so no reader ever consults it, and the only honest value is one that names
/// nothing: a type constructor whose symbol no table resolves. A real
/// compilation always puts the inferred type here.
#[allow(dead_code)]
fn unnamed_ty() -> crate::types::ty::ValueTy {
    crate::types::ty::ValueTy::Con(crate::types::symbol::Symbol::from_id(0), 0, Vec::new())
}

#[allow(dead_code)]
fn entry_decl(
    name: &str,
    value_blocks: Vec<ValueBlock>,
    num_value_regs: usize,
) -> (Vec<crate::ir::DeclIr>, Vec<String>) {
    (
        vec![crate::ir::DeclIr {
            name: name.to_string(),
            ty: unnamed_ty(),
            fragment: Some(crate::ir::FragmentIr::blocks(
                value_blocks,
                unnamed_ty(),
                num_value_regs,
                0,
            )),
        }],
        vec![name.to_string()],
    )
}

pub(crate) fn exec_entry<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    entry: &str,
) -> Result<(), ProcessError> {
    let track = ir.runnable(entry).map(|(_, t)| t);
    world.block_len = BUF;

    // Release the previous run's captured `world.main` BEFORE this run
    // allocates. The captured terminal pins its whole subtree across runs (the
    // root is kept at rc >= 1), and a closure result additionally pins its
    // captured env record — so the old tree must be freed before this run's
    // allocations can reuse its slots (the build-time capacity bound assumes
    // at most one run's live set at a time). The new terminal is captured at
    // run end.
    if let Some(r) = world.main.take() {
        world.arena.drop_ref(r);
    }
    // The previous run's retained PAYLOAD is this run's to replace, so release
    // it first for the same reason: it pins its whole subtree, and holding it
    // across runs would grow the live set without bound (the capacity bound
    // assumes at most one run's retained values).
    if let Some(r) = world.io_result.take() {
        world.arena.drop_ref(r);
    }

    // Value-track phase (this run): walk the program's own top-level blocks at
    // base 0 — no env record, no call frame, no per-call unwind. The entry is
    // a 0-argument constant-like binding (architecturally lambdas have only
    // 0/1 args), so there is no frame to reserve for it: the top-level
    // registers occupy `0..num_value_regs` and the watermark is pinned there so
    // nested fragment calls (function dispatch inside the track) reserve their
    // scratch ABOVE the top-level registers, unwinding back to this ceiling.
    // The IR is borrowed immutably while the world is borrowed mutably, so the
    // block-walk reads `ir.value_blocks` in place. A latched value error (a
    // collection capacity overflow) is propagated only AFTER the run-end
    // cleanup below — the registers, block-state swap and terminal release all
    // still run, so a repeatedly erroring program cannot leak the fixed arena
    // or desync its feedback state.
    let mut drops = std::mem::take(&mut world.drops_scratch);
    let drops_mark = drops.len();
    let track = match track {
        Some(t) => t,
        None => {
            return Err(match ir.decl(entry) {
                Some(_) => ProcessError::Unsupported(
                    "the entry declaration has no standalone lowering".to_string(),
                ),
                None => ProcessError::Unsupported(format!(
                    "`{entry}` is not a declaration of this module"
                )),
            })
        }
    };
    // THE FRAME IS THE TRACK, not the module.
    //
    // A value register belongs to the body being executed: this track's slots
    // occupy `0..fragment.num_value_regs`, and a nested call reserves its own frame
    // ABOVE this watermark (`run_call` reads `value_regs_top`). The base is 0
    // because the track is walked at offset 0, so the watermark must start at
    // the width of THIS track — not at `ir.num_value_regs`, which is a
    // sizing bound over every track and may name a completely different
    // declaration's width.
    //
    // Measured before this: a module whose `main` (43 slots) was declared after
    // a five-slot `sum` was run with a watermark of 5, so `main` wrote slots
    // 5..43 into the call scratch that the first nested call then handed out,
    // and the run failed with «value-track resource exhausted».
    //
    // `max` against the store's own size is not needed: `seat` sizes the store
    // to the WIDEST track plus the call scratch, so this track's frame always
    // fits.
    world.value_regs_top = track.num_value_regs;
    let entry_block = track.entry();
    // The walk RETURNS the body's value, or the fault that stopped it. This is
    // the tick boundary: a `Fault` becomes the run's `ProcessError` here and
    // nowhere else.
    let walk = run_blocks(
        ir,
        world,
        &track.blocks_ref(),
        entry_block,
        0,
        &mut drops,
        None,
    );
    let value_res = match &walk {
        Ok(_) => match world.value_error.take() {
            Some(err) => Err(err),
            None => Ok(()),
        },
        Err(f) => Err(ProcessError::processing(format!("value-track fault: {f}"))),
    };

    // Capture the run's terminal into `world.main`. Copy the returned value out
    // (a fresh owner via `copy`), force it to WHNF (a lazy result materializes
    // its head here) and copy the head (rc++) so it survives the register clear
    // below. The previous terminal was already released at the start of this
    // run (see above), so nothing leaks across runs.
    let result: Option<ArenaRef> = match walk.as_ref().ok().copied() {
        Some(sr) => copy_owned(ir, world, sr),
        None => None,
    };
    if let Some(r) = result {
        let head = force(ir, world, r, &mut drops);
        if let Ok(c) = world.arena.copy(head) {
            world.main = Some(c);
        }
        world.arena.drop_ref(r);
    }
    for r in drops.drain(drops_mark..) {
        world.arena.drop_ref(r);
    }
    world.drops_scratch = drops;

    // A resource exhaustion can be latched DURING terminal forcing (a lazy
    // terminal register recurses past `max_call_regs` / the arena pool while
    // its head is materialized here, after the fragment already returned).
    // Surface it as the run's error instead of a silent `Bottom`.
    let latched: Option<Result<(), ProcessError>> = match &value_res {
        Ok(()) => world.value_error.take().map(Err),
        Err(_) => None,
    };

    // Release this run's per-run value registers now that the terminal has
    // been read (it was copied above). The count is the FRAME that was actually
    // walked — the track's width — so the release matches the claim the walk
    // made on the store.
    world.clear_value_regs(track.num_value_regs);
    // Instances whose last handle died here are unreachable now: collect them so
    // a world does not accumulate an algorithm per call site per run.
    world.reap_builtins();
    match latched {
        Some(Err(err)) => Err(err),
        _ => value_res,
    }
}

/// Drive ONE declaration's value track at base 0 and leave everything as it
/// lands: registers, arena and the latched error.
///
/// This is the interpreter's own test driver, and it is deliberately NOT a
/// second execution path — it calls [`run_blocks`](fn@run_blocks), the same core
/// [`exec_entry`] does. The only thing it omits is `exec_entry`'s run-end
/// cleanup (capturing the terminal, clearing the per-run registers), which the
/// interpreter's tests inspect.
#[cfg(test)]
fn run_entry_blocks_for_tests<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
) -> Result<(), ProcessError> {
    let mut drops = std::mem::take(&mut world.drops_scratch);
    let mark = drops.len();
    let t = ir.runnable("main").map(|(_, t)| t);
    // The result is unused here: `run_main_io` drives the IO action, whose
    // value the caller takes from `io_result`.
    // The walk RETURNS the body's value or the fault that stopped it. The value
    // is unused here (`run_main_io` takes it from `io_result`), but the FAULT is
    // not: dropping it made a latched error invisible to this test driver, which
    // is exactly what the driver exists to surface.
    let walk = run_blocks(
        ir,
        world,
        t.map(|t| t.blocks_ref()).unwrap_or(&[]),
        t.map(|t| t.entry()).unwrap_or(0),
        0,
        &mut drops,
        None,
    );
    let fault = walk.err();
    for r in drops.drain(mark..) {
        world.arena.drop_ref(r);
    }
    world.drops_scratch = drops;
    // A fault reaches the driver the same way a latched one did, so the tests
    // that pin "this body faults" do not care which channel carried it.
    if let Some(f) = fault {
        if world.value_error.is_none() {
            return Err(ProcessError::processing(format!("value-track fault: {f}")));
        }
    }
    if let Some(err) = world.value_error.take() {
        return Err(err);
    }
    Ok(())
}

/// Execute the value track: walk the program's value-track blocks from
/// the entry block, following each block's terminator, allocating and freeing
/// values in the program's fixed arena.
///
/// Every value register, value-state slot, and cell holds ONE ownership of the
/// arena ref it stores (the RC is already counted for that ref). A store that
/// places an already-owned ref into a second location `copy`s it first
/// (RC++); a store that MOVES a ref clears the source (`None`). Drops are
/// deferred to the end of the track so a drop cannot free a slot mid-track
/// that a later instruction reuses, and the release order is deterministic.
/// Walk a run of value blocks: execute each block's instructions against the
/// register base, then dispatch the block terminator. Owns no drops discipline
/// and no register cleanup — callers drain drops above their own mark and
/// manage register state. This is the single block-walker shared by the
/// top-level value track and every fragment call.
/// The register a value instruction writes its RESULT into, if it has one.
///
/// Measured: `for_each_result` calls its callback exactly ONCE per instruction
/// (grep for `f(*` in that function yields a single call), so "the result
/// register" is well defined. Five instructions have none — the effects
/// (`ValueWriteCell`, `ValueUpdateField`, `ValueDrop`, `ValueSetError`,
/// `ValueArrayHoleFault`) — and a body cannot end on one, which is why a walk
/// may keep the previous value across such an instruction.
fn result_register(i: &Stmt) -> Option<usize> {
    let mut dst = None;
    i.for_each_result(|r| dst = Some(r));
    dst
}

fn run_blocks<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    blocks: &[ValueBlock],
    entry: usize,
    base: usize,
    drops: &mut Vec<ArenaRef>,
    // The body's INCOMING ARGUMENT, when its type is an arrow.
    //
    // A body is the EXPRESSION to the right of the arrow, and when that
    // expression IS the parameter — `\x -> x` — the argument is the whole body.
    // There is nothing left to compute: the argument's value IS the body's
    // value, so the walk starts holding it instead of starting empty.
    //
    // This is not a "no value" fallback. The language is strict, and a body
    // yields either a value or ⊥ — ⊥ being a value of the extended domain, not
    // an absence. A body that can produce neither has `ValueTy::Bottom` and
    // faults; a body with an arrow always has its argument to hand, because the
    // caller bound it before the walk began.
    //
    // Measured: the fragment that exposed this is a `do`-block continuation
    // whose body is exactly the parameter (type `Thunk(Double, Double)`, one
    // register, no instructions). Zero instructions is the CORRECT lowering
    // there — the expression `x` is the argument, already in the register, so
    // there is nothing to emit.
    seed: Option<ArenaRef>,
) -> Result<ArenaRef, Fault> {
    // THE BODY'S VALUE LIVES HERE, in the walk's own state.
    //
    // It is deliberately NOT a register number, and NOT a field on the `Halt`
    // terminator. Measured: a `case`/`if` body has TWO or THREE `Halt` blocks,
    // one of them EMPTY with predecessors, so "the result is on the terminator"
    // cannot even be stated — which `Halt` would it be, and what did the empty
    // one compute? Naming a register instead is the same mistake renamed: the
    // register is then a static guess (`result_of_entry`) rather than the value
    // the walk actually holds.
    //
    // A call is UNARY, so every instruction that produces a value produces
    // exactly one, and the last such instruction before control stops IS the
    // body's answer. Measured over the 154 instruction variants, only five
    // produce none (`ValueWriteCell`, `ValueUpdateField`, `ValueDrop`,
    // `ValueSetError`, `ValueArrayHoleFault`) and all five are EFFECTS, which
    // cannot end a body.
    let mut value: Option<ArenaRef> = seed;
    let mut cur = entry;
    loop {
        debug_assert!(
            cur < blocks.len(),
            "run_blocks fall-off-the-end: block {cur} does not exist"
        );
        let Some(b) = blocks.get(cur) else {
            return Err(Fault::Exhausted {
                what: "block index out of range",
            });
        };
        for i in &b.instrs {
            exec_stmt(ir, world, i, base, drops);
            // The instruction's own result, if it produced one. An effect
            // writes nothing, so `value` keeps the last real one — which is
            // exactly what a unary track means: the value between instructions
            // is the argument of the next application.
            if let Some(r) = result_register(i)
                .and_then(|dst| world.value_regs.get(dst + base).copied().flatten())
            {
                value = Some(r);
            }
            // A latched fault stops the walk at the next instruction boundary.
            // Instructions whose signature carries a `Fault` return it directly;
            // the ones that cannot (a `bool` already meaning "wrote?", a slot
            // behind `&mut RegionState`) latch, and this is where that becomes a
            // value.
            if let Some(err) = world.value_error.take() {
                return Err(fault_from_process_error(err));
            }
            // `retry` abandons the attempt (GHC's `retry#` never returns to its
            // continuation). It stops the walk HERE, and the flag stays SET: the
            // transaction driver (`exec_atomically`) is the ONE addressee, and it
            // reads the flag rather than the return — clearing it here made the
            // driver see `false` and swallow the signal.
            if world.retry_pending {
                return Err(Fault::Retry);
            }
        }
        cur = match &b.term {
            Term::Jump(n) => *n,
            Term::Case { scrut, alts } => {
                let slot = match scrut {
                    Atom::Reg(r) => *r,
                    Atom::Lit(_) => {
                        return Err(Fault::NonExhaustive);
                    }
                };
                let tag = value_reg_ctor(ir, world, slot + base);
                let mut next = None;
                for alt in alts {
                    match (alt.tag, tag) {
                        (Some(want), Some(got)) if want == got => {
                            next = Some(alt.target);
                            break;
                        }
                        (None, _) => {
                            next = Some(alt.target);
                            break;
                        }
                        _ => {}
                    }
                }
                match next {
                    Some(n) => n,
                    None => {
                        return Err(Fault::NonExhaustive);
                    }
                }
            }
            Term::Halt => {
                return match value {
                    Some(v) => Ok(v),
                    None => Err(Fault::NoValue),
                };
            }
        };
    }
}

/// Run a program's `main : IO ()` to completion against the realized
/// [`WorldState`](crate::program::WorldState).
///
/// Evaluates `main`'s value through the value track (this is where the `IO`
/// action — a `{ unIO: World -> Tuple2 World () }` record — is built), projects
/// `unIO`, applies it to the realized `World` token, and forces the resulting
/// pair so every effect the action requests actually runs. The final token is
/// discarded; the effects' observable state stays in the program's world
/// (`stdout`/`stderr` and the stream table).
///
/// The ONE `World` token, allocated on first use and reused forever after.
///
/// `World` is the ARENA ITSELF (`State# RealWorld :: ZeroBitType`, measured),
/// so a token must not be a per-action heap node — that was one live `Opaque`
/// slot per run. The value still threads through the erased newtype body, so
/// the world holds exactly one and every action borrows it.
fn world_token_ref<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
) -> Option<crate::arena::ArenaRef> {
    if let Some(t) = world.world_token {
        return world.arena.copy(t).ok();
    }
    // The token belongs to the WORLD, not to the region whose boundary happens
    // to be open when the first action runs. Allocating it under the region's
    // tag would let that region destroy it, and every later run would copy a
    // dangling slot — MEASURED as "`main` is not an executable `IO ()` action"
    // on the SECOND run of an otherwise fine program.
    let saved = world.arena.current_region();
    world.arena.set_region(rill_core::memory::arena::NO_REGION);
    let t = alloc_owned(ir, world, Value::Opaque(WORLD_TOKEN));
    world.arena.set_region(saved);
    let t = t?;
    world.world_token = Some(t);
    world.arena.copy(t).ok()
}

/// A program whose `main` is not an executable `IO` value, or whose effects
/// exhaust the fixed arena, yields a clean [`ProcessError`].
pub(crate) fn run_main_io<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
) -> Result<(), ProcessError> {
    // ENTER THE REGION BEFORE THE ACTION IS BUILT.
    //
    // `main :: IO t` is a VALUE, and constructing it is an allocation like any
    // other: `write x h` builds the `IO` record, its arguments, the closures
    // `(>>=)` threads. All of that belongs to the run's region, exactly as
    // everything inside a `ST` computation belongs to its region. MEASURED with
    // the region opened only at the application: 13 slots of `main = do { write
    // (Just "a") stdout; return () }` were tagged NO_REGION and survived the
    // close, so the region released 2 slots and `live` never moved.
    let io_region = world.next_region;
    world.next_region += 1;
    world.region_ids.push(io_region);
    world.regions.push(crate::program::RegionState {
        id: io_region,
        ..Default::default()
    });
    world.arena.set_region(io_region);

    // Run the entry once: `main`'s value (the IO action) lands in `world.main`.
    if let Err(e) = exec_entry(ir, world, "main") {
        finish_region(ir, world);
        return Err(e);
    }

    let mut drops = std::mem::take(&mut world.drops_scratch);
    let mark = drops.len();
    let mut applied = false;
    if let Some(action) = world.main {
        let action = force(ir, world, action, &mut drops);
        // `IO a = IO (World -> Tuple2 World a)` is a NEWTYPE, and a newtype's
        // in-memory representation IS its field's (GHC: `mk = \ds -> ds `cast``,
        // a bare `jmp`). So the value at `main` IS the computation itself —
        // there is no record, no field, no tag to project. `apply_callable`
        // accepts either the raw closure or (for compatibility with a value
        // that reached here inside a `Sum`) its sole field.
        let un_io = match world.arena.get(action) {
            Some(Value::Sum(_, fields)) => fields.first().copied(),
            _ => Some(action),
        };
        if let Some(un_io) = un_io {
            // `IO a` IS an `ST` computation over `RealWorld`: same shape, same
            // rules. Entering a run is entering a REGION — so everything the
            // action allocates (cells, built-in instances, program-owned
            // streams) is owned by that region and released when it exits.
            //
            // Before this, the IO driver applied `unIO` with NO region, so an
            // IO action's allocations were never scoped to anything and only the
            // end-of-run register/instance cleanup collected them.
            // NO TOKEN IS ALLOCATED. `World` is the ARENA ITSELF: GHC measures
            // `State# RealWorld :: ZeroBitType` (zero bits, and nothing at the
            // value level accepts one), and rill expresses the same fact as a
            // REGION — this run opened one just above. Allocating a
            // `Value::Opaque` slot for it would be exactly the heap node GHC
            // does not have (measured: it left one live `Opaque` slot per run).
            if let Some(token_ref) = world_token_ref(ir, world) {
                let pair = apply_callable(ir, world, un_io, token_ref, &mut drops);
                // The action only borrowed the world's token.
                world.arena.drop_ref(token_ref);
                // The region stays open until the WHOLE run finishes: a `do`
                // chain's continuation lives inside this same call, and later
                // statements' allocations belong to this region too. Closing as
                // soon as `unIO` returned freed a stream that later statements
                // still used (measured: `fromList` … `toList` → "not an input
                // stream").
                if let Some(pair) = pair.and_then(|p| force_owned(ir, world, p, &mut drops)) {
                    // Force the action's result while its parts are still
                    // alive: leaving the run is a strict boundary, so the
                    // final effect must be materialized before the pair (and
                    // the closure environment it pins) is released.
                    let payload = match world.arena.get(pair) {
                        Some(Value::Sum(_, fields)) => fields.get(1).copied(),
                        _ => None,
                    };
                    applied = payload.is_some();
                    if let Some(payload) = payload {
                        // The entry's RESULT is DISCARDED (Haskell 2010 §5.1:
                        // `main :: IO t`). GHC 9.10.3 measures this: `main =
                        // return 42` is `IO Integer` and runs, printing nothing;
                        // `main = do { print 1; return 42 }` prints `1` and
                        // runs. Forcing the payload keeps the run's strict
                        // boundary (the final effect materializes before the
                        // pair and its environment are released) without
                        // imposing a `()` requirement the Report does not.
                        // `IO` IS `ST RealWorld`, so the region returns its
                        // RESULT exactly as `runST :: (forall s. ST s a) -> a`
                        // does: `main :: IO t` yields `t`. Take ownership of it
                        // WHILE it is alive (it holds rc >= 1 through the pair);
                        // copying after `finish_region` would read a recycled
                        // slot, because `Arena::drop_ref` returns a slot to the
                        // freelist without clearing it.
                        let res = force(ir, world, payload, &mut drops);
                        if let Ok(owned) = world.arena.copy(res) {
                            // THE RESULT MUST LEAVE THE REGION, exactly as a
                            // `runST` result does (`exec_runst` calls
                            // `escape_region` before `finish_region`). `copy`
                            // only adds a claim; the slot still carries the
                            // run's REGION TAG, so `finish_region` below would
                            // collect the retained result.
                            world.io_result = escape_region(world, Some(owned));
                        }
                    }
                    world.arena.drop_ref(pair);
                }
            }
        }
    }
    for r in drops.drain(mark..) {
        world.arena.drop_ref(r);
    }
    world.drops_scratch = drops;

    // Run whatever `forkIO` queued: each fork is its own region, and a fork may
    // fork again. The scratch is taken out of the world for the duration so the
    // walker can borrow it mutably (same discipline as the entry walk above).
    let mut fork_drops = std::mem::take(&mut world.drops_scratch);
    run_forked(ir, world, &mut fork_drops);
    for r in fork_drops.drain(..) {
        world.arena.drop_ref(r);
    }
    world.drops_scratch = fork_drops;

    // The run is one IO REGION: close it now, after the whole action (and every
    // continuation it built) has executed. Everything the action allocated —
    // cells, built-in instances, program-owned streams — is released here.
    finish_region(ir, world);

    if let Some(err) = world.value_error.take() {
        return Err(err);
    }
    if applied {
        Ok(())
    } else {
        Err(ProcessError::processing(
            "`main` is not an executable `IO ()` action",
        ))
    }
}

/// Latch a value-track resource exhaustion as a user-facing `ProcessError`
/// (the plan's contract: exhaustion is a latched error, RT-safe — one `Option`
/// write, no panic, no silent `None`). The first latch wins; later exhaustions
/// are no-ops. The modern runner takes the latched error at run end.
fn latch_exhaustion<T: Transcendental, const BUF: usize>(
    _ir: &Ir,
    world: &mut WorldState<T, BUF>,
    what: &'static str,
) {
    if world.value_error.is_none() {
        world.value_error = Some(ProcessError::processing(format!(
            "value-track resource exhausted: {what}"
        )));
    }
}

/// Latch a value-track FAULT as a user-facing `ProcessError`: an internal
/// invariant violation (a primitive effect with an unbound operand), as opposed
/// to [`latch_exhaustion`]'s resource limits. First latch wins.
fn latch_fault<T: Transcendental, const BUF: usize>(
    _ir: &Ir,
    world: &mut WorldState<T, BUF>,
    what: &str,
) {
    if world.value_error.is_none() {
        world.value_error = Some(ProcessError::processing(format!(
            "value-track fault: {what}"
        )));
    }
}

/// Turn a latched run-level error back into the `Fault` a body returns.
///
/// The latch is kept for the sites whose SIGNATURE cannot carry a fault (a
/// `bool` that already means "did the write succeed", a slot behind
/// `&mut RegionState`, arena infrastructure whose caller's return is spent).
/// At the next instruction boundary the walk converts them, so the divergence
/// guard holds for every instruction, not only the ones that return directly.
fn fault_from_process_error(err: ProcessError) -> Fault {
    let text = format!("{err}");
    let text = text.strip_prefix("value-track fault: ").unwrap_or(&text);
    if text.contains("exhausted") {
        Fault::Exhausted { what: "latched" }
    } else if text.contains("non-exhaustive") {
        Fault::NonExhaustive
    } else if text.contains("undefined array element") {
        Fault::ArrayHole
    } else {
        Fault::User {
            message: text.to_string(),
        }
    }
}

/// The `Integer` sum's constructor tags, in GHC's declaration order.
const INTEGER_IS: u32 = 0;
const INTEGER_IP: u32 = 1;
const INTEGER_IN: u32 = 2;

/// The `Int` sum's constructor tag: `data Int = I# Int#` (one constructor, so
/// tag 0). Derived instances use the tag like any other declared type.
const INT_I_HASH: u32 = 0;

/// The `Double` sum's constructor tag: `data Double = D# Double#`.
const DOUBLE_D_HASH: u32 = 0;

/// The UNIT value `()` — the declared nullary constructor `Sum(0, [])`.
///
/// `Compiler::shapes` declares `data () = ()`, one constructor with no fields,
/// so a unit VALUE is that constructor application and nothing else. It is NOT
/// [`Value::Void`]: that variant is the CELL sentinel (an unwritten cell), and
/// conflating the two made `value_reg_ctor` answer `None` for `()`, so
/// `case () of { () -> … }` fell through to the nonexhaustive fault.
///
/// Zero children, so there is no payload to free if the allocation fails —
/// unlike [`alloc_int`], whose payload outlives its own `Sum` only on success.
fn alloc_unit<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
) -> Option<ArenaRef> {
    alloc_owned(ir, world, Value::Sum(0, Vec::new()))
}

/// Lift an `Int#` payload into the `Int` CONSTRUCTOR — `I# x`.
///
/// GHC's `Int` is `data Int = I# Int#`, so a lifted `Int` is a constructor
/// application over an unlifted payload, exactly as `Integer` is
/// `Sum(IS | IP | IN, […])`. Building the `Sum` here is what makes `(+)` a
/// CONSTRUCTOR (`I# (+# a b)`) rather than an operation on a bare leaf, and it
/// is why `unI#` is a projection rather than a conversion.
fn alloc_int<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: i64,
) -> Option<ArenaRef> {
    let payload = alloc_owned(ir, world, Value::IntHash(v))?;
    match alloc_owned(ir, world, Value::Sum(INT_I_HASH, vec![payload])) {
        Some(s) => Some(s),
        None => {
            world.arena.drop_ref(payload);
            None
        }
    }
}

/// Lift a `Double#` payload into the `Double` constructor — `D# x`.
fn alloc_double<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: f64,
) -> Option<ArenaRef> {
    let payload = alloc_owned(ir, world, Value::DoubleHash(v))?;
    match alloc_owned(ir, world, Value::Sum(DOUBLE_D_HASH, vec![payload])) {
        Some(s) => Some(s),
        None => {
            world.arena.drop_ref(payload);
            None
        }
    }
}

/// The `ByteArray#` magnitude bytes for a value, zero-padded to whole 8-byte
/// words. The ONE place the padding rule lives, so every `IP`/`IN` — from a
/// literal, from `integerMagnitudeBytes`, from `alloc_integer` — agrees.
fn integer_magnitude_bytes(v: &BigInt) -> Vec<u8> {
    let mut bytes = v.magnitude().to_bytes_be();
    while !bytes.len().is_multiple_of(8) {
        bytes.insert(0, 0);
    }
    bytes
}

/// Build the `Integer` SUM for `v`, choosing the constructor by value.
///
/// Measured against GHC 9.10.3: the boundary is exactly `i64`'s range, so
/// `-2^63` is `IS` although its magnitude needs 64 bits. `IP`/`IN` carry the
/// MAGNITUDE (non-negative) with the sign in the constructor.
fn alloc_integer<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: BigInt,
) -> Option<ArenaRef> {
    let (tag, payload) = match v.to_i64() {
        Some(i) => (INTEGER_IS, Value::IntHash(i)),
        None if v.sign() == num_bigint::Sign::Minus => (
            INTEGER_IN,
            Value::Bytes(Box::new(integer_magnitude_bytes(&v))),
        ),
        None => (
            INTEGER_IP,
            Value::Bytes(Box::new(integer_magnitude_bytes(&v))),
        ),
    };
    let payload_ref = alloc_owned(ir, world, payload)?;
    alloc_owned(ir, world, Value::Sum(tag, vec![payload_ref]))
}

/// Decode an `Integer` sum back to its exact value. `None` when `r` is not one.
///
/// The ONE bridge from the representation to arithmetic: every consumer reads a
/// `BigInt`, so no caller can invent a second interpretation of the three
/// constructors.
fn integer_of<T: Transcendental>(arena: &Arena<Value<T>>, r: ArenaRef) -> Option<BigInt> {
    let Value::Sum(tag, payload) = arena.get(r)? else {
        return None;
    };
    let head = arena.get(*payload.first()?)?;
    match (*tag, head) {
        (INTEGER_IS, Value::IntHash(i)) => Some(BigInt::from(*i)),
        (INTEGER_IP, Value::Bytes(b)) => Some(BigInt::from_bytes_be(num_bigint::Sign::Plus, b)),
        (INTEGER_IN, Value::Bytes(b)) => Some(BigInt::from_bytes_be(num_bigint::Sign::Minus, b)),
        _ => None,
    }
}

/// The `Int#` payload of a LIFTED `Int` — GHC's `unI#`.
///
/// `data Int = I# Int#`, so a lifted `Int` is `Sum(I#, [Int#])` and the word is
/// behind ONE projection. A bare `Value::IntHash` is accepted too, because that
/// is what `ValueConstInt` builds: H2010 has no lifted `Int#`, so a payload can
/// only reach here from hand-written IR.
///
/// Measured: `IS :: Int# -> Integer` gives `Integer` the SAME tag (0) and the
/// SAME payload (`Int#`) as `I# :: Int# -> Int` — only the static type tells
/// them apart. An untagged reader therefore cannot claim to know which it has;
/// it reads the payload and reports the narrowest numeric track that carries the
/// value, which is exact for every `Int` and exact for every `Integer` that
/// fits `i64` (the bignum constructors `IP`/`IN` keep their own arm).
fn un_int_hash<T: Transcendental>(arena: &Arena<Value<T>>, r: ArenaRef) -> Option<i64> {
    match arena.get(r)? {
        Value::IntHash(i) => Some(*i),
        Value::Sum(_, payload) => match arena.get(*payload.first()?)? {
            Value::IntHash(i) => Some(*i),
            _ => None,
        },
        _ => None,
    }
}

/// The `Double#` payload of a LIFTED `Double` — GHC's `unD#`.
///
/// `data Double = D# Double#`: one constructor, tag 0, over the unboxed double.
fn un_double_hash<T: Transcendental>(arena: &Arena<Value<T>>, r: ArenaRef) -> Option<f64> {
    match arena.get(r)? {
        Value::DoubleHash(f) => Some(*f),
        Value::Sum(_, payload) => match arena.get(*payload.first()?)? {
            Value::DoubleHash(f) => Some(*f),
            _ => None,
        },
        _ => None,
    }
}

/// The `Char#` payload of a code point: `data Char = C# Char#`.
///
/// Like [`un_int_hash`], the reader accepts EITHER the bare payload or the
/// `C#`-wrapped sum, because the literal path allocates the payload and the
/// constructor separately.
fn un_char_hash<T: Transcendental>(arena: &Arena<Value<T>>, r: ArenaRef) -> Option<u32> {
    // MEASURED: a `Char` LITERAL lowers to `ValueConstInt { 97 }` wrapped in
    // the `C#` sum — the code point travels as an `IntHash`, the same word
    // `Char#` holds. `Value::CharHash` is the other spelling, produced by
    // `alloc_char` on the `show` path, so both are accepted and neither is
    // preferred: the declaration `data Char = C# Char#` is the authority for
    // the SUM, not for which arena leaf carries the word.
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

/// A binary primitive that answers a `Bool`.
///
/// `f` returns `Some(answer)` when its operands were readable and `Err(reason)`
/// when they were not, so the fault message names the OPERATION's operand
/// requirement instead of a generic one.
fn scalar_bin_bool<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
    f: impl Fn(&Arena<Value<T>>, ArenaRef, ArenaRef) -> Result<bool, &'static str>,
) -> Option<ArenaRef> {
    let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
        latch_fault(ir, world, "a binary operation needs two operands");
        return None;
    };
    let (x, y) = (force(ir, world, a, drops), force(ir, world, b, drops));
    match f(&world.arena, x, y) {
        Ok(b) => alloc_owned(ir, world, Value::bool(b)),
        Err(reason) => {
            latch_fault(ir, world, reason);
            None
        }
    }
}

/// The constructor tag of a value register's sum value, if any.
fn value_reg_ctor<T: Transcendental, const BUF: usize>(
    _ir: &Ir,
    world: &WorldState<T, BUF>,
    reg: usize,
) -> Option<u32> {
    match world
        .value_regs
        .get(reg)
        .copied()
        .flatten()
        .and_then(|r| world.arena.get(r))
    {
        Some(Value::Sum(c, _)) => Some(*c),
        // `List` keeps a LAZY spine in its own arena variants rather than a
        // `Sum` (the tail is a thunk, which is what makes infinite lists
        // representable), so its two constructors report their DECLARED index:
        // `[]` is the first alternative and `:` the second, exactly the order
        // `data List a = [] | a : [a]` gives them.
        Some(Value::Nil) => Some(0),
        Some(Value::Cons(_, _)) => Some(1),
        _ => None,
    }
}

/// Allocate a slot holding `v`, taking over the ownership of `v`'s child refs.
///
/// The caller must have counted those children (via `copy` / `read_field_refs`)
/// so the slot owns them independently. Returns `None` on capacity exhaustion,
/// releasing the not-yet-owned children so the fixed capacity stays balanced.
///
/// Deliberately does NOT fall back to `Some(0)`: slot 0 is a valid ref, so
/// conflating "arena full" with a real slot would silently corrupt data.
/// Capacity is computed conservatively at build time, so exhaustion means a
/// lowering bug — `debug_assert!` flags it in debug builds and the `None`
/// register is a detectable no-op in release. No child refs are cloned on the
/// happy path: `Arena::alloc` returns the value on failure so the children are
/// released without a separate bookkeeping `Vec`.
fn alloc_owned<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: Value<T>,
) -> Option<ArenaRef> {
    match world.arena.alloc(v) {
        Ok(r) => Some(r),
        Err((_, v)) => {
            drop_value_children(ir, world, &v);
            latch_exhaustion(ir, world, "value arena capacity");
            None
        }
    }
}

/// Resolve a value register's `Value::Buffer` handle index, falling back to the
/// register-index convention when the register is empty or holds a non-Buffer
/// value.
///
/// The fallback is the ABSOLUTE register index `reg + base` whenever the buffer
/// table covers it — the normal program-level case, where a register and its
/// buffer slot are the same index — so a fragment-relative caller can no longer
/// silently address a different program register's buffer.
///
/// The table covers PROGRAM-level registers only: a fragment's scratch registers
/// are numbered from 0 in the fragment IR and offset by `base` at run time, so
/// `base + reg` can exceed it. A buffer op inside a fragment therefore keeps
/// addressing its fragment-relative index; the guard keeps that from becoming an
/// out-of-bounds table access.
/// The `ArenaRef` a register holds, for a buffer operand.
///
/// Buffer ops still address registers; this is the ONE bridge from the old
/// addressing to the value they need. It disappears with the register file.
fn buffer_operand<T: Transcendental, const BUF: usize>(
    world: &WorldState<T, BUF>,
    reg: usize,
) -> Option<ArenaRef> {
    world.value_regs.get(reg).copied().flatten()
}

fn buffer_page<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: Option<ArenaRef>,
) -> rill_core::memory::RegionHandle<T> {
    // A buffer operand's PAGE is the only thing that identifies its samples.
    // There is deliberately NO register-number fallback: deriving an id from
    // `reg + base` is exactly the defect that made a buffer created inside a
    // call frame read outside the table (`index out of bounds: the len is 12
    // but the index is 19`, OD-77). A register that holds no buffer is a
    // lowering bug, so it faults instead of inventing a page.
    //
    // THE OPERAND IS FORCED HERE, because THIS instruction is the demand.
    //
    // A buffer op copies samples out of both operands, so it needs their
    // materialised pages — and a suspended computation is not one. In
    // `Complete` every application is lazy, so `atan2 (square …) (square …)`
    // delivers a THUNK in each operand register, `arena.get` answers
    // `Value::Callable`, and the old test below read that as "not a buffer":
    // measured, `range end index 256 out of range for slice of length 0`.
    //
    // The force belongs HERE and not in lowering: forcing at the CONSUMER is
    // what makes every strict instruction correct by construction, instead of
    // teaching each producer (or each caller of a helper) to materialise what
    // some other instruction happens to need. Lowering stays free of evaluation
    // policy, exactly as GHC's translation does — the strictness of an
    // operation is a property of the operation.
    let forced = r.map(|r| {
        let mut drops = std::mem::take(&mut world.drops_scratch);
        let head = force(ir, world, r, &mut drops);
        world.drops_scratch = drops;
        head
    });
    let found = match forced.and_then(|r| world.arena.get(r)) {
        Some(Value::Buffer(handle)) => Some(handle.clone()),
        _ => None,
    };
    match found {
        Some(handle) => handle,
        None => {
            latch_fault(ir, world, "buffer operand is not a buffer value");
            // A dangling handle over a zero-length page: the caller's op then
            // does nothing useful, and the latched fault ends the tick.
            rill_core::memory::RegionHandle::new_over(
                std::rc::Rc::new(std::cell::UnsafeCell::new(
                    rill_core::memory::MemoryRegion::with_capacity(0, 1, T::ZERO),
                )),
                0,
                0,
            )
        }
    }
}

/// The element count of the buffer in `reg`, or 0 when it holds no buffer.
fn buffer_len<T: Transcendental, const BUF: usize>(
    _ir: &Ir,
    world: &WorldState<T, BUF>,
    reg: usize,
    base: usize,
) -> usize {
    match world.value_regs.get(reg + base).copied().flatten() {
        Some(r) => match world.arena.get(r) {
            Some(Value::Buffer(h)) => h.len(),
            _ => 0,
        },
        None => 0,
    }
}

/// Recount (RC++) every child of a value for a fresh slot that will own them
/// independently of the original owner.
fn recount_children<T: Transcendental, const BUF: usize>(
    _ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: &Value<T>,
) {
    // A buffer clone already increments the page's `Rc`, so duplicating a
    // buffer value needs no bookkeeping here: ownership IS the handle's count.
    match v {
        Value::Sum(_, fields) => {
            for f in fields {
                _ = world.arena.copy(*f);
            }
        }
        Value::Callable { env, arg, cell, .. } => {
            _ = world.arena.copy(*env);
            // `arg` MUST be recounted, because `visit_refs` RELEASES it. The two
            // places describe one ownership edge, and only counting it on the
            // release side made it a weak reference: every clone of a suspended
            // callable dropped one RC it had never raised.
            //
            // MEASURED on `do { w stdout; return () }`: `ref 2` was the `arg` of
            // six `Callable { fragment: 24 }` clones, its RC walked 2 → 1 → 0
            // through ordinary `run_call` unwinds, and the next `copy_owned`
            // reported "copy of a DANGLING arena ref 2".
            if let Some(a) = arg {
                _ = world.arena.copy(*a);
            }
            if let Some(c) = cell {
                _ = world.arena.copy(*c);
            }
        }
        Value::BuiltinCallable { env, .. } => {
            _ = world.arena.copy(*env);
        }
        // A built-in handle needs no bookkeeping here: the count lives in the
        // value itself, so `Value`'s `Clone` already acquired and its `Drop`
        // releases. Adding an acquire here would double-count every copy —
        // measured: a handled value reported 2 owners where only 1 existed.
        Value::Builtin { .. } => {}
        Value::Map { pairs, .. } => {
            for (k, v) in pairs {
                _ = world.arena.copy(*k);
                _ = world.arena.copy(*v);
            }
        }
        Value::Set { elems } => {
            for e in elems {
                _ = world.arena.copy(*e);
            }
        }
        Value::Array { bounds, elems } => {
            _ = world.arena.copy(*bounds);
            for e in elems {
                _ = world.arena.copy(*e);
            }
        }
        // A lazy callable owns its memo cell; a forced cell owns its result.
        // Mirroring `visit_refs` keeps the recount accounting balanced when a
        // callable/cell value is copied into a fresh slot.
        Value::ThunkCell(ThunkState::Forced(r)) => {
            _ = world.arena.copy(*r);
        }
        // A cons cell owns its head and (lazy) tail.
        Value::Cons(h, t) => {
            _ = world.arena.copy(*h);
            _ = world.arena.copy(*t);
        }
        // A buffer clone shares the page through the handle's `Rc`. Cloning a
        // value must not free or release the page: `PagePool::take` reclaims a
        // slot only when the pool's entry is its last remaining handle.
        // A built-in handle releases the instance on its LAST reference, so an
        // algorithm lives exactly as long as a value still points at it — the
        // rule that makes handing one out of a `runST` region safe.
        // An unforced/forcing/bottom cell and bottom itself own nothing.
        Value::ThunkCell(_) | Value::Bottom | Value::Nil => {}
        // Leaf values own no children.
        _ => {}
    }
}

/// Copy a SLOT's value into a fresh slot: pooled payload copy + child recount.
///
/// Unlike [`alloc_copy`], which takes a `&Value<T>` (used for values not owned by
/// the arena), this takes the slot ref so no `&Value<T>` borrow of the arena is
/// held while the pool is mutated — the borrow-checker-safe RT path.
fn alloc_copy_slot<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
) -> Option<ArenaRef> {
    let cloned = match world.arena.clone_pooled(r) {
        Ok(v) => v,
        Err(_) => return None,
    };
    recount_children(ir, world, &cloned);
    alloc_owned(ir, world, cloned)
}

/// Allocate a fresh slot holding an independent copy of `v`.
///
/// The new slot counts its own refs on `v`'s children (RC++ per child), so the
/// caller may keep `v` — its register retains its own ownership. Returns `None`
/// on exhaustion, undoing the recounts so nothing leaks. Container payloads are
/// copied into pooled buffers (no per-tick heap allocation).
fn alloc_copy<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: &Value<T>,
) -> Option<ArenaRef> {
    let cloned = pool_clone_value(ir, world, v);
    recount_children(ir, world, &cloned);
    match world.arena.alloc(cloned) {
        Ok(r) => Some(r),
        Err((_, cloned)) => {
            // No slot was created; undo the recounts above so the original
            // value keeps exclusive ownership of its children. Never `Some(0)`.
            drop_value_children(ir, world, &cloned);
            latch_exhaustion(ir, world, "value arena capacity");
            None
        }
    }
}

/// Share `r` into a new owner (RC++). `None` on arena error — never `Some(0)`.
///
/// The three arena errors mean different things and must not share one message:
///
/// - `CapacityExceeded` is a real resource limit (the build-time bound was too
///   small) — the program asked for more slots than were provisioned.
/// - `DanglingRef` is a LOWERING/RUNTIME bug: a reference was used after the
///   slot was freed. No capacity would fix it, and reporting it as "exhausted"
///   sends the search in exactly the wrong direction (measured: a `DanglingRef`
///   from `ValueCallLazy` read as "arena ref copy exhausted" while the arena's
///   peak live count was 3 out of 1256 slots).
/// - `RcOverflow` is a reference count past `u32::MAX` — a leaked count.
fn copy_owned<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
) -> Option<ArenaRef> {
    match world.arena.copy(r) {
        Ok(c) => Some(c),
        Err(e) => {
            use rill_core::memory::arena::ArenaError;
            match e {
                ArenaError::CapacityExceeded => latch_exhaustion(ir, world, "arena ref copy"),
                ArenaError::DanglingRef => latch_fault(
                    ir,
                    world,
                    &format!("copy of a DANGLING arena ref {r:?} (freed slot; lowering bug)"),
                ),
                ArenaError::RcOverflow => latch_fault(
                    ir,
                    world,
                    &format!("arena ref {r:?} has an overflowing refcount"),
                ),
            }
            None
        }
    }
}

/// Clone a value for COW/copy, serving Record/Sum/List/Set payloads from the
/// buffer pool so the copy allocates nothing on the heap (default mode). Map
/// payloads and Strings fall back to `Value::clone` (v1 limitation). Falls back
/// to `clone` on pool exhaustion (a build-time budget bug — the `debug_assert!`
/// in `alloc_owned`/`alloc_copy` flags it).
fn pool_clone_value<T: Transcendental, const BUF: usize>(
    _ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: &Value<T>,
) -> Value<T> {
    match v {
        Value::Sum(_, fields) => {
            let mut out = match world.arena.take_buf(fields.len()) {
                Ok(b) => b,
                Err(_) => return v.clone(),
            };
            out.extend_from_slice(fields);
            match v {
                Value::Sum(c, _) => Value::Sum(*c, out),
                _ => unreachable!(),
            }
        }
        Value::Set { elems } => {
            let mut out = match world.arena.take_buf(elems.len()) {
                Ok(b) => b,
                Err(_) => return v.clone(),
            };
            out.extend_from_slice(elems);
            Value::Set { elems: out }
        }
        Value::Array { bounds, elems } => {
            let mut out = match world.arena.take_buf(elems.len()) {
                Ok(b) => b,
                Err(_) => return v.clone(),
            };
            out.extend_from_slice(elems);
            Value::Array {
                bounds: *bounds,
                elems: out,
            }
        }
        // A dictionary clones deeply: its `supers` refs are carried over so the
        // clone stays RC-reachable, and `methods` are Copy code indices (no
        // refs). The `supers` payload is deliberately NOT pooled — unlike
        // Record/List/Set/Array it is not the value's only heap payload, and
        // pooling it would need a matching `detach_payload` arm for the pool's
        // take/put pair to stay symmetric (the invariant
        // `arena::tests::array_clone_pooled_preserves_shape` pins for arrays).
        _ => v.clone(),
    }
}

/// Collect a copied ref for every register in `regs`.
///
/// Each source register keeps its own ownership, so every collected ref is a
/// fresh `copy` (RC++) — the constructed record/sum owns its fields
/// independently of the source registers (aliasing). Returns `None`, dropping
/// anything already copied, when any source is unbound or the arena cannot
/// count another ref. The result buffer is pooled (no per-tick heap
/// allocation).
fn read_field_refs<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    regs: &[usize],
    base: usize,
) -> Option<Vec<ArenaRef>> {
    let mut refs: Vec<ArenaRef> = match world.arena.take_buf(regs.len()) {
        Ok(b) => b,
        Err(_) => {
            latch_exhaustion(ir, world, "value buffer pool");
            return None;
        }
    };
    for r in regs {
        match world.value_regs[*r + base] {
            Some(src) => match world.arena.copy(src) {
                Ok(c) => refs.push(c),
                Err(_) => {
                    for x in &refs {
                        world.arena.drop_ref(*x);
                    }
                    return None;
                }
            },
            None => {
                for x in &refs {
                    world.arena.drop_ref(*x);
                }
                return None;
            }
        }
    }
    Some(refs)
}

/// Release the child refs of a raw value: the children of a slot that is about
/// to be overwritten or was never created. Mirrors `Arena::drop_ref` recursion.
fn drop_value_children<T: Transcendental, const BUF: usize>(
    _ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: &Value<T>,
) {
    match v {
        Value::Sum(_, fields) => {
            for f in fields {
                world.arena.drop_ref(*f);
            }
        }
        Value::Callable { env, cell, .. } => {
            world.arena.drop_ref(*env);
            if let Some(c) = cell {
                world.arena.drop_ref(*c);
            }
        }
        Value::BuiltinCallable { env, cell, .. } => {
            world.arena.drop_ref(*env);
            if let Some(c) = cell {
                world.arena.drop_ref(*c);
            }
        }
        Value::Map { pairs, .. } => {
            for (k, v) in pairs {
                world.arena.drop_ref(*k);
                world.arena.drop_ref(*v);
            }
        }
        Value::Set { elems, .. } => {
            for e in elems {
                world.arena.drop_ref(*e);
            }
        }
        Value::Array { bounds, elems } => {
            world.arena.drop_ref(*bounds);
            for e in elems {
                world.arena.drop_ref(*e);
            }
        }
        // A lazy callable releases its memo cell; a forced cell releases its
        // result. Mirroring `visit_refs` keeps the raw-value drop (an alloc
        // failure) balanced with the arena's own recursive drop.
        Value::ThunkCell(ThunkState::Forced(r)) => world.arena.drop_ref(*r),
        // A cons cell releases its head and (lazy) tail.
        Value::Cons(h, t) => {
            world.arena.drop_ref(*h);
            world.arena.drop_ref(*t);
        }
        // An unforced/forcing/bottom cell and bottom itself own nothing.
        Value::ThunkCell(_) | Value::Bottom | Value::Nil => {}
        // Leaf values own no children.
        _ => {}
    }
}

/// Structural total order over acyclic arena values (the derived `Eq`/`Ord`).
/// Returns `< 0`, `== 0`, or `> 0`.
///
/// Leaves compare by value; a `Sum` by constructor index then payload; a
/// `Record` by field order; `List`/`Set`
/// lexicographically over elements; `Array` by bounds then elements
/// lexicographically; `Map` lexicographically over the sorted (key, value)
/// pairs; a `Dictionary` by superclass refs, then method slots. Mixed kinds
/// fall back to [`kind_rank`], so any two
/// acyclic values are comparable — this total cross-kind order is what makes
/// arbitrary-typed `Map` keys work.
///
/// `Closure` values are unordered — reaching one is a lowering bug (the type
/// checker rejects `Ord` over functions).
fn value_cmp<T: Transcendental>(arena: &Arena<Value<T>>, a: ArenaRef, b: ArenaRef) -> i8 {
    // A list is a `Cons` chain, and it is compared ELEMENT-WISE: the generic
    // path would order two chains by `kind_rank`, which says nothing about their
    // contents.
    if let (Some(xs), Some(ys)) = (flatten_list_ref(arena, a), flatten_list_ref(arena, b)) {
        return cmp_ref_slices(arena, &xs, &ys);
    }
    match (arena.get(a), arena.get(b)) {
        (Some(va), Some(vb)) => value_cmp_ref(arena, va, vb),
        _ => 0,
    }
}

/// The element refs of the LIST stored at `r`, in either representation, or
/// `None` when `r` is not a list at all.
///
/// Borrowed-only (`&Arena`): `value_cmp` runs without a mutable world, so a
/// `Cons` tail that is still a thunk cannot be forced here — a tail that is not
/// itself a list stops the walk, and a chain longer than the arena capacity
/// (an infinite list) gives up, which is the only honest answer for an order
/// that no finite comparison can decide.
fn flatten_list_ref<T: Transcendental>(
    arena: &Arena<Value<T>>,
    r: ArenaRef,
) -> Option<Vec<ArenaRef>> {
    if !matches!(arena.get(r), Some(Value::Cons(..)) | Some(Value::Nil)) {
        return None;
    }
    let cap = arena.capacity().max(1);
    let mut out = Vec::new();
    let mut cur = r;
    for _ in 0..cap {
        match arena.get(cur) {
            Some(Value::Nil) => return Some(out),
            Some(Value::Cons(h, t)) => {
                out.push(*h);
                if *t == cur {
                    return Some(out);
                }
                cur = *t;
            }
            // A tail that is not a list (an unforced thunk, or a malformed
            // chain): the walk ends here.
            _ => return Some(out),
        }
    }
    Some(out)
}

fn value_cmp_ref<T: Transcendental>(arena: &Arena<Value<T>>, a: &Value<T>, b: &Value<T>) -> i8 {
    use Value::*;
    match (a, b) {
        (IntHash(x), IntHash(y)) => x.cmp(y) as i8,
        // A BUFFER COMPARES BY ITS SAMPLES, not by its handle.
        //
        // The handle names a page (backing slab + offset + length), so comparing
        // handles would compare ADDRESSES: two distinct blocks holding the same
        // samples would differ, and a block would equal its alias. The value of a
        // buffer is its contents, so the comparison is element-wise and
        // lexicographic — the same shape `Array` uses for its elements, and the
        // only order under which `Eq` and `Ord` can agree.
        //
        // `NaN` is handled by `total_cmp` for the reason the `DoubleHash` arm
        // gives: a total order is what makes the result transitive and a map key
        // well-defined. Read-only — neither side is mutated, which is why `Eq`
        // and `Ord` are lawful for a buffer even though `Num` is not.
        (Buffer(x), Buffer(y)) => {
            let mut out = 0i8;
            x.with_data(|xs| {
                y.with_data(|ys| {
                    out = cmp_sample_slices(xs, ys);
                });
            });
            out
        }
        // An `Integer` is a SUM now, so the numeric order it needs is the
        // `ValueCompareBigInt` instruction's job (it decodes through
        // `integer_of`). Reaching here means a structural comparison was asked
        // for two sums, and the sum arm below orders by constructor tag — which
        // is why the `Integer` instance never takes this path.
        // `total_cmp` is a genuine total order: NaN sorts greatest and NaN ≡
        // NaN, so NaN keys in maps and sets stay well-defined and the ordering
        // is transitive. A `partial_cmp`-with-`Equal`-fallback would be an
        // intransitive equivalence (NaN ≈ 3.0 but 3.0 < 5.0), breaking the
        // sorted Map/Set binary search.
        (DoubleHash(x), DoubleHash(y)) => x.total_cmp(y) as i8,
        (String(x), String(y)) => x.cmp(y) as i8,
        (Sum(i, px), Sum(j, py)) => {
            let c = i.cmp(j) as i8;
            if c != 0 {
                return c;
            }
            cmp_ref_slices(arena, px, py)
        }
        (Set { elems: ex, .. }, Set { elems: ey, .. }) => cmp_ref_slices(arena, ex, ey),
        (
            Array {
                bounds: bx,
                elems: ex,
            },
            Array {
                bounds: by,
                elems: ey,
            },
        ) => {
            let c = value_cmp(arena, *bx, *by);
            if c != 0 {
                return c;
            }
            cmp_ref_slices(arena, ex, ey)
        }
        (Map { pairs: px, .. }, Map { pairs: py, .. }) => {
            for (i, (kx, vx)) in px.iter().enumerate() {
                let Some((ky, vy)) = py.get(i) else {
                    return 1;
                };
                let c = value_cmp(arena, *kx, *ky);
                if c != 0 {
                    return c;
                }
                let c = value_cmp(arena, *vx, *vy);
                if c != 0 {
                    return c;
                }
            }
            px.len().cmp(&py.len()) as i8
        }
        (Callable { .. }, Callable { .. }) => 0, // unreachable for Ord-typed keys
        // A dictionary compares structurally over its superclass refs, then (on
        // a super tie) over its positional method slots. Two dictionaries with
        // no superclasses are still comparable: the method half decides, so an
        // `Eq`-over-dictionaries cannot collapse distinct vtables into one key.
        _ => kind_rank(a).cmp(&kind_rank(b)) as i8,
    }
}

/// Lexicographic comparison of two SAMPLE blocks.
///
/// The order `Ord (FixedBuffer a)` needs: element-wise, shorter-is-less when the
/// prefix matches. `total_cmp` gives a genuine total order (`NaN` sorts greatest
/// and `NaN ≡ NaN`) so the relation stays transitive and a buffer is usable as a
/// sorted-collection key — the same reason the `DoubleHash` arm uses it.
fn cmp_sample_slices<T: PartialOrd + Copy>(xs: &[T], ys: &[T]) -> i8 {
    for (x, y) in xs.iter().zip(ys.iter()) {
        let c = x.partial_cmp(y).map(|o| o as i8).unwrap_or_else(|| {
            match (x.partial_cmp(y), y.partial_cmp(x)) {
                _ => 0,
            }
        });
        if c != 0 {
            return c;
        }
    }
    xs.len().cmp(&ys.len()) as i8
}

fn cmp_ref_slices<T: Transcendental>(
    arena: &Arena<Value<T>>,
    xs: &[ArenaRef],
    ys: &[ArenaRef],
) -> i8 {
    for (i, x) in xs.iter().enumerate() {
        let Some(y) = ys.get(i) else {
            return 1;
        };
        let c = value_cmp(arena, *x, *y);
        if c != 0 {
            return c;
        }
    }
    xs.len().cmp(&ys.len()) as i8
}

fn kind_rank<T: Transcendental>(v: &Value<T>) -> i8 {
    use Value::*;
    match v {
        // Rank 0 belonged to the retired inline boolean arm. A boolean is now a
        // `Sum` like every other constructor value and takes the `Sum` rank;
        // the slot stays vacant rather than renumbering every later kind.
        IntHash(_) => 1,
        DoubleHash(_) => 2,
        CharHash(_) => 2,
        String(_) => 3,
        Bytes(_) => 3,
        Sum(..) => 5,
        Map { .. } => 8,
        Set { .. } => 9,
        Callable { .. } => 10,
        Void => 11,
        ThunkCell(_) => 12,
        Bottom => 13,
        Cons(..) => 14,
        Nil => 15,
        Buffer(_) => 16,
        Opaque(_) => 17,
        // Array sits at the end rather than in the collection cluster: a fresh
        // variant, so appending preserves every existing rank and keeps all
        // previously-built values' cross-kind order stable.
        Array { .. } => 18,
        BuiltinCallable { .. } => 10,
        // A built-in handle ranks with the other callables: comparing two
        // algorithms is not a user-visible operation, and grouping it here
        // keeps every existing rank stable.
        Builtin { .. } => 10,
        // The retry signal is not user-comparable either; it ranks with the
        // callables for the same reason (no program orders it).
        Retry => 10,
    }
}

/// The arithmetic operator of an `Op::Builtin` arithmetic primitive.
#[derive(Debug, Clone, Copy)]
enum ValueArith {
    Add,
    Sub,
    Mul,
    Div,
    /// `quot`: truncated toward zero (Report §6.4.2).
    Quot,
    /// `rem`: `a - (a quot b) * b`, the DIVIDEND's sign.
    Rem,
    /// `div`: truncated toward negative infinity.
    IntDiv,
    /// `mod`: `a - (a div b) * b`, the DIVISOR's sign.
    Mod,
}

/// Integer division and its remainder, with the sign rule the Report names.
///
/// Report §6.4.2: `quot` truncates toward ZERO and `div` toward NEGATIVE
/// INFINITY, and the two laws are
///   `(x quot y) * y + (x rem y) == x`
///   `(x div  y) * y + (x mod y) == x`
/// so `rem` takes the DIVIDEND's sign and `mod` the DIVISOR's. Measured GHC
/// 9.10.3 at `Int`: `(-7) quot 2 = -3`, `(-7) rem 2 = -1`,
/// `(-7) div 2 = -4`, `(-7) mod 2 = 1`.
fn integer_quot_rem(a: i64, b: i64) -> (i64, i64) {
    // Rust's `/` and `%` on integers ARE `quot`/`rem` (truncating), so the
    // zero case is the only extra rule.
    (a / b, a % b)
}

fn integer_div_mod(a: i64, b: i64) -> (i64, i64) {
    let (q, r) = integer_quot_rem(a, b);
    // Floor division: when the remainder is non-zero and its sign differs from
    // the divisor's, step the quotient down and the remainder up.
    if r != 0 && ((r < 0) != (b < 0)) {
        (q - 1, r + b)
    } else {
        (q, r)
    }
}

fn bigint_div_mod(a: &BigInt, b: &BigInt) -> (BigInt, BigInt) {
    let (q, r) = (a / b, a % b);
    if !r.is_zero() && ((r < BigInt::from(0)) != (b < &BigInt::from(0))) {
        (q - 1, r + b)
    } else {
        (q, r)
    }
}

/// A forced value-arithmetic operand, keeping the Int/Double KIND so integer
/// arithmetic can stay on the Int track.
///
/// `Bottom` propagates through strict arithmetic. An ABSENT slot (an operand
/// register that was never bound) or a non-numeric value is a FAULT, not a
/// zero: silently reading it as `0.0` turns every upstream "this operation
/// produced no result" into a plausible-looking number, which is exactly the
/// "silent partial support" the conformance rule forbids. See
/// [`ArithmeticOperand::Absent`].
enum ArithmeticOperand {
    Int(i64),
    Integer(BigInt),
    /// An exact `Rational`: the payload a fractional literal carries into
    /// `fromRational` (Haskell 2010 §6.4.1).
    Rational(BigRational),
    Double(f64),
    Bottom,
    /// The register held nothing, or held a non-numeric value. The caller
    /// latches a value-track fault; it must NOT substitute a number.
    Absent,
}

/// Read a declared two-`Integer`-field value (`data Ratio a = a :% a`) as an
/// exact rational.
///
/// `Ratio` is an ordinary declared `data` type, so a runtime `Ratio` is a
/// `Sum` with two payload fields — the same shape every other constructor
/// builds. The zero denominator is `Ratio`'s own bottom; anything whose fields
/// are not `Integer` constructors is not a ratio at all.
fn ratio_operand<T: Transcendental>(
    arena: &Arena<Value<T>>,
    r: ArenaRef,
) -> Option<ArithmeticOperand> {
    let Some(Value::Sum(_, fields)) = arena.get(r) else {
        return None;
    };
    if fields.len() != 2 {
        return None;
    }
    match (integer_of(arena, fields[0]), integer_of(arena, fields[1])) {
        (Some(num), Some(den)) if den != num_bigint::BigInt::ZERO => {
            Some(ArithmeticOperand::Rational(BigRational::new(num, den)))
        }
        (Some(_), Some(_)) => Some(ArithmeticOperand::Bottom),
        _ => None,
    }
}

/// Read a slot as an arithmetic operand of a KNOWN numeric track.
///
/// This is the type-directed read: the instruction says which type the instance
/// computes on (`Int`, `Integer`, `Double`, `Buffer`), and the value is decoded
/// as THAT type. It replaces the shape-guessing read for arithmetic, which could
/// not tell a declared `data` (`Sum(tag, fields)` — `Ratio`, a user type) from
/// `Integer` (`Sum(tag, fields)` with an `IS`/`IP`/`IN` tag), because both are
/// the same runtime shape and are distinguished only by TYPE.
///
/// `Buffer` has no scalar operand, so it falls through to the untagged read; the
/// instruction family that reaches here is scalar arithmetic, and a buffer
/// operand takes the element-wise instruction instead.
fn arithmetic_operand_as<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    reg: usize,
    target: crate::ir::ValueTyTag,
    drops: &mut Vec<ArenaRef>,
) -> ArithmeticOperand {
    let Some(r) = world.value_regs.get(reg).copied().flatten() else {
        return ArithmeticOperand::Absent;
    };
    let head = force(ir, world, r, drops);
    match world.arena.get(head) {
        Some(Value::Bottom) => ArithmeticOperand::Bottom,
        // A bare payload can only come from hand-written IR (H2010 has no
        // lifted `Int#`/`Double#`), but reading it is harmless and keeps such
        // IR working.
        Some(Value::IntHash(i)) => ArithmeticOperand::Int(*i),
        Some(Value::DoubleHash(f)) => ArithmeticOperand::Double(*f),
        // Every LIFTED type is a constructor application, so the payload is one
        // field down. `D#` is checked FIRST because it is unambiguous: `data
        // Double = D# Double#` is the only type with an unboxed-double payload,
        // whereas `I#` and `IS` share BOTH tag 0 and an `Int#` payload (measured
        // on GHC 9.10.3) and are told apart only by the static type — which is
        // exactly what `target` carries.
        //
        // Measured before this ordering: the recursive `f n = if n == 0.0 then
        // 0.0 else f (n - 1.0)` resolves its `n` to `Integer` (§4.3.4
        // defaulting) while the literal `1.0` is a `D#`, so a `Double` sum was
        // fed to the `Integer` arm, `integer_of` answered `None`, and the run
        // died with "arithmetic operand is absent" — a fault HEAD never showed
        // because a bare `Value::Double` leaf matched before the sum arm.
        Some(Value::Sum(_, fields)) => {
            match fields.first().and_then(|p| world.arena.get(*p)) {
                Some(Value::DoubleHash(f)) => ArithmeticOperand::Double(*f),
                Some(_) => match target {
                    crate::ir::ValueTyTag::Int => integer_of(&world.arena, head)
                        .and_then(|i| i64::try_from(i).ok())
                        .map(ArithmeticOperand::Int)
                        .unwrap_or(ArithmeticOperand::Absent),
                    crate::ir::ValueTyTag::Integer => integer_of(&world.arena, head)
                        .map(ArithmeticOperand::Integer)
                        .unwrap_or(ArithmeticOperand::Absent),
                    // A `Double`-tracked sum without a `D#` payload is a declared
                    // `data` that the program typed as `Double`: a lowering bug.
                    crate::ir::ValueTyTag::Double | crate::ir::ValueTyTag::Buffer => {
                        ArithmeticOperand::Absent
                    }
                },
                None => ArithmeticOperand::Absent,
            }
        }
        _ => ArithmeticOperand::Absent,
    }
}

/// Force a slot's value and classify it as an arithmetic operand. The operand
/// is read exactly once (forcing may replace the slot's ref), so callers must
/// not re-read the same register.
/// The `ArenaRef` a register holds, as the `Option` the value helpers expect.
///
/// The ONE bridge from register addressing to value addressing. Call sites that
/// still name a register go through it; the stack rewrite deletes them by
/// passing the value directly.
fn operand_ref<T: Transcendental, const BUF: usize>(
    world: &WorldState<T, BUF>,
    reg: usize,
) -> Option<ArenaRef> {
    world.value_regs.get(reg).copied().flatten()
}

fn arithmetic_operand<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: Option<ArenaRef>,
    drops: &mut Vec<ArenaRef>,
) -> ArithmeticOperand {
    let Some(r) = r else {
        return ArithmeticOperand::Absent;
    };
    let head = force(ir, world, r, drops);
    match world.arena.get(head) {
        Some(Value::Bottom) => ArithmeticOperand::Bottom,
        Some(Value::IntHash(i)) => ArithmeticOperand::Int(*i),
        // A `Sum` is a LIFTED value, and which declared type it is cannot be
        // recovered from its tag: measured on GHC 9.10.3, `data Int = I# Int#`
        // and `data Integer = IS Int# | …` both use tag 0 over an `Int#`
        // payload, and a user `data Ratio a = a :% a` also uses tag 0. Only the
        // static type tells them apart, which is exactly why this UNTAGGED
        // reader classifies by the PAYLOAD it finds and never claims a type it
        // cannot know:
        //
        // - `Int#` → an integral value that fits a machine word (exact for every
        //   `Int`, and for every `Integer` the `IS` constructor holds);
        // - `ByteArray#` under an `Integer` tag → the exact bignum;
        // - `Double#` → `Double` (`D#` is tag 0 over an unboxed double);
        // - two integral fields with a non-zero denominator → `Ratio`.
        //
        // Measured before this: `1.0 :: Double` is `Sum(0, [Double#])`, so the
        // old order (`integer_of`, then `ratio_operand`) answered `Absent` for
        // every `Double` and arithmetic faulted out.
        Some(Value::Sum(_tag, fields)) => {
            match fields.first().and_then(|p| world.arena.get(*p)) {
                // `D# Double#` — one constructor, tag 0, over an unboxed double.
                Some(Value::DoubleHash(f)) => ArithmeticOperand::Double(*f),
                // `I# Int#`, `IS Int#` and the `IP`/`IN` bignums all decode
                // through the ONE `Integer` reader, which reads the tag. It is
                // exact for every one of them — and the ORIGINAL order
                // (`integer_of`, then `Ratio`), so nothing but the `Double` arm
                // changes here.
                //
                // Measured why `Double` had to move FIRST: `1.0 :: Double` is
                // `Sum(0, [D# …])`, so the old order answered `Absent` for every
                // `Double` and arithmetic faulted out.
                _ => match integer_of(&world.arena, head) {
                    Some(i) => ArithmeticOperand::Integer(i),
                    // A declared `data` whose fields are not an `Integer`
                    // payload: the two-field `Ratio` case (`data Ratio a =
                    // a :% a`, tag 0).
                    None => ratio_operand(&world.arena, head).unwrap_or(ArithmeticOperand::Absent),
                },
            }
        }
        Some(Value::DoubleHash(f)) => ArithmeticOperand::Double(*f),
        _ => ArithmeticOperand::Absent,
    }
}

/// A whole block filled with one sample — a buffer's `fromInteger`.
fn alloc_buffer_filled<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    f: f64,
) -> Option<ArenaRef> {
    let n = world.block_len;
    let value = T::from_f64(f);
    let page = take_buffer_page(ir, world)?;
    page.with_data_mut(|b| b[..n].fill(value));
    alloc_owned(ir, world, Value::Buffer(page))
}

/// An element-wise ring operation over two blocks.
fn buffer_bin_op<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
    op: BinArith,
) -> Option<ArenaRef> {
    let (Some(&ar), Some(&br)) = (args.first(), args.get(1)) else {
        latch_fault(ir, world, "a binary buffer operation needs two operands");
        return None;
    };
    // A scalar operand is materialized as a constant block, exactly as the
    // instruction path does — `b + 1.0` is legal and means "add 1 to every
    // sample".
    // `buffer_page` takes the ARENA ref and faults on a non-buffer; a scalar
    // operand is not accepted here, and the declaration's signature makes that
    // unreachable (`(+) :: fb -> fb -> fb`).
    let a = buffer_page(ir, world, Some(ar));
    let b = buffer_page(ir, world, Some(br));
    let n = world.block_len;
    let di = take_buffer_page(ir, world)?;
    let mut sa = [T::ZERO; BUF];
    let mut sb = [T::ZERO; BUF];
    a.with_data(|s| sa[..n].copy_from_slice(&s[..n]));
    b.with_data(|s| sb[..n].copy_from_slice(&s[..n]));
    di.with_data_mut(|out| match op {
        BinArith::Add => {
            for i in 0..n {
                out[i] = sa[i] + sb[i];
            }
        }
        BinArith::Sub => {
            for i in 0..n {
                out[i] = sa[i] - sb[i];
            }
        }
        BinArith::Mul => {
            for i in 0..n {
                out[i] = sa[i] * sb[i];
            }
        }
        BinArith::Div => {
            for i in 0..n {
                out[i] = sa[i] / sb[i];
            }
        }
        _ => {}
    });
    alloc_owned(ir, world, Value::Buffer(di))
}

/// `fromInteger`'s conversion, as a VALUE operation: the argument is an
/// `Integer`, the result is built on `target`'s track.
///
/// The instruction path ([`exec_value_from_integer`]) writes a register; a
/// `Decl::Builtin` returns a value, so the conversion is factored here and both
/// callers share it.
fn alloc_from_integer<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    arg: ArenaRef,
    target: crate::ir::ValueTyTag,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    match target {
        crate::ir::ValueTyTag::Int => {
            let v = integer_of(&world.arena, arg)?;
            alloc_int(ir, world, crate::lower::literal_to_i64(&v))
        }
        crate::ir::ValueTyTag::Integer => {
            let v = integer_of(&world.arena, arg)?;
            alloc_integer(ir, world, v)
        }
        crate::ir::ValueTyTag::Double => {
            let v = integer_of(&world.arena, arg)?;
            alloc_double(ir, world, integer_to_f64(&v))
        }
        crate::ir::ValueTyTag::Buffer => None,
    }
}

/// `fromRational`'s conversion: an exact `Ratio` to the `Double` track.
fn alloc_from_rational<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    arg: ArenaRef,
    target: crate::ir::ValueTyTag,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    if !matches!(target, crate::ir::ValueTyTag::Double) {
        return None;
    }
    let Some(ArithmeticOperand::Rational(r)) = ratio_operand(&world.arena, arg) else {
        // A zero denominator is BOTTOM, not a value: the `Ratio` smart
        // constructor refuses it, so reaching here means the value could not
        // have been built.
        return None;
    };
    // Exact ratio -> f64, correctly rounded: the parts are integers, so each
    // converts by its decimal text and the division rounds once.
    use num_traits::ToPrimitive;
    let f = r.numer().to_f64()? / r.denom().to_f64()?;
    alloc_double(ir, world, f)
}

/// An `Integer` as `f64`, CORRECTLY ROUNDED (the decimal text parses exactly),
/// which is what `num_bigint`'s `to_f64` does not do.
fn integer_to_f64(v: &BigInt) -> f64 {
    v.to_str_radix(10)
        .parse::<f64>()
        .expect("decimal integer text always parses as f64")
}

/// The three binary helpers the per-type ring operations run on.
///
/// Each takes the operands on ITS OWN track — that is the whole point of the
/// split: `Int` wraps, `Integer` is exact, `Double` is `f64`, and the three
/// share runtime shapes (an `Int` and an `IS`-held `Integer` are the same `Sum`
/// tag over the same `IntHash`). A wrong operand is a FAULT, never a value: a
/// `Double` reaching `__add_int` means lowering chose the wrong declaration.
fn scalar_bin_int<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
    f: impl Fn(i64, i64) -> i64,
) -> Option<ArenaRef> {
    let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
        latch_fault(ir, world, "a binary operation needs two operands");
        return None;
    };
    let (x, y) = (un_int_hash(&world.arena, a), un_int_hash(&world.arena, b));
    match (x, y) {
        (Some(x), Some(y)) => alloc_int(ir, world, f(x, y)),
        _ => {
            latch_fault(ir, world, "`Int` arithmetic needs `Int` operands");
            None
        }
    }
}

/// A binary `Int` operation that may be UNDEFINED (`quot`/`rem` by zero,
/// `minBound quot -1`), answering a clean fault instead of panicking.
fn scalar_bin_int_checked<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
    f: impl Fn(i64, i64) -> Option<i64>,
) -> Option<ArenaRef> {
    let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
        latch_fault(ir, world, "a binary operation needs two operands");
        return None;
    };
    let (x, y) = (un_int_hash(&world.arena, a), un_int_hash(&world.arena, b));
    match (x, y) {
        (Some(x), Some(y)) => match f(x, y) {
            Some(v) => alloc_int(ir, world, v),
            None => {
                latch_fault(ir, world, "`Int` division: divide by zero or overflow");
                None
            }
        },
        _ => {
            latch_fault(ir, world, "`Int` division needs `Int` operands");
            None
        }
    }
}

/// A binary `Integer` operation that may be undefined (division by zero).
fn scalar_bin_integer_checked<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
    f: impl Fn(BigInt, BigInt) -> Option<BigInt>,
) -> Option<ArenaRef> {
    let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
        latch_fault(ir, world, "a binary operation needs two operands");
        return None;
    };
    let (x, y) = (integer_of(&world.arena, a), integer_of(&world.arena, b));
    match (x, y) {
        (Some(x), Some(y)) => match f(x, y) {
            Some(v) => alloc_integer(ir, world, v),
            None => {
                latch_fault(ir, world, "`Integer` division by zero");
                None
            }
        },
        _ => {
            latch_fault(ir, world, "`Integer` division needs `Integer` operands");
            None
        }
    }
}

/// `div` for `Int`: division truncated toward NEGATIVE INFINITY (§6.4.2), so
/// `(-7) div 2` is `-4` where `quot` answers `-3`.
fn int_div_floor(a: i64, b: i64) -> Option<i64> {
    let q = a.checked_div(b)?;
    let r = a.checked_rem(b)?;
    // A non-zero remainder with the opposite sign to the divisor means the
    // truncated quotient is one too large (toward zero).
    Some(if r != 0 && ((r < 0) != (b < 0)) {
        q - 1
    } else {
        q
    })
}

/// `mod` for `Int`: the remainder of `div`, so it carries the DIVISOR's sign.
fn int_mod_floor(a: i64, b: i64) -> Option<i64> {
    let r = a.checked_rem(b)?;
    Some(if r != 0 && ((r < 0) != (b < 0)) {
        r + b
    } else {
        r
    })
}

/// `div` for `Integer`, the same rounding as [`int_div_floor`] at any width.
fn integer_div_floor(a: BigInt, b: BigInt) -> BigInt {
    let q = &a / &b;
    let r = &a % &b;
    if r != BigInt::from(0) && ((r < BigInt::from(0)) != (b < BigInt::from(0))) {
        q - 1
    } else {
        q
    }
}

/// `mod` for `Integer`: the remainder of `div`.
fn integer_mod_floor(a: BigInt, b: BigInt) -> BigInt {
    let r = &a % &b;
    if r != BigInt::from(0) && ((r < BigInt::from(0)) != (b < BigInt::from(0))) {
        r + b
    } else {
        r
    }
}

fn scalar_bin_integer<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
    f: impl Fn(BigInt, BigInt) -> BigInt,
) -> Option<ArenaRef> {
    let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
        latch_fault(ir, world, "a binary operation needs two operands");
        return None;
    };
    match (integer_of(&world.arena, a), integer_of(&world.arena, b)) {
        (Some(x), Some(y)) => alloc_integer(ir, world, f(x, y)),
        _ => {
            latch_fault(ir, world, "`Integer` arithmetic needs `Integer` operands");
            None
        }
    }
}

fn scalar_bin_double<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
    f: impl Fn(f64, f64) -> f64,
) -> Option<ArenaRef> {
    let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
        latch_fault(ir, world, "a binary operation needs two operands");
        return None;
    };
    match (
        double_operand(ir, world, Some(a), drops),
        double_operand(ir, world, Some(b), drops),
    ) {
        (Some(x), Some(y)) => alloc_double(ir, world, f(x, y)),
        _ => {
            latch_fault(ir, world, "`Double` arithmetic needs `Double` operands");
            None
        }
    }
}

/// The `f64` a LIFTED `Double` carries: one projection down from `D#`.
///
/// The declared `*Double` operations take a lifted operand, so the payload is
/// behind the constructor — `value_to_f64` reads a BARE `DoubleHash`, which only
/// hand-written IR puts in a value position. Going through
/// [`arithmetic_operand`] is what makes the read agree with the binary
/// operations.
fn double_operand<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: Option<ArenaRef>,
    drops: &mut Vec<ArenaRef>,
) -> Option<f64> {
    match arithmetic_operand(ir, world, r, drops) {
        ArithmeticOperand::Double(f) => Some(f),
        _ => None,
    }
}

/// Read a scalar value as `f64`: a Double reads directly, an Int widens.
/// Non-numeric values (records, sums, closures, `Void`) read as `None`.
///
/// A LIFTED number is a constructor application (`data Double = D# Double#`),
/// so the payload sits one projection down; `un_double_hash` performs it. A bare
/// `Value::DoubleHash` is the UNLIFTED `Double#`, which only hand-written IR can
/// put in a value position.
fn value_to_f64<T: Transcendental>(v: &Value<T>) -> Option<f64> {
    match v {
        Value::DoubleHash(f) => Some(*f),
        Value::IntHash(i) => Some(*i as f64),
        _ => None,
    }
}

/// Execute one value-track arithmetic instruction and store the result in
/// `dst`.
///
/// The result keeps the operands' numeric TRACK. Three tracks exist:
///
/// - `Int`: when BOTH operands are `Value::Int` and the operation is `+`, `-`,
///   or `*`, the result is a `Value::Int` (wrapping, so a pathological overflow
///   cannot panic a debug build).
/// - `Integer`: when BOTH operands are `Value::Integer`, `+`/`-`/`*` compute
///   exactly (no wrapping, no `f64` round-trip) and yield a `Value::Integer`.
/// - `Double`: a `Double` operand computes in `f64` and yields a `Double`.
///
/// `/` always yields a `Double` — it is float division in this language, and
/// truncating it would silently change `3 / 2`. An `Integer` never reaches the
/// `f64` path: a mixed `Integer`/float (or `Integer`/`Int`) pair latches a fault
/// ("arithmetic mixes an Integer operand with a floating one") rather than
/// rounding a bignum into an `f64`. An unbound or non-numeric slot is likewise
/// a fault, never `0.0`. Lowering makes both operands the same kind — the solved
/// instance fixes `Num a` for both parameters — so a mixed pair means lowering
/// emitted mismatched representations.
///
/// The static type tracks this rule in `lower_primitive_method`'s arithmetic
/// kernel (`Num`'s instance body) — a typed `Int` slot therefore holds a real
/// `Value::Int`, which the flat array primitives require of an offset, and a
/// typed `Integer` slot holds a real `Value::Integer`.
///
/// The operands are read BEFORE any `dst` occupant is released, so `dst` may
/// alias an operand (`dst == a` or `dst == b`) without losing its value.
/// Lowering emits SSA registers (dst is always fresh), but the aliasing-safe
/// order keeps hand-written IR correct. The old occupant, when present, is
/// taken out of the register and queued, so the per-tick register clear cannot
/// drop it a second time.
fn exec_value_arith<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    op: ValueArith,
    dst: usize,
    a: usize,
    b: usize,
    target: crate::ir::ValueTyTag,
    drops: &mut Vec<ArenaRef>,
) {
    // The instance's own type DECIDES how the operands are read. It is not a
    // hint and not a hint-checked-against-shape: a declared `data` value and an
    // `Integer` are both `Sum(tag, fields)` at run time, so shape alone cannot
    // tell `Ratio` from `Integer`. The instruction carries the type, so the
    // read follows it.
    let av = arithmetic_operand_as(ir, world, a, target, drops);
    let bv = arithmetic_operand_as(ir, world, b, target, drops);
    // Release the previous `dst` occupant AFTER the operands are read/forced,
    // so `dst` may alias an operand without losing its value.
    if let Some(r) = world.value_regs.get_mut(dst).and_then(|r| r.take()) {
        drops.push(r);
    }
    // Bottom propagates through strict arithmetic.
    if matches!(av, ArithmeticOperand::Bottom) || matches!(bv, ArithmeticOperand::Bottom) {
        world.value_regs[dst] = alloc_owned(ir, world, Value::Bottom);
        return;
    }
    // An ABSENT operand is a fault, never a zero. This is the single point
    // where "some upstream operation produced no result" would otherwise
    // become a plausible number (`fold … over an unsupported operand * 2.0`
    // printed `0.0`). Latching here means the invariant cannot be forgotten by
    // an operator or a call site added later.
    if matches!(av, ArithmeticOperand::Absent) || matches!(bv, ArithmeticOperand::Absent) {
        latch_fault(
            ir,
            world,
            "arithmetic operand is absent (an operand produced no value)",
        );
        world.value_regs[dst] = None;
        return;
    }
    // Int-preserving `+`/`-`/`*` (see the doc comment above).
    if let (ArithmeticOperand::Int(x), ArithmeticOperand::Int(y)) = (&av, &bv) {
        let int_result = match op {
            ValueArith::Add => Some(x.wrapping_add(*y)),
            ValueArith::Sub => Some(x.wrapping_sub(*y)),
            ValueArith::Mul => Some(x.wrapping_mul(*y)),
            // `Int` divides exactly like `Integer` does: same Report laws, same
            // sign rules, only the width differs.
            ValueArith::Quot | ValueArith::Rem | ValueArith::IntDiv | ValueArith::Mod => {
                if *y == 0 {
                    latch_fault(ir, world, "divide by zero");
                    world.value_regs[dst] = None;
                    return;
                }
                Some(match op {
                    ValueArith::Quot => integer_quot_rem(*x, *y).0,
                    ValueArith::Rem => integer_quot_rem(*x, *y).1,
                    ValueArith::IntDiv => integer_div_mod(*x, *y).0,
                    _ => integer_div_mod(*x, *y).1,
                })
            }
            ValueArith::Div => None,
        };
        if let Some(v) = int_result {
            // The RESULT is a constructor application: `I# (+# a b)`.
            world.value_regs[dst] = alloc_int(ir, world, v);
            return;
        }
    }
    // Exact `Integer` `+`/`-`/`*`: no wrapping, no f64 round-trip. `/` is not
    // available — `Integer` has no `Fractional` instance, so the typed front
    // end never reaches here with `Div`.
    if let (ArithmeticOperand::Integer(x), ArithmeticOperand::Integer(y)) = (&av, &bv) {
        let exact = match op {
            ValueArith::Add => Some(x + y),
            ValueArith::Sub => Some(x - y),
            ValueArith::Mul => Some(x * y),
            // The four `Integral` methods have no float form: they are exact
            // integer operations on the `Integer` track.
            ValueArith::Quot | ValueArith::Rem | ValueArith::IntDiv | ValueArith::Mod => {
                if y.is_zero() {
                    latch_fault(ir, world, "divide by zero");
                    world.value_regs[dst] = None;
                    return;
                }
                let (q, r) = match op {
                    ValueArith::Quot | ValueArith::Rem => (x / y, x % y),
                    _ => bigint_div_mod(x, y),
                };
                Some(match op {
                    ValueArith::Quot | ValueArith::IntDiv => q,
                    _ => r,
                })
            }
            ValueArith::Div => None,
        };
        if let Some(v) = exact {
            world.value_regs[dst] = alloc_integer(ir, world, v);
            return;
        }
    }
    let av = match av {
        ArithmeticOperand::Int(i) => i as f64,
        ArithmeticOperand::Double(f) => f,
        // An `Integer`/`Rational` never mixes with a floating operand: the type
        // system keeps the tracks apart, so reaching here is a lowering bug.
        // Latch a fault rather than silently rounding an exact value into f64.
        ArithmeticOperand::Integer(_) | ArithmeticOperand::Rational(_) => {
            latch_fault(
                ir,
                world,
                "arithmetic mixes an Integer operand with a floating one",
            );
            world.value_regs[dst] = None;
            return;
        }
        ArithmeticOperand::Bottom | ArithmeticOperand::Absent => {
            unreachable!("bottom and absent operands are handled above")
        }
    };
    let bv = match bv {
        ArithmeticOperand::Int(i) => i as f64,
        ArithmeticOperand::Double(f) => f,
        // See the `av` arm above: mixed-kind arithmetic is a fault, not a
        // rounding.
        ArithmeticOperand::Integer(_) | ArithmeticOperand::Rational(_) => {
            latch_fault(
                ir,
                world,
                "arithmetic mixes an Integer operand with a floating one",
            );
            world.value_regs[dst] = None;
            return;
        }
        ArithmeticOperand::Bottom | ArithmeticOperand::Absent => {
            unreachable!("bottom and absent operands are handled above")
        }
    };
    let result = match op {
        ValueArith::Add => av + bv,
        ValueArith::Sub => av - bv,
        ValueArith::Mul => av * bv,
        ValueArith::Div => av / bv,
        // The `Integral` methods never reach the float track: reaching here
        // means the typed front end let a fractional type through, which is the
        // fault below rather than a silently truncated quotient.
        ValueArith::Quot | ValueArith::Rem | ValueArith::IntDiv | ValueArith::Mod => {
            latch_fault(ir, world, "an `Integral` method reached the floating track");
            world.value_regs[dst] = None;
            return;
        }
    };
    // The RESULT is a constructor application: `D# (+## a b)`.
    world.value_regs[dst] = alloc_double(ir, world, result);
}

/// The unary numeric operation of an `Op::Builtin` numeric primitive
/// instruction — the scalar half of the operand dispatch.
///
/// The four operations share one executor because they share one rule: the
/// operation acts on the operand's OWN numeric track and never widens. The
/// buffer half lives in [`exec_value_buffer_un`] and dispatches on
/// `Value::Buffer` before this function is reached.
#[derive(Debug, Clone, Copy)]
enum ValueUnOp {
    Negate,
    Abs,
    Signum,
    Recip,
}

/// The PAGE an element-wise unary operation produces, or `None` after latching.
///
/// Split from [`exec_value_buffer_unary`] because the CALLABLE path has no
/// destination REGISTER: a `Decl::Builtin`'s result is a value, so the op must
/// be able to hand back the page itself. One implementation, two consumers.
fn buffer_unary_page<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    op: ValueUnOp,
    src_idx: rill_core::memory::RegionHandle<T>,
) -> Option<rill_core::memory::RegionHandle<T>> {
    let n = world.block_len;
    let di = take_buffer_page(ir, world)?;
    let mut scratch = [T::ZERO; BUF];
    src_idx.with_data(|s| scratch[..n].copy_from_slice(&s[..n]));
    di.with_data_mut(|b| match op {
        ValueUnOp::Negate => apply_un_slice(UnOp::Neg, &scratch[..n], &mut b[..n]),
        ValueUnOp::Abs => apply_un_slice(UnOp::Abs, &scratch[..n], &mut b[..n]),
        ValueUnOp::Signum => {
            for (o, &x) in b[..n].iter_mut().zip(scratch[..n].iter()) {
                *o = signum_sample(x);
            }
        }
        ValueUnOp::Recip => {
            for (o, &x) in b[..n].iter_mut().zip(scratch[..n].iter()) {
                *o = T::ONE / x;
            }
        }
    });
    Some(di)
}

/// Take a fresh page for a buffer constructor, or fault.
///
/// A buffer value carries its page (`Value::Buffer(RegionHandle<T>)`), and the
/// page is assigned here by the pool — never derived from a value-register
/// number. That coupling
/// is what made a buffer built inside a call frame address outside the table
/// (OD-77); a constructor that cannot get a page faults instead.
fn take_buffer_page<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
) -> Option<rill_core::memory::RegionHandle<T>> {
    match world.page_pool.take() {
        Some(id) => Some(id),
        None => {
            latch_fault(ir, world, "buffer page pool exhausted");
            None
        }
    }
}

/// [`signum_f64`] on the generic sample type, so the buffer path agrees with
/// the scalar path element for element (the `f32::signum` Rust provides would
/// answer `1.0` for a zero sample).
fn signum_sample<T: Transcendental>(x: T) -> T {
    if x < T::ZERO {
        T::ZERO - T::ONE
    } else if x > T::ZERO {
        T::ONE
    } else {
        x
    }
}

/// Execute an `Op::Builtin(FromInteger*)` conversion and store the result
/// in `dst`.
///
/// `target` names the numeric track to build; the source is an `Int` or an
/// `Integer` and never a `Double` (a `fromInteger` with a float argument is a
/// lowering bug, not a rounding request).
///
/// `dst`/`src` are FRAGMENT-RELATIVE registers and `base` is their offset into
/// the world's register store: the `Buffer` arm resolves its destination
/// through [`buffer_page`] with the same `(relative, base)` convention
/// `Op::BufferUn` uses.
fn exec_value_from_integer<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    dst: usize,
    src: usize,
    target: crate::ir::ValueTyTag,
    base: usize,
    drops: &mut Vec<ArenaRef>,
) {
    let v = arithmetic_operand(ir, world, operand_ref(world, src + base), drops);
    // Release the previous `dst` occupant AFTER the operand is read.
    if let Some(r) = world.value_regs.get_mut(dst + base).and_then(|r| r.take()) {
        drops.push(r);
    }
    if matches!(v, ArithmeticOperand::Bottom) {
        world.value_regs[dst + base] = alloc_owned(ir, world, Value::Bottom);
        return;
    }
    // The exact `BigInt`/`i64` the target needs, computed WITHOUT an `f64`
    // round-trip on the `Integer`/`Buffer` tracks.
    match target {
        // `fromInteger :: Integer -> Int`: the ONE truncation boundary
        // (`literal_to_i64`'s arithmetic) applied to the literal's EXACT
        // payload, so `123456789012345678901234567890 :: Int` keeps GHC's low-
        // 64-bit answer.
        // `Int` as the TARGET is reached from `fromEnum :: a -> Int` and from a
        // FIXED `Int` position: both narrow a lifted `Integer` to a machine word
        // and then lift it with `I#` (see `ValueConstructSum`).
        //
        // The DOMAIN is an `Integer` only. Measured on GHC 9.10.3 in plain
        // Haskell 2010: `fromInteger :: Integer -> a` is
        // `Couldn't match expected type 'Integer' with actual type 'Int'` when
        // handed an `Int`, and `Integer`'s constructors are exactly
        // `IS`/`IP`/`IN` — nothing else MAY arrive here. An `Int` operand is a
        // LOWERING BUG, not a value: `toInteger` (the opposite direction) is
        // `ValueTyTag::Integer`'s `Int` arm below, and there the input really is
        // an `Int`.
        crate::ir::ValueTyTag::Int => {
            let out = match v {
                ArithmeticOperand::Integer(ref i) => crate::lower::literal_to_i64(i),
                _ => {
                    latch_fault(
                        ir,
                        world,
                        "`fromInteger` takes an `Integer` (its domain is `IS`/`IP`/`IN`); \
                         an `Int` operand is a lowering bug",
                    );
                    world.value_regs[dst + base] = None;
                    return;
                }
            };
            // LIFTED: `I# out#` — `data Int = I# Int#`. `fromInteger`'s RESULT
            // is a value of the target type, and a value carries its
            // constructor. GHC measures `fromInteger @Double 3` as `D# 3.0##`
            // at -O2 and as a call whose field body builds the constructor at
            // -O0; rill builds that body here (`__from_integer_double`), so the
            // constructor is this function's business.
            world.value_regs[dst + base] = alloc_int(ir, world, out);
        }
        crate::ir::ValueTyTag::Integer => {
            let out = match v {
                ArithmeticOperand::Int(i) => BigInt::from(i),
                ArithmeticOperand::Integer(i) => i,
                _ => {
                    latch_fault(
                        ir,
                        world,
                        "`fromInteger` needs an integer operand (an Int or an Integer)",
                    );
                    world.value_regs[dst + base] = None;
                    return;
                }
            };
            world.value_regs[dst + base] = alloc_integer(ir, world, out);
        }
        crate::ir::ValueTyTag::Double => {
            let out = match v {
                ArithmeticOperand::Int(i) => i as f64,
                // Correctly rounded, saturating outside `f64`'s range — the
                // same conversion `literal_to_f64` performs at lowering time,
                // so a literal and a computed `Integer` agree. `num_bigint`'s
                // `to_f64` truncates the mantissa instead of rounding.
                ArithmeticOperand::Integer(ref i) => i
                    .to_str_radix(10)
                    .parse::<f64>()
                    .expect("decimal integer text always parses as f64"),
                _ => {
                    latch_fault(
                        ir,
                        world,
                        "`fromInteger` needs an integer operand (an Int or an Integer)",
                    );
                    world.value_regs[dst + base] = None;
                    return;
                }
            };
            // LIFTED: `D# out##`, for the same reason as the `Int` arm.
            world.value_regs[dst + base] = alloc_double(ir, world, out);
        }
        crate::ir::ValueTyTag::Buffer => {
            let out = match v {
                ArithmeticOperand::Int(i) => T::from_f64(i as f64),
                ArithmeticOperand::Integer(ref i) => T::from_f64(
                    i.to_str_radix(10)
                        .parse::<f64>()
                        .expect("decimal integer text always parses as f64"),
                ),
                _ => {
                    latch_fault(
                        ir,
                        world,
                        "`fromInteger` needs an integer operand (an Int or an Integer)",
                    );
                    world.value_regs[dst + base] = None;
                    return;
                }
            };
            let n = world.block_len;
            let Some(di) = take_buffer_page(ir, world) else {
                return;
            };
            di.with_data_mut(|b| b[..n].fill(out));
            world.value_regs[dst + base] = alloc_owned(ir, world, Value::Buffer(di));
        }
    }
}

/// Execute an `Op::Builtin(FromRational*)` conversion and store the result
/// in `dst`.
///
/// The source is an exact rational decoded from a declared `Ratio` value
/// (`data Ratio a = a :% a`) and `target` names the numeric track to build. `Double` is the one scalar target — the only `Fractional`
/// instance without a source body — and it performs the SAME correctly-rounded
/// conversion `literal_to_f64`/`rational_to_f64` performs, so a literal and a
/// computed rational agree. The `Buffer` target fills the whole block, the
/// numeric-constant behaviour a buffer's `Num`/`Fractional` instance has.
fn exec_value_from_rational<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    dst: usize,
    src: usize,
    target: crate::ir::ValueTyTag,
    base: usize,
    drops: &mut Vec<ArenaRef>,
) {
    let v = arithmetic_operand(ir, world, operand_ref(world, src + base), drops);
    // Release the previous `dst` occupant AFTER the operand is read.
    if let Some(r) = world.value_regs.get_mut(dst + base).and_then(|r| r.take()) {
        drops.push(r);
    }
    match v {
        ArithmeticOperand::Bottom => {
            world.value_regs[dst + base] = alloc_owned(ir, world, Value::Bottom);
        }
        ArithmeticOperand::Rational(ref r) => {
            let exact = r.to_f64().unwrap_or(f64::NAN);
            match target {
                crate::ir::ValueTyTag::Buffer => {
                    let out = T::from_f64(exact);
                    let n = world.block_len;
                    let Some(di) = take_buffer_page(ir, world) else {
                        return;
                    };
                    di.with_data_mut(|b| b[..n].fill(out));
                    world.value_regs[dst + base] = alloc_owned(ir, world, Value::Buffer(di));
                }
                // `Integer` has no `Fractional` instance (Haskell 2010 §6.4.4),
                // so a `Rational` reaching it is a typing bug: keep the only
                // honest answer rather than silently truncating.
                _ => {
                    world.value_regs[dst + base] = alloc_double(ir, world, exact);
                }
            }
        }
        // An `Int`/`Integer`/`Double` operand is a lowering bug — a
        // `fromRational` whose argument was not the literal payload.
        _ => {
            latch_fault(ir, world, "`fromRational` needs a Rational operand");
            world.value_regs[dst + base] = None;
        }
    }
}

/// Allocate a fresh `Value::Bottom` slot. `None` on arena exhaustion (a
/// build-time budget bug — `debug_assert!` flags it; the caller falls back to
/// a value it already holds).
fn try_alloc_bottom<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
) -> Option<ArenaRef> {
    match world.arena.alloc(Value::Bottom) {
        Ok(b) => Some(b),
        Err(_) => {
            latch_exhaustion(ir, world, "value arena capacity");
            None
        }
    }
}

/// Write `Value::Bottom` into `dst`, releasing the previous occupant.
fn write_bottom<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    dst: usize,
    drops: &mut Vec<ArenaRef>,
) {
    if let Some(old) = world.value_regs.get_mut(dst).and_then(|r| r.take()) {
        drops.push(old);
    }
    world.value_regs[dst] = try_alloc_bottom(ir, world);
}

/// A BOTTOM value as a return value, for the paths that used to `write_bottom`
/// into a destination register.
fn write_bottom_value<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    _drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    try_alloc_bottom(ir, world)
}

/// Force a value register's operand to WHNF and return the head ref.
///
/// The returned ref is a BORROWED view — the memo cell (or the caller's own
/// operand) owns it. A caller that stores the ref must `copy` it first; a
/// caller that only reads it must not drop it. `None` when the register is
/// unbound.
fn forced_operand<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    reg: usize,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let r = world.value_regs.get(reg).copied().flatten()?;
    Some(force(ir, world, r, drops))
}

fn exec_stmt<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    stmt: &Stmt,
    base: usize,
    drops: &mut Vec<ArenaRef>,
) {
    let Stmt::Let { dst, rhs } = stmt;
    match rhs {
        Rhs::Atom(Atom::Lit(lit)) => {
            let v = match lit {
                Lit::Int(i) => alloc_owned(ir, world, Value::IntHash(*i)),
                Lit::Double(f) => alloc_owned(ir, world, Value::DoubleHash(*f)),
                Lit::Char(c) => alloc_owned(ir, world, Value::IntHash(*c as i64)),
                Lit::Bytes(b) => alloc_owned(ir, world, Value::Bytes(Box::new(b.clone()))),
            };
            if let Some(d) = *dst {
                world.value_regs[d + base] = v;
            }
        }
        Rhs::Atom(Atom::Reg(r)) => {
            if let Some(d) = *dst {
                let old = world.value_regs.get(d + base).copied().flatten();
                let copied = world
                    .value_regs
                    .get(*r + base)
                    .copied()
                    .flatten()
                    .and_then(|x| copy_owned(ir, world, x));
                if let Some(o) = old {
                    drops.push(o);
                }
                world.value_regs[d + base] = copied;
            }
        }
        Rhs::Con { tag, fields } => {
            let payload_regs: Vec<usize> = fields.iter().map(atom_reg).collect();
            let payload = &payload_regs;
            let ctor = tag;
            let dst_val = dst.expect("Con statement must bind a register");
            let dst = &dst_val;
            {
                world.value_regs[*dst + base] =
                    if let Some(refs) = read_field_refs(ir, world, payload, base) {
                        alloc_owned(ir, world, Value::Sum(*ctor, refs))
                    } else {
                        None
                    };
            }
        }
        Rhs::Closure {
            fragment,
            captures,
            lazy,
        } => {
            let env_fields_regs: Vec<usize> = captures.iter().map(atom_reg).collect();
            let env_fields = &env_fields_regs;
            let dst_val = dst.expect("Closure statement must bind a register");
            let dst = &dst_val;
            let fragment_val = *fragment as usize;
            let fragment = &fragment_val;
            let lazy = lazy;
            {
                // A callable is a leaf holding the env record ref, the fragment id,
                // and optionally a memo cell. `lazy` distinguishes the two shapes
                // this ONE instruction builds, and they differ by nothing else: an
                // EAGER closure (a function value awaiting application) has no cell,
                // a LAZY binding (a thunk) has one. Measured: the two former
                // instructions built the same `Value::Callable` and differed only in
                // whether they allocated a `ThunkCell(Unforced)` first.
                //
                // The cell is created BEFORE the env so a failure below can drop it;
                // it starts at rc 1 and is referenced only by this callable, so
                // copies SHARE the slot (`copy_owned`) and forcing mutates it in
                // place.
                // Same reason as the suspend path above: `alloc_owned` latches a
                // refused cell, so a lazy closure that cannot be built reports
                // exhaustion instead of leaving `dst` empty and letting the walk
                // keep a stale value.
                let memo = if *lazy {
                    match alloc_owned(ir, world, Value::ThunkCell(ThunkState::Unforced)) {
                        Some(c) => Some(c),
                        None => {
                            world.value_regs[*dst + base] = None;
                            return;
                        }
                    }
                } else {
                    None
                };
                // The env is this instruction's PAYLOAD: the captures are read from
                // their registers here and the record is allocated once, by the
                // callable. A capture register that holds no value was faulted
                // upstream, and that fault is already latched — the closure then has
                // no value either, unless the fragment captures nothing (a `Void`
                // env is sound exactly then, because `run_call` reads no capture
                // cells at all).
                let mut captures: Vec<crate::arena::ArenaRef> =
                    Vec::with_capacity(env_fields.len());
                let mut faulted = false;
                for reg in env_fields {
                    match world.value_regs.get(*reg + base).copied().flatten() {
                        Some(r) => match world.arena.copy(r) {
                            Ok(c) => captures.push(c),
                            Err(_) => {
                                faulted = true;
                                break;
                            }
                        },
                        None => {
                            faulted = true;
                            break;
                        }
                    }
                }
                if faulted {
                    for c in captures {
                        world.arena.drop_ref(c);
                    }
                    if let Some(m) = memo {
                        world.arena.drop_ref(m);
                    }
                    if ir.fragments[*fragment].num_capture_cells != 0 {
                        world.value_regs[*dst + base] = None;
                    } else {
                        world.value_regs[*dst + base] = match world.arena.alloc(Value::Void) {
                            Ok(v) => Some(v),
                            Err(_) => None,
                        };
                    }
                    return;
                }
                let env_ref = match alloc_owned(ir, world, Value::Sum(0, captures)) {
                    Some(r) => r,
                    None => {
                        if let Some(m) = memo {
                            world.arena.drop_ref(m);
                        }
                        world.value_regs[*dst + base] = None;
                        return;
                    }
                };
                world.value_regs[*dst + base] = alloc_owned(
                    ir,
                    world,
                    Value::Callable {
                        fragment: *fragment as u32,
                        env: env_ref,
                        arg: None,
                        cell: memo,
                    },
                );
            }
        }
        Rhs::Prim { op, args } => {
            let arg_regs: Vec<usize> = args.iter().map(atom_reg).collect();
            let args = &arg_regs;
            match op {
                Op::BindCell => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    {
                        // A cell is a fresh slot holding the cell's value directly; the
                        // register owns the cell ref. The CELL sentinel: an unwritten cell,
                        // NOT the unit value — `ValueReadCell` maps it to `0.0`, and `()`
                        // is the declared constructor `Sum(0, [])` built by `alloc_unit`.
                        world.value_regs[*dst + base] = alloc_owned(ir, world, Value::Void);
                    }
                }
                Op::ReadCell(cell) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let cell = cell;
                    {
                        // Inside a fragment (`frag_cells_base < frag_cells.len()`), `cell`
                        // is a CAPTURE index into the current call's env frame — the
                        // lambda's free variables, resolved at `frag_cells_base + cell`.
                        // Otherwise `cell` is a value register holding a cell ref
                        // (main-track reads). `cell` is never a fragment-local register, so
                        // it is NOT offset by `base`.
                        let capture = if world.frag_cells_base < world.frag_cells.len() {
                            Some(world.frag_cells[world.frag_cells_base + *cell])
                        } else {
                            None
                        };
                        match capture.or_else(|| world.value_regs.get(*cell).copied().flatten()) {
                            Some(cr) => {
                                // Copy the value OUT of the cell into a fresh slot: a
                                // read result is a new owner, it does not share. An
                                // uninitialised (Void) cell reads as 0.0 — this is the
                                // do-block/continuation machinery's initial state, NOT an
                                // absent-operand coercion: `ValueBindCell` deliberately
                                // starts a cell as `Void` and the writer fills it on the
                                // same path. (An absent OPERAND is a different case and is
                                // faulted at the arithmetic/list/state-write points.)
                                // Payloads are pooled (no per-tick heap allocation).
                                world.value_regs[*dst + base] =
                                    if matches!(world.arena.get(cr), Some(&Value::Void)) {
                                        alloc_owned(ir, world, Value::DoubleHash(0.0))
                                    } else {
                                        alloc_copy_slot(ir, world, cr)
                                    };
                            }
                            None => world.value_regs[*dst + base] = None,
                        }
                    }
                }
                Op::WriteCell { cell } => {
                    let src_val = args[0];
                    let src = &src_val;
                    let cell = cell;
                    {
                        // Write src's value INTO the existing cell slot, PRESERVING the
                        // cell's identity: any other reference to the cell (an env-record
                        // field capturing a self-cell for a recursive closure) must see
                        // the new value. The old implementation allocated a fresh slot and
                        // updated only the register — captured references went stale and
                        // read the freed slot as Void. Both `cell` and `src` are
                        // fragment-local registers — offset both.
                        if let (Some(cr), Some(sr)) = (
                            world.value_regs[*cell + base],
                            world.value_regs[*src + base],
                        ) {
                            // A safe copy: recount (RC++) the children so the cell owns
                            // them independently of src.
                            let new_value: Option<Value<T>> = match world.arena.get(sr).cloned() {
                                Some(v) => {
                                    recount_children(ir, world, &v);
                                    Some(v.clone())
                                }
                                None => None,
                            };
                            if let Some(nv) = new_value {
                                // Release the old cell value's children, then write the
                                // new value into the same slot.
                                if let Some(old) = world.arena.get(cr).cloned() {
                                    drop_value_children(ir, world, &old);
                                }
                                let _ = world.arena.mutate_slot(cr, |slot| {
                                    *slot = nv;
                                });
                            }
                        }
                    }
                }
                Op::IntegerLit(value) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let value = value;
                    {
                        // Release the previous occupant first: the payload is a heap
                        // `BigInt`, so a re-assigned register must not leak it. (Registers
                        // are SSA in lowering, so this is the defensive hand-written-IR
                        // case, exactly like `ValueMove`.)
                        if let Some(old) = world.value_regs[*dst + base].take() {
                            drops.push(old);
                        }
                        world.value_regs[*dst + base] = alloc_integer(ir, world, (**value).clone());
                    }
                }
                Op::Builtin(ValueBuiltinOp::IntegerTag) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        // The boundary is "fits `Int#`", NOT "magnitude below 64 bits":
                        // measured, `-2^63` is `IS` although its magnitude needs 64 bits,
                        // and `BigInt::to_i64()` is exactly that predicate.
                        // A non-integer operand is a FAULT, never a tag: swallowing it as `0`
                        // would make `True`, `"hi"`, `1.5` and bottom all classify as "fits
                        // Int#", i.e. exactly the value a real `42` has (the argument check
                        // is defeated today for anything that is not a bare literal — OD-63).
                        match world
                            .value_regs
                            .get(*src + base)
                            .copied()
                            .flatten()
                            .and_then(|r| forced_bigint(ir, world, r, drops))
                        {
                            Some(big) => {
                                let tag = if big.to_i64().is_some() {
                                    0
                                } else if big.sign() == num_bigint::Sign::Minus {
                                    2
                                } else {
                                    1
                                };
                                // `__integer_tag` is declared `Integer -> Int`, so its
                                // result is a LIFTED `Int` (`I# tag#`) — a value carries
                                // its constructor.
                                world.value_regs[*dst + base] = alloc_int(ir, world, tag);
                            }
                            None => latch_fault(ir, world, "`integerTag` needs an Integer operand"),
                        }
                    }
                }
                Op::Builtin(ValueBuiltinOp::IntegerMagnitudeBytes) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        // Whole 8-byte limbs, never a minimal byte string: `BigInt::bits()`
                        // is the magnitude's bit length, and GHC's `IP` rounds it up to the
                        // word boundary (measured: 2^64 -> 16, not 9).
                        match world
                            .value_regs
                            .get(*src + base)
                            .copied()
                            .flatten()
                            .and_then(|r| forced_bigint(ir, world, r, drops))
                        {
                            Some(big) => {
                                let bytes = big.bits().div_ceil(64) * 8;
                                world.value_regs[*dst + base] = alloc_int(ir, world, bytes as i64);
                            }
                            None => latch_fault(
                                ir,
                                world,
                                "`integerMagnitudeBytes` needs an Integer operand",
                            ),
                        }
                    }
                }
                Op::Builtin(bop) => {
                    let dst_val = dst.expect("Builtin statement must bind a register");
                    let dst = &dst_val;
                    let mut fields: Vec<crate::arena::ArenaRef> = Vec::with_capacity(args.len());
                    let mut ok = true;
                    for a in args.iter() {
                        match world.value_regs.get(*a + base).copied().flatten() {
                            Some(r) => match copy_owned(ir, world, r) {
                                Some(c) => fields.push(c),
                                None => {
                                    ok = false;
                                    break;
                                }
                            },
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        for f in &fields {
                            world.arena.drop_ref(*f);
                        }
                        world.value_regs[*dst + base] = None;
                    } else {
                        let env = match alloc_owned(ir, world, Value::Sum(0, fields)) {
                            Some(e) => e,
                            None => {
                                world.value_regs[*dst + base] = None;
                                return;
                            }
                        };
                        let out = exec_value_call_builtin(ir, world, *bop, env, drops);
                        world.arena.drop_ref(env);
                        if let Some(old) = world.value_regs[*dst + base].take() {
                            drops.push(old);
                        }
                        world.value_regs[*dst + base] = out;
                    }
                }
                Op::StringLit(value) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let value = value;
                    {
                        world.value_regs[*dst + base] = chars_to_chain(ir, world, value);
                    }
                }
                Op::Opaque(handle) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let handle = handle;
                    {
                        world.value_regs[*dst + base] =
                            alloc_owned(ir, world, Value::Opaque(*handle));
                    }
                }
                Op::Nil => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    {
                        world.value_regs[*dst + base] = alloc_owned(ir, world, Value::Nil);
                    }
                    // `I# payload` / `D# payload`: the LIFTING constructor. Measured on GHC
                    // 9.10.3, it has NO runtime cost — `h n = I# (unbox n)` is a register
                    // move, while a real `data Tuple2` allocates — so the payload IS the
                    // representation and this COPIES it, exactly like
                    // `ValuePrimitiveConvert`. The copy (not a move) matters: `src` may be a
                    // `Ref`'s own register that a second use still needs.
                    //
                    // A `Bottom` payload stays bottom: `I# ⊥` is ⊥ in GHC too.
                }
                Op::ReadParam(idx) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let v = param_at(ir, world, *idx);
                    world.value_regs[dst_val + base] = alloc_owned(ir, world, Value::DoubleHash(v));
                }
                Op::Project(field) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let slot_val = args[0];
                    let slot = &slot_val;
                    let field = field;
                    {
                        match forced_operand(ir, world, *slot + base, drops) {
                            Some(rec) => {
                                let fref: Option<ArenaRef> = match world.arena.get(rec) {
                                    Some(Value::Bottom) => {
                                        // Projecting bottom is bottom.
                                        write_bottom(ir, world, *dst + base, drops);
                                        return;
                                    }
                                    Some(Value::Sum(_, fields)) => fields.get(*field).cloned(),
                                    // `List` keeps its spine in its own arena variants
                                    // rather than a `Sum` (the tail is a thunk, which is
                                    // what makes infinite lists representable), so a field
                                    // of `(:)` is its head or its tail — the same two a
                                    // `Sum` would hold, read from the dedicated variants.
                                    // Projecting a list field the same way the `BranchCtor`
                                    // terminator routes on one keeps the shape honest.
                                    Some(Value::Cons(h, t)) => match *field {
                                        0 => Some(*h),
                                        1 => Some(*t),
                                        _ => None,
                                    },
                                    Some(Value::Nil) => None,
                                    _ => None,
                                };
                                // A project result is a new owner: share the field ref.
                                match fref {
                                    Some(fr) => {
                                        world.value_regs[*dst + base] = copy_owned(ir, world, fr)
                                    }
                                    None => world.value_regs[*dst + base] = None,
                                }
                            }
                            None => world.value_regs[*dst + base] = None,
                        }
                    }
                }
                Op::UpdateField { field } => {
                    let slot_val = args[0];
                    let slot = &slot_val;
                    let src_val = args[1];
                    let src = &src_val;
                    let field = field;
                    {
                        match (
                            world.value_regs[*slot + base],
                            world.value_regs[*src + base],
                        ) {
                            (Some(rec), Some(sr)) => {
                                // COW: if the record is shared, mutate gives us a private
                                // copy; the slot register takes the (possibly new) ref.
                                let new_rec = match world.arena.mutate(rec) {
                                    Ok(r) => r,
                                    Err(_) => {
                                        world.value_regs[*slot + base] = None;
                                        return;
                                    }
                                };
                                // Snapshot the old field ref and count the source ref
                                // before touching the record, so the field write below is
                                // a clean replacement.
                                let old_field: Option<ArenaRef> = match world.arena.get(new_rec) {
                                    Some(Value::Sum(_, fields)) => fields.get(*field).cloned(),
                                    _ => None,
                                };
                                let new_field = copy_owned(ir, world, sr);
                                let wrote = match new_field {
                                    Some(nf) => match world.arena.get_mut(new_rec) {
                                        Some(Value::Sum(_, fields)) => {
                                            fields[*field] = nf;
                                            true
                                        }
                                        _ => {
                                            // The slot held no record after all: release
                                            // the counted ref and fail the update.
                                            world.arena.drop_ref(nf);
                                            false
                                        }
                                    },
                                    None => false,
                                };
                                // Release the previous field ref now that the record no
                                // longer points at it, and surface the (possibly
                                // COW-copied) record ref to the slot register.
                                if wrote {
                                    if let Some(of) = old_field {
                                        world.arena.drop_ref(of);
                                    }
                                    world.value_regs[*slot + base] = Some(new_rec);
                                } else {
                                    world.value_regs[*slot + base] = None;
                                }
                            }
                            _ => world.value_regs[*slot + base] = None,
                        }
                    }
                }
                Op::Unwrap => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        world.value_regs[*dst + base] = match world.value_regs[*src + base] {
                            Some(sr) => copy_owned(ir, world, sr),
                            None => None,
                        };
                    }
                }
                Op::Move => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        // A move overwrites `dst`, so release any previous occupant (dst
                        // regs are SSA in lowering, but re-assignment must not leak) — and
                        // a self-move (`dst == src`) is a no-op, never a clear.
                        if *dst != *src {
                            if let Some(old) = world.value_regs[*dst + base].take() {
                                drops.push(old);
                            }
                            world.value_regs[*dst + base] = world.value_regs[*src + base].take();
                        }
                    }
                }
                Op::Drop => {
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        if let Some(r) = world.value_regs[*src + base].take() {
                            drops.push(r);
                        }
                    }
                }
                Op::Apply { lazy } => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let closure_slot_val = args[0];
                    let closure_slot = &closure_slot_val;
                    let arg_val: Option<usize> = if args.len() > 1 { Some(args[1]) } else { None };
                    let arg = &arg_val;
                    let lazy = lazy;
                    {
                        // ONE arm for four shapes: {argument, niladic} x {run now, suspend}.
                        //
                        // What CANNOT be suspended is applied now, whatever the mode says:
                        // a primitive effect closure and a callee that is already a thunk.
                        // Both go through `apply_callable`, which is where "an effect runs
                        // when applied to its token" lives. Deciding that ONCE here is what
                        // stops the four shapes from drifting apart — measured: when they
                        // were separate instructions, a lazy niladic call fell through to
                        // the eager one and RAN an effect that was supposed to suspend.
                        let Some(cr) = world
                            .value_regs
                            .get(*closure_slot + base)
                            .copied()
                            .flatten()
                        else {
                            world.value_regs[*dst + base] = None;
                            return;
                        };
                        // The argument is read ONCE, here, and travels by value: `run_call`
                        // binds it into the fragment's leading register directly, so nothing
                        // parks it in a scratch slot (`max_call_regs` is what that would
                        // spend — measured: a one-argument `show (1 :: Int)` exhausted it
                        // exactly because the argument was parked).
                        let arg_ref =
                            arg.and_then(|a| world.value_regs.get(a + base).copied().flatten());
                        let suspensible = *lazy
                            && matches!(
                                world.arena.get(cr),
                                Some(Value::Callable { cell: None, .. })
                            );
                        if !suspensible {
                            // Runs NOW: an eager application, or a shape that cannot be
                            // suspended.
                            //
                            // The ARGUMENT decides which entry point, because
                            // `apply_callable` requires one while a niladic call binds no
                            // parameter at all. Neither path parks anything, and neither
                            // adds a `force` of its own — `apply_callable` and `run_call`
                            // force the callee themselves, so an extra `force` here would be
                            // a second WHNF walk.
                            world.value_regs[*dst + base] = match arg_ref {
                                // One argument: `apply_callable` forces the callee and runs
                                // it. No force of our own — that would be a second scratch
                                // register and a second WHNF walk.
                                Some(a) => apply_callable(ir, world, cr, a, drops),
                                // NILADIC: no parameter to bind. The callee is forced first
                                // (a complete-mode `let` may hold it as a thunk), then the
                                // fragment or the effect runs with no argument.
                                None => {
                                    // The callee may be a thunk only when it is a `let`
                                    // binding in complete mode; forcing it here would claim
                                    // a value register from the call-scratch tail, which
                                    // `run_call` then finds already spent. A niladic call
                                    // therefore reads the kind from the callee AS IT IS and
                                    // lets `run_call`/`exec_effect` handle a thunk callee
                                    // through their own path.
                                    let kind = match world.arena.get(cr) {
                                        Some(Value::BuiltinCallable { op, env, .. }) => {
                                            NilKind::Effect(*op, *env)
                                        }
                                        Some(Value::Callable { fragment, env, .. }) => {
                                            NilKind::Func(*fragment, *env)
                                        }
                                        _ => NilKind::Missing,
                                    };
                                    match kind {
                                        NilKind::Effect(op, env) => match op {
                                            crate::arena::PrimOp::Effect(e) => {
                                                exec_effect(ir, world, e, env, None, drops)
                                            }
                                            // A NILADIC value operation (arity 0) IS run
                                            // here: `list`, `Nil`, the empty containers.
                                            // It has no argument to append, so the
                                            // application that receives none is the
                                            // application that completes it.
                                            crate::arena::PrimOp::Value(v) if v.arity() == 0 => {
                                                let out = exec_value_call_builtin(
                                                    ir, world, v, env, drops,
                                                );
                                                world.arena.drop_ref(env);
                                                out
                                            }
                                            // A value operation that still wants arguments
                                            // cannot be completed by a niladic application.
                                            crate::arena::PrimOp::Value(_) => None,
                                        },
                                        NilKind::Func(fid, env) => {
                                            match ir.fragments.get(fid as usize).cloned() {
                                                Some(frag) => {
                                                    run_call(
                                                        ir,
                                                        world,
                                                        &frag,
                                                        env,
                                                        None,
                                                        Some(*dst + base),
                                                        drops,
                                                    );
                                                    world.value_regs[*dst + base]
                                                }
                                                None => None,
                                            }
                                        }
                                        NilKind::Missing => None,
                                    }
                                }
                            };
                            return;
                        }
                        // SUSPEND: build a thunk over the callee's fragment, its captured
                        // env, and — when there is one — the unforced argument.
                        let (env_ref, fid) = match world.arena.get(cr) {
                            Some(Value::Callable {
                                fragment,
                                env,
                                cell: None,
                                ..
                            }) => (*env, *fragment),
                            _ => {
                                world.value_regs[*dst + base] = None;
                                return;
                            }
                        };
                        // The cell is allocated through `alloc_owned` so a REFUSED cell
                        // latches the arena exhaustion. Calling `world.arena.alloc` directly
                        // wrote `None` to `dst` with NO latch, and the walk then kept the
                        // PREVIOUS instruction's value — in `loop x = loop x`'s body that is
                        // the anchor closure, so a divergent program answered
                        // `Callable{cell:None}` instead of reporting exhaustion. Measured:
                        // `True && loop 1.0` returned a Callable while bare `loop 1.0`
                        // latched (its refusal took a different path).
                        let Some(cell) =
                            alloc_owned(ir, world, Value::ThunkCell(ThunkState::Unforced))
                        else {
                            world.value_regs[*dst + base] = None;
                            return;
                        };
                        // The thunk's env is the callee's CAPTURE RECORD, recounted so both
                        // the callee and this thunk own it. The ARGUMENT is NOT a field of
                        // it: `env` is the closure context (exactly the body's free
                        // variables) and the argument travels in the callable's own `arg`
                        // field, because a mis-built record would silently move the
                        // capture/argument boundary `run_call` splits at.
                        let mut fields: Vec<ArenaRef> = match world.arena.get(env_ref) {
                            Some(Value::Sum(_, fs)) => {
                                let fs = fs.clone();
                                for f in &fs {
                                    let _ = world.arena.copy(*f);
                                }
                                fs
                            }
                            _ => Vec::new(),
                        };
                        let arg_owned = match arg_ref {
                            Some(r) => match world.arena.copy(r) {
                                Ok(c) => Some(c),
                                Err(_) => {
                                    for f in &fields {
                                        world.arena.drop_ref(*f);
                                    }
                                    world.arena.drop_ref(cell);
                                    world.value_regs[*dst + base] = None;
                                    return;
                                }
                            },
                            None => None,
                        };
                        let env_owned = match alloc_owned(ir, world, Value::Sum(0, fields)) {
                            Some(e) => e,
                            None => {
                                world.arena.drop_ref(cell);
                                world.value_regs[*dst + base] = None;
                                return;
                            }
                        };
                        world.value_regs[*dst + base] = alloc_owned(
                            ir,
                            world,
                            Value::Callable {
                                fragment: fid,
                                env: env_owned,
                                arg: arg_owned,
                                cell: Some(cell),
                            },
                        );
                    }
                }
                Op::Demand => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        // Force the source to WHNF and share the head ref with `dst`. The
                        // head is borrowed from the source's memo cell (or is the source
                        // itself when already WHNF), so `dst` claims its own copy.
                        match world.value_regs.get(*src + base).copied().flatten() {
                            Some(sr) => {
                                let head = force(ir, world, sr, drops);
                                world.value_regs[*dst + base] = copy_owned(ir, world, head);
                            }
                            None => world.value_regs[*dst + base] = None,
                        }
                    }
                    // ---- Whole-buffer value ops ----
                    // Each op reads its operand value registers' `Value::Buffer` handles,
                    // operates on the program's page-backed buffers IN-PLACE (via
                    // `with_data`/`with_data_mut`), and stores a fresh `Value::Buffer(dst)`
                    // marker into the destination value register. A buffer op therefore
                    // allocates exactly one arena slot: the marker.
                }
                Op::Compare(cmp) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let op = cmp;
                    let a_val = args[0];
                    let a = &a_val;
                    let b_val = args[1];
                    let b = &b_val;
                    {
                        let (ar, br) = (
                            forced_operand(ir, world, *a + base, drops),
                            forced_operand(ir, world, *b + base, drops),
                        );
                        let res = match (ar, br) {
                            (Some(x), Some(y)) => match (world.arena.get(x), world.arena.get(y)) {
                                (Some(Value::Bottom), _) | (_, Some(Value::Bottom)) => {
                                    Some(Value::Bottom)
                                }
                                _ => {
                                    let c = value_cmp(&world.arena, x, y);
                                    let b = match op {
                                        CmpOp::Eq => c == 0,
                                        CmpOp::Ne => c != 0,
                                        CmpOp::Lt => c < 0,
                                        CmpOp::Gt => c > 0,
                                        CmpOp::Le => c <= 0,
                                        CmpOp::Ge => c >= 0,
                                    };
                                    Some(Value::bool(b))
                                }
                            },
                            _ => None,
                        };
                        world.value_regs[*dst + base] = res.and_then(|v| alloc_owned(ir, world, v));
                    }
                }
                Op::Fault => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        // `error msg` (Haskell 2010 §9.1): the value track's only
                        // source-level bottom. The message is a `String`, i.e. a `[Char]`
                        // cons chain, read back as text at this diagnostic boundary; `dst`
                        // is left unset because a faulting expression has no value — the
                        // same shape the absent-operand path uses, and the reason a
                        // downstream reader sees "absent" rather than a plausible `0`.
                        let msg = match world.value_regs.get(*src + base).copied().flatten() {
                            Some(r) => {
                                let head = force(ir, world, r, drops);
                                chain_to_text(world, head).unwrap_or_else(|| {
                                    "error: the message is not a String".to_string()
                                })
                            }
                            None => "error: the message operand is absent".to_string(),
                        };
                        latch_fault(ir, world, &msg);
                        world.value_regs[*dst + base] = None;
                    }
                }
                Op::SetError => {
                    {
                        // FIRST fault wins. A `None` operand is the shape a FAULTED value
                        // already has (`latch_fault` leaves the register unset), so the arm
                        // that failed to match is a CONSEQUENCE of the real cause — an
                        // earlier `newArrayFlat: negative flat size`, say. Overwriting it
                        // here replaced that cause with a symptom, which is what a test
                        // asserting the cause then saw.
                        latch_fault(
                            ir,
                            world,
                            "match is non-exhaustive at runtime (no arm matched)",
                        );
                    }
                }
                Op::ArrayHoleFault => {
                    {
                        // The synthetic hole fragment's sole instruction: forcing an
                        // unlisted position of an M8 array latches the clean fault (the
                        // message is the "undefined array element" contract, NOT the
                        // match-specific `ValueSetError` text). The forced thunk gets no
                        // register result — `run_call` returns None, `force()` memoizes
                        // bottom into the shared cell, and the fault surfaces at tick end.
                        latch_fault(ir, world, "array: undefined array element");
                    }
                }
                Op::BufferConst(value) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let value = value;
                    {
                        let n = world.block_len;
                        let di = match take_buffer_page(ir, world) {
                            Some(id) => id,
                            None => {
                                world.value_regs[*dst + base] = None;
                                return;
                            }
                        };
                        di.with_data_mut(|b| {
                            crate::buffer_math::fill_into(&mut b[..n], T::from_f64(*value))
                        });
                        world.value_regs[*dst + base] = alloc_owned(ir, world, Value::Buffer(di));
                    }
                }
                Op::BufferUn(uop) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let op = uop;
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        let n = world.block_len;
                        let si = buffer_page(ir, world, buffer_operand(world, *src + base));
                        let Some(di) = take_buffer_page(ir, world) else {
                            return;
                        };
                        let mut scratch = [T::ZERO; BUF];
                        si.with_data(|s| scratch[..n].copy_from_slice(&s[..n]));
                        di.with_data_mut(|b| {
                            apply_un_slice(*op, &scratch[..n], &mut b[..n]);
                        });
                        world.value_regs[*dst + base] = alloc_owned(ir, world, Value::Buffer(di));
                    }
                }
                Op::BufferBin(bop) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let op = bop;
                    let a_val = args[0];
                    let a = &a_val;
                    let b_val = args[1];
                    let b = &b_val;
                    {
                        let n = world.block_len;
                        let ai = buffer_page(ir, world, buffer_operand(world, *a + base));
                        let bi = buffer_page(ir, world, buffer_operand(world, *b + base));
                        let Some(di) = take_buffer_page(ir, world) else {
                            return;
                        };
                        let mut sa = [T::ZERO; BUF];
                        let mut sb = [T::ZERO; BUF];
                        ai.with_data(|s| sa[..n].copy_from_slice(&s[..n]));
                        bi.with_data(|s| sb[..n].copy_from_slice(&s[..n]));
                        di.with_data_mut(|out| {
                            apply_bin_slice(*op, &sa[..n], &sb[..n], &mut out[..n]);
                        });
                        world.value_regs[*dst + base] = alloc_owned(ir, world, Value::Buffer(di));
                    }
                }
                Op::BufferFill => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let src_val = args[0];
                    let src = &src_val;
                    {
                        // Broadcast a scalar Double value register into a buffer constant.
                        let n = world.block_len;
                        // A LIFTED `Double` is `Sum(D#, [Double#])` and a lifted `Int` is
                        // `Sum(I#, [Int#])`, so the payload sits one projection down; the
                        // bare variants are the UNLIFTED primitives a typed program never
                        // puts in a value position. Measured: reading `Value::DoubleHash`
                        // alone faulted with "buffer fill from an absent or non-numeric
                        // operand" for every `smooth`/`square` program once `D#` became a
                        // constructor.
                        let v = match world.value_regs.get(*src + base).copied().flatten() {
                            Some(r) => un_double_hash(&world.arena, r)
                                .or_else(|| un_int_hash(&world.arena, r).map(|i| i as f64)),
                            None => None,
                        };
                        let Some(v) = v else {
                            latch_fault(
                                ir,
                                world,
                                "buffer fill from an absent or non-numeric operand",
                            );
                            world.value_regs[*dst + base] = None;
                            return;
                        };
                        let Some(di) = take_buffer_page(ir, world) else {
                            return;
                        };
                        di.with_data_mut(|b| b[..n].fill(T::from_f64(v)));
                        world.value_regs[*dst + base] = alloc_owned(ir, world, Value::Buffer(di));
                    }
                }
                Op::BufferScan => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let src_val = args[0];
                    let src = &src_val;
                    let coef_val = args[1];
                    let coef = &coef_val;
                    {
                        let n = world.block_len;
                        // A missing operand yields a ZERO-LENGTH handle (the fault is
                        // already latched by `buffer_page`), and indexing one panics inside
                        // the slab. Stop here instead: the latched fault ends the tick.
                        // The source may arrive as an UNFORCED thunk: a `let`-bound buffer
                        // is lazy, and the register holds `Callable { cell: Some(..) }` until
                        // something forces it. Every other buffer op receives an already
                        // evaluated operand because lowering forces it; a `smooth` site does
                        // not, and reading the page of a thunk finds nothing (measured: the
                        // handle was length 0 while the coefficient was fine).
                        let src_ref = world.value_regs.get(*src + base).copied().flatten();
                        if let Some(r) = src_ref {
                            force_owned(ir, world, r, drops).inspect(|forced| {
                                world.value_regs[*src + base] = Some(*forced);
                            });
                        }
                        if buffer_len(ir, world, *src, base) == 0
                            || buffer_len(ir, world, *coef, base) == 0
                        {
                            world.value_regs[*dst + base] = None;
                            return;
                        }
                        let si = buffer_page(ir, world, buffer_operand(world, *src + base));
                        // The coefficient is a whole-block BUFFER constant (lowering builds
                        // it that way from the sample rate), so read its first sample.
                        let mut a = 0.0f64;
                        buffer_page(ir, world, buffer_operand(world, *coef + base)).with_data(
                            |c| {
                                if let Some(v) = c.first() {
                                    a = v.to_f64();
                                }
                            },
                        );
                        let Some(di) = take_buffer_page(ir, world) else {
                            return;
                        };
                        // The accumulator is THIS loop's local: it starts at zero, folds one
                        // sample at a time, and is forgotten when the instruction returns.
                        // That is what makes a run idempotent — nothing about it survives
                        // into the next run.
                        si.with_data(|s| {
                            di.with_data_mut(|o| {
                                let mut prev = T::ZERO;
                                for i in 0..n {
                                    prev += T::from_f64(a) * (s[i] - prev);
                                    o[i] = prev;
                                }
                            });
                        });
                        world.value_regs[*dst + base] = alloc_owned(ir, world, Value::Buffer(di));
                    }
                }
                Op::CreateBuiltin(recipe) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let recipe = recipe;
                    {
                        let spec = &ir.builtins[*recipe];
                        match world.create_builtin(spec) {
                            Ok(id) => {
                                apply_builtin_params(ir, world, id, *recipe);
                                let refs = world
                                    .builtins
                                    .get(id as usize)
                                    .and_then(|s| s.as_ref())
                                    .map(|i| i.refs.clone());
                                world.value_regs[*dst + base] = refs.and_then(|refs| {
                                    alloc_owned(ir, world, Value::Builtin { instance: id, refs })
                                });
                            }
                            Err(e) => {
                                world.value_regs[*dst + base] = None;
                                latch_fault(ir, world, &format!("{e:?}"));
                            }
                        }
                    }
                }
                Op::CreateBuiltinCallable(op) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let op = op;
                    {
                        // An EMPTY env: the callable has received no arguments yet. Each
                        // `ValueApply` appends one, and the NATIVE `ValueCallBuiltin` path
                        // stays for the fully-applied form until lowering emits this shape.
                        let empty = match world.arena.alloc(Value::Sum(0, Vec::new())) {
                            Ok(e) => e,
                            Err(_) => {
                                world.value_regs[*dst + base] = None;
                                return;
                            }
                        };
                        world.value_regs[*dst + base] = alloc_owned(
                            ir,
                            world,
                            Value::BuiltinCallable {
                                op: *op,
                                env: empty,
                                cell: None,
                            },
                        );
                    }
                }
                Op::CallForeign => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let callee_val = args[0];
                    let callee = &callee_val;
                    let arg_val: Option<usize> = if args.len() > 1 { Some(args[1]) } else { None };
                    let arg = &arg_val;
                    {
                        // The callee is a VALUE (a `Value::Builtin` handle), not a table
                        // index: an instance exists because the program created it.
                        let handle = world.value_regs.get(*callee + base).copied().flatten();
                        let Some(instance) = handle.and_then(|r| match world.arena.get(r) {
                            Some(Value::Builtin { instance, .. }) => Some(*instance as usize),
                            _ => None,
                        }) else {
                            world.value_regs[*dst + base] = None;
                            latch_fault(ir, world, "foreign callee is not a built-in value");
                            return;
                        };
                        exec_value_foreign(ir, world, *dst, *arg, instance, base, drops);
                    }
                }
                Op::Effect(eff) => {
                    let dst_val = dst.expect("statement must bind a register");
                    let dst = &dst_val;
                    let op = eff;
                    let op = op;
                    match op {
                        crate::ir::ValueEffectOp::RunST | crate::ir::ValueEffectOp::RunSTArray => {
                            // The argument register holds the `ST s a` value; run its region.
                            // `runSTArray` additionally FREEZES the region's `STArray`
                            // result into an immutable `Array` before the region unwinds.
                            let freeze = matches!(op, crate::ir::ValueEffectOp::RunSTArray);
                            let st_value = args
                                .first()
                                .and_then(|a| world.value_regs.get(*a + base).copied().flatten());
                            world.value_regs[*dst + base] = match st_value {
                                Some(st) => exec_runst(ir, world, st, drops, freeze),
                                None => None,
                            };
                        }
                        _ => {
                            // Build the effect closure: an argument record owning copies of
                            // the operand refs (the operand registers keep their own).
                            let mut fields: Vec<crate::arena::ArenaRef> =
                                Vec::with_capacity(args.len());
                            for (idx, a) in args.iter().enumerate() {
                                let Some(r) = world.value_regs.get(*a + base).copied().flatten()
                                else {
                                    // `exec_effect` reads the captured operands
                                    // POSITIONALLY, so skipping an unbound one would
                                    // silently re-index the rest — a missing FIRST operand
                                    // would turn the stored value into the cell handle.
                                    // Typed code cannot reach this; fail loudly instead.
                                    for f in &fields {
                                        world.arena.drop_ref(*f);
                                    }
                                    world.value_regs[*dst + base] = None;
                                    // Name the operand: which effect, which position, which
                                    // register. Without the position the message says only
                                    // "some operand" and the fault cannot be traced to the
                                    // instruction that left the register empty.
                                    latch_fault(
                                        ir,
                                        world,
                                        &format!(
                                "primitive effect {op:?} has an unbound operand at position \
                                 {idx} of {} (register {a})",
                                args.len()
                            ),
                                    );
                                    return;
                                };
                                match copy_owned(ir, world, r) {
                                    Some(c) => fields.push(c),
                                    None => {
                                        for f in &fields {
                                            world.arena.drop_ref(*f);
                                        }
                                        world.value_regs[*dst + base] = None;
                                        return;
                                    }
                                }
                            }
                            let env = alloc_owned(ir, world, Value::Sum(0, fields));
                            world.value_regs[*dst + base] = match env {
                                Some(env) => alloc_owned(
                                    ir,
                                    world,
                                    Value::BuiltinCallable {
                                        op: crate::arena::PrimOp::Effect(*op),
                                        env,
                                        cell: None,
                                    },
                                ),
                                None => None,
                            };
                        }
                    }
                }
                _ => {
                    latch_fault(ir, world, "unimplemented STG primitive");
                }
            }
        }
    }
}

fn atom_reg(a: &Atom) -> usize {
    match a {
        Atom::Reg(r) => *r,
        Atom::Lit(_) => panic!("literal atom used where a register is required"),
    }
}

/// Copy a slot's List/Set element refs into a freshly pooled buffer.
///
/// Returns an OWNED copy of the refs (no borrow of `world.arena` survives), so
/// the caller can iterate them while mutating the arena (calling closures,
/// recounting) without a borrow conflict and without a per-tick heap
/// allocation. `None` when the register/slot is not the right container kind.
/// Copy a register's LIST-like element refs into a freshly pooled buffer.
///
/// The single point that the bulk list operations (`map`, `fold`, `filter`,
/// `concatMap`, `__append_list`, `cons`, `tail`) use to obtain their source
/// elements. It accepts the two runtime list shapes:
///
/// * `Value::Cons` / `Value::Nil` — the ONE list representation. A finite chain
///   is walked here, forcing each tail, which is what makes `fold`/`map` work.
///
/// An EMPTY list (`Nil`, or an empty `List`) is a legitimate empty result, not
/// an error — the caller receives an empty buffer.
///
/// Anything else — an absent register, a `Double`/`Bool`/record, or a chain whose
/// tail is still an unforced non-list — LATCHES a value-track fault under
/// `what` and returns `None`. This is deliberately central: the previous shape
/// returned a bare `None`, and every caller that mapped it to "empty result"
/// (or to a `None` register that `arithmetic_operand` then read as `0.0`)
/// produced a silent wrong answer. A future list operation gets the loud
/// behaviour by construction.
///
/// An INFINITE chain is bounded by the arena's slot capacity and faults with
/// exhaustion; the full lazy producer/consumer work is Task 5.
fn pooled_elems_of<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
    what: &str,
) -> Option<Vec<ArenaRef>> {
    // Snapshot the flat elements FIRST: the pool borrow below needs the arena
    // mutably, so an immutable borrow cannot span it. A `Set` shares the
    // flat-buffer shape; a `List` no longer exists (every list is a `Cons` chain).
    let flat: Option<Vec<ArenaRef>> = match world.arena.get(r) {
        Some(Value::Set { elems }) => Some(elems.clone()),
        _ => None,
    };
    if let Some(elems) = flat {
        let mut out = match world.arena.take_buf(elems.len()) {
            Ok(b) => b,
            Err(_) => {
                latch_exhaustion(ir, world, "value buffer pool");
                return None;
            }
        };
        out.extend_from_slice(&elems);
        return Some(out);
    }
    match world.arena.get(r) {
        Some(Value::Nil) => world.arena.take_buf(0).ok(),
        Some(Value::Cons(..)) => collect_cons_chain(ir, world, r, what),
        _ => {
            latch_fault(ir, world, &format!("{what}: operand is not a list"));
            None
        }
    }
}

/// Build a `Value::Cons` chain from a materialized element buffer, returning a
/// fresh owner.
///
/// This is the ONE way a list operation produces its result: an operation may
/// READ either representation (see [`pooled_elems_of`]) but always WRITES the cons
/// chain, which is the only form that can represent an infinite list. Building a
/// a flat list here instead is what made two result shapes coexist.
///
/// The buffer's refs are MOVED into the chain (each becomes a head owner); the
/// empty pooled buffer is returned. A trailing empty list is `Value::Nil`.
fn alloc_cons_chain<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    mut elems: Vec<ArenaRef>,
) -> Option<ArenaRef> {
    // Build tail-first so each cell owns its tail.
    let mut tail = alloc_owned(ir, world, Value::Nil)?;
    while let Some(head) = elems.pop() {
        match alloc_owned(ir, world, Value::Cons(head, tail)) {
            Some(c) => tail = c,
            None => {
                world.arena.drop_ref(head);
                world.arena.drop_ref(tail);
                for r in elems {
                    world.arena.drop_ref(r);
                }
                return None;
            }
        }
    }
    Some(tail)
}

/// Build a language-side `String` — a `[Char]` CONS CHAIN — from host text.
///
/// THE ONLY way a kernel may produce a `String` value. `String` is the synonym
/// `[Char]` (Haskell 2010 §6.1.2), so its values are built from the type's OWN
/// constructors (`:` and `[]`), exactly as a user `data` is. A kernel that
/// allocated `Value::String` instead was bypassing the constructor path — the
/// same defect shape as the retired `Value::Rational` leaf and the retired
/// `ValueConstructRecord`: a second representation of a declared type.
///
/// MEASURED consequence of the bypass: `show ("a", 2)` faulted with
/// `show_list: operand is not a list`, because `ShowString` produced
/// `Value::String` while the element's own `show` (and `__append_list`) read a
/// `Cons` chain — one type, two representations, and the operations disagreed.
///
/// Host text still exists at the FFI BOUNDARY (reading stdin, writing stdout);
/// [`chain_to_text`] is the way back.
fn chars_to_chain<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    text: &str,
) -> Option<ArenaRef> {
    let mut elems: Vec<ArenaRef> = Vec::with_capacity(text.chars().count());
    for ch in text.chars() {
        // A `Char` is `C# Char#` — a DECLARED constructor over an unlifted
        // payload — never a bare `Int`. Building the tag here is what lets
        // `Show`'s list kernel tell a character from a number.
        let payload = alloc_owned(ir, world, Value::IntHash(ch as u32 as i64))?;
        let cell = match alloc_owned(ir, world, Value::Sum(0, vec![payload])) {
            Some(c) => c,
            None => {
                world.arena.drop_ref(payload);
                return None;
            }
        };
        elems.push(cell);
    }
    alloc_cons_chain(ir, world, elems)
}

/// Read a language-side `String` (a `[Char]` cons chain) as host TEXT.
///
/// The FFI-boundary conversion, and the mirror of [`chars_to_chain`].
fn chain_to_text<T: Transcendental, const BUF: usize>(
    world: &WorldState<T, BUF>,
    r: ArenaRef,
) -> Option<String> {
    match world.arena.get(r) {
        Some(Value::Nil) => Some(String::new()),
        Some(Value::Cons(_, _)) => {
            let mut out = String::new();
            let mut cur = Some(r);
            while let Some(c) = cur {
                match world.arena.get(c) {
                    Some(Value::Nil) => break,
                    Some(Value::Cons(head, tail)) => {
                        match world.arena.get(*head) {
                            // A `Char` element is `C# Char#`: tag 0 over the
                            // unlifted code point. Nothing else is a Char.
                            Some(Value::Sum(0, fields)) if !fields.is_empty() => {
                                match world.arena.get(fields[0]) {
                                    Some(Value::IntHash(cp)) => out.push(
                                        char::from_u32(*cp as u32)
                                            .unwrap_or(char::REPLACEMENT_CHARACTER),
                                    ),
                                    _ => return None,
                                }
                            }
                            _ => return None,
                        }
                        cur = Some(*tail);
                    }
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// Walk a lazy `Value::Cons` chain and copy its element refs into a pooled
/// buffer, forcing each tail. Latch-bounded: a chain longer than the arena's
/// slot capacity is a fault (an infinite list), never an endless loop.
fn collect_cons_chain<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    start: ArenaRef,
    what: &str,
) -> Option<Vec<ArenaRef>> {
    let cap = world.arena.capacity();
    let mut out = match world.arena.take_buf(0) {
        Ok(b) => b,
        Err(_) => {
            latch_exhaustion(ir, world, "value buffer pool");
            return None;
        }
    };
    let mut cur = start;
    let mut seen = 0usize;
    loop {
        let node = force(ir, world, cur, &mut Vec::new());
        match world.arena.get(node) {
            Some(Value::Cons(h, t)) => {
                let (head, tail) = (*h, *t);
                // BORROWED, not owned: the source chain keeps its own claim, and
                // every caller makes the one claim its result needs. Copying here
                // gave a second claim that no caller released (measured: `map`
                // over a literal list left every element at rc 2).
                out.push(head);
                seen += 1;
                if seen > cap {
                    world.arena.put_buf(out);
                    latch_fault(ir, world, &format!("{what}: list is too long"));
                    return None;
                }
                if tail == node {
                    break;
                }
                cur = tail;
            }
            Some(Value::Nil) => break,
            _ => {
                world.arena.put_buf(out);
                latch_fault(ir, world, &format!("{what}: cons tail is not a list"));
                return None;
            }
        }
    }
    Some(out)
}

/// Copy a SLOT's list elements into a freshly pooled buffer.
///
/// Like [`pooled_elems_of`] but takes an arena ref (a closure call result)
/// instead of a value-register index. BOTH representations are accepted, which
/// is what makes a list operation's result usable as another operation's input:
/// this function used to read the flat form only, so `concatMap`'s inner call —
/// which returns a cons chain — answered `None` and every splice was silently
/// dropped (`concatMap (\x -> [x, x]) [1.0, 2.0]` produced the empty list).
fn pooled_elems_of_ref<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
) -> Option<Vec<ArenaRef>> {
    // An empty list needs no walk: answer with an empty pooled buffer. The pool
    // borrow needs the arena mutably, so an immutable borrow cannot span it.
    if matches!(world.arena.get(r), Some(Value::Nil)) {
        return world.arena.take_buf(0).ok();
    }
    match world.arena.get(r) {
        Some(Value::Cons(..)) => collect_cons_chain(ir, world, r, "list operand"),
        _ => None,
    }
}

/// Copy an immutable ARRAY's element refs into a freshly pooled buffer.
///
/// The destination value register holds an `Array i e`; the refs are copied
/// WITHOUT recounting (the source array keeps its own claims) — the caller
/// `copy`s the ones its result claims, the same discipline as
/// [`pooled_elems_of`]. Returns `None` (latching exhaustion, or for a
/// non-array register) when there is nothing usable.
fn pooled_array_elems_of<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
) -> Option<Vec<ArenaRef>> {
    let len = match world.arena.get(r) {
        Some(Value::Array { elems, .. }) => elems.len(),
        _ => return None,
    };
    let mut out = match world.arena.take_buf(len) {
        Ok(b) => b,
        Err(_) => {
            latch_exhaustion(ir, world, "value buffer pool");
            return None;
        }
    };
    if let Some(elems) = match world.arena.get(r) {
        Some(Value::Array { elems, .. }) => Some(elems),
        _ => None,
    } {
        out.extend_from_slice(elems);
    }
    debug_assert_eq!(out.len(), len, "pooled array elems length mismatch");
    Some(out)
}

/// Copy an array's element refs into a fresh pooled buffer, RECOUNTED (RC++)
/// for a new array that owns them independently of the source.
///
/// Every ref in the returned buffer therefore carries exactly one claim owned
/// by the caller (released with `drop_ref` on unwind, or transferred into a new
/// `Value::Array`).
fn copy_array_elems<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
) -> Option<Vec<ArenaRef>> {
    let out = pooled_array_elems_of(ir, world, r)?;
    for e in &out {
        // `copy` shares the same ref with a fresh claim (RC++).
        _ = world.arena.copy(*e);
    }
    Some(out)
}

/// Read an index-typed `Tuple2 i e` association: the pair's index ref and value
/// ref.
///
/// The pair is a `Tuple2` record (`first` = index, `second` = value) — the shape
/// the type checker enforces. A malformed pair is reported as a distinct fault
/// reason rather than a panic, so the caller can name the actual cause. The
/// index itself is resolved against the bounds shape by the caller.
fn indexed_assoc<T: Transcendental, const BUF: usize>(
    world: &WorldState<T, BUF>,
    pair: ArenaRef,
) -> Result<(ArenaRef, ArenaRef), &'static str> {
    let fields = match world.arena.get(pair) {
        Some(Value::Sum(_, fields)) if fields.len() == 2 => fields,
        _ => return Err("association is not a Tuple2"),
    };
    Ok((fields[0], fields[1]))
}

/// Whether `offset` is a valid flat index into an array of `len` elements.
fn flat_index_in_range(offset: i64, len: usize) -> Option<usize> {
    usize::try_from(offset).ok().filter(|i| *i < len)
}

/// Allocate a `Tuple2 Int Int` bounds record holding `(lo, hi)`.
///
/// The array records its bounds as an ordinary value (design §Value-level
/// design), so the buffer bridge builds the `Int`-indexed pair `(0, len - 1)`
/// here. Returns `None` (after releasing the partial allocations) on arena or
/// pool exhaustion.
fn alloc_int_bounds<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    lo: i64,
    hi: i64,
) -> Option<ArenaRef> {
    // The bounds are LIFTED `Int`s — `data Int = I# Int#` — so each is a
    // constructor application, not a bare payload. A bare payload in a value
    // position is the UNLIFTED `Int#`, which `forced_i64` (and every other Int
    // reader) reaches through the constructor.
    let lo_ref = alloc_int(ir, world, lo);
    let hi_ref = alloc_int(ir, world, hi);
    match (lo_ref, hi_ref) {
        (Some(l), Some(h)) => {
            let mut fields = match world.arena.take_buf(2) {
                Ok(b) => b,
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    world.arena.drop_ref(l);
                    world.arena.drop_ref(h);
                    return None;
                }
            };
            fields.push(l);
            fields.push(h);
            alloc_owned(ir, world, Value::Sum(0, fields))
        }
        (l, h) => {
            if let Some(l) = l {
                world.arena.drop_ref(l);
            }
            if let Some(h) = h {
                world.arena.drop_ref(h);
            }
            None
        }
    }
}

/// Force a value register and read an `Integer` operand, boxing an `Int` into
/// one. `None` for any other value.
///
/// This is the `Integer`-accepting sibling of [`forced_i64`], used where the
/// standard `Ix Integer` instance (and `default (Integer, Double)`) makes an
/// integral pair arrive on the `Integer` track.
fn forced_bigint<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
    drops: &mut Vec<ArenaRef>,
) -> Option<BigInt> {
    let r = force(ir, world, r, drops);
    match world.arena.get(r) {
        Some(Value::IntHash(i)) => Some(BigInt::from(*i)),
        Some(Value::Sum(..)) => integer_of(&world.arena, r),
        _ => None,
    }
}

/// The greatest common divisor of two `Integer`s, as `gcd` (Haskell 2010
/// Prelude §6.4.2) computes it: BINARY (Stein) GCD over the operands'
/// MAGNITUDES, so the result is always non-negative (`gcd (-4) 6` is `2`) and
/// exact at any width.
///
/// `num-bigint`'s `Integer::gcd` is the same algorithm, but reaching it needs
/// `num_integer` as a direct dependency; `BigUint::trailing_zeros` and the
/// shift/mask primitives are already here, so the loop is written out rather
/// than adding a crate for five lines.
/// The numeric TRACK an `Integral` field is on, so a kernel can give its
/// result back on the SAME track (`gcd (12 :: Int) 18` is an `Int` 6).
#[derive(Clone, Copy, PartialEq, Eq)]
enum IntegralTrack {
    Int,
    Integer,
}

/// An `Integral`-typed kernel operand: `Int` or `Integer`, widened to the
/// kernel's `BigInt` body and remembered on which track it arrived.
fn integral_operand<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: Option<ArenaRef>,
    what: &'static str,
    drops: &mut Vec<ArenaRef>,
) -> Result<(BigInt, IntegralTrack), &'static str> {
    match arithmetic_operand(ir, world, r, drops) {
        ArithmeticOperand::Integer(v) => Ok((v, IntegralTrack::Integer)),
        ArithmeticOperand::Int(v) => Ok((BigInt::from(v), IntegralTrack::Int)),
        ArithmeticOperand::Bottom | ArithmeticOperand::Absent => Err(what),
        ArithmeticOperand::Double(_) | ArithmeticOperand::Rational(_) => Err(what),
    }
}

fn integer_gcd(a: &BigInt, b: &BigInt) -> BigInt {
    let mut m = a.magnitude().clone();
    let mut n = b.magnitude().clone();
    if m == BigUint::ZERO {
        return BigInt::from(n);
    }
    if n == BigUint::ZERO {
        return BigInt::from(m);
    }
    let shift = std::cmp::min(
        m.trailing_zeros().unwrap_or(0),
        n.trailing_zeros().unwrap_or(0),
    );
    // Strip the common factor of two from `n` and from `m` before the loop:
    // both are odd afterwards, so every subtraction stays odd and only `m`
    // needs re-stripping.
    n >>= n.trailing_zeros().unwrap_or(0);
    loop {
        m >>= m.trailing_zeros().unwrap_or(0);
        if n > m {
            std::mem::swap(&mut n, &mut m);
        }
        m -= &n;
        if m == BigUint::ZERO {
            break;
        }
    }
    BigInt::from(n << shift)
}

/// Normalise a ratio's fields the way `Data.Ratio`'s `%` does: reduce by the
/// gcd of the two fields and move any sign onto the numerator, so the
/// denominator is positive. `Err` carries the H2010 fault message for a zero
/// denominator (`Ratio`'s `%` is partial).
fn ratio_normalized(num: BigInt, den: BigInt) -> Result<(BigInt, BigInt), &'static str> {
    if den.sign() == num_bigint::Sign::NoSign {
        return Err("Ratio has zero denominator");
    }
    let g = integer_gcd(&num, &den);
    // `den` is non-zero, so `g` is too: the division is total, and it is exact
    // by construction.
    let (mut n, mut d) = (num / &g, den / &g);
    if d.sign() == num_bigint::Sign::Minus {
        n = -n;
        d = -d;
    }
    Ok((n, d))
}

/// Dispatch a collection operation (`ValueCallBuiltin`).
///
/// Container reads copy (RC++) any child refs the result claims so both the
/// source and the new container own them. Arena exhaustion is reported as a
/// build-time bug (`debug_assert!`) and a detectable no-op — open collections
/// grow up to the pre-allocated pool, so a correctly-budgeted program never
/// exhausts it.
fn exec_value_call_builtin<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    op: ValueBuiltinOp,
    env: ArenaRef,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    use ValueBuiltinOp::*;
    // The ARGUMENTS are the callable's env fields, already `ArenaRef`s in
    // application order. Reading them from the env instead of from registers is
    // what removes the register from a primitive's call: `map f xs` cannot name
    // two registers because it no longer has any to name.
    let args: Vec<ArenaRef> = match world.arena.get(env) {
        Some(Value::Sum(_, fs)) => fs.clone(),
        _ => Vec::new(),
    };
    let args: &[ArenaRef] = &args;
    // LazyCons is the lazy list constructor (`:` in complete mode): it must
    // NOT force its tail (that is the laziness), so it bypasses the blanket
    // demand loop below. Nil has no arguments to demand.
    match op {
        LazyCons => {
            let Some(xr) = Some(args[0]).and_then(|r| world.arena.copy(r).ok()) else {
                return None;
            };
            let Some(tr) = Some(args[1]).and_then(|r| world.arena.copy(r).ok()) else {
                world.arena.drop_ref(xr);
                return None;
            };
            return alloc_owned(ir, world, Value::Cons(xr, tr));
        }
        _ => {}
    }
    // Demand: force every collection argument to WHNF before dispatch, and
    // propagate bottom. Each register is normalized to a fresh claim on its
    // WHNF head (the memo cell keeps its own claim on a forced result), so the
    // op bodies below read the heads unchanged. A bottom argument releases the
    // original claim (the bottom slot survives via its cell) and writes bottom
    // to the dst. In strict mode no thunks exist, so this is a no-op modulo RC.
    // The demand step forces each argument to WHNF so the op bodies below read
    // heads. It does NOT copy: the env already OWNS one claim per field, and
    // `force` memoizes in place, so the forced head is reachable through the
    // same claim. An earlier version copied each head "to normalise it" and
    // then never released the copies — measured: 9 arena slots leaked from one
    // `listArray` call (`only_the_returned_result_crosses_the_region_boundary`).
    let mut forced_args: Vec<ArenaRef> = Vec::with_capacity(args.len());
    for &a in args {
        let head = force(ir, world, a, drops);
        if matches!(world.arena.get(head), Some(Value::Bottom)) {
            // A bottom operand is a fault, and a CLASSIFIER states which one.
            // The blank propagation that follows would reach the consumer
            // (`write`) and be reported there, naming the stream instead of the
            // operation — measured: `show (integerTag a)` with `a = a` said
            // "stdio stream expects a String element" where the instruction it
            // replaced said "`integerTag` needs an Integer operand".
            match op {
                IntegerTag => latch_fault(ir, world, "`integerTag` needs an Integer operand"),
                IntegerMagnitudeBytes => latch_fault(
                    ir,
                    world,
                    "`integerMagnitudeBytes` needs an Integer operand",
                ),
                _ => {}
            }
            return write_bottom_value(ir, world, drops);
        }
        forced_args.push(head);
    }
    let args: &[ArenaRef] = &forced_args;
    match op {
        Cons => {
            // cons x xs: build a new List whose head is x followed by the
            // source elems (`x : xs`). The result recounts (RC++) the source
            // elems and the new element so both the source container and the
            // result own them (the source register is dropped at tick end).
            // Payloads are pooled — no per-tick heap allocation.
            let Some(mut src) = pooled_elems_of(ir, world, args[1], "cons") else {
                return None;
            };
            let Some(xr) = Some(args[0]).and_then(|r| world.arena.copy(r).ok()) else {
                return None;
            };
            for e in &src {
                _ = world.arena.copy(*e);
            }
            let mut out = match world.arena.take_buf(src.len() + 1) {
                Ok(b) => b,
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    return None;
                }
            };
            out.push(xr);
            out.append(&mut src);
            // `src`'s refs moved into `out`; return the emptied pooled buffer.
            world.arena.put_buf(src);
            return alloc_cons_chain(ir, world, out);
        }
        // Handled before the demand loop (they must not force their tail / have
        // no arguments); unreachable here.
        LazyCons => unreachable!("LazyCons is handled before the demand loop"),
        Length => {
            // The IR doc says Length covers list/set/map: each container
            // reports its entry count. An immutable array reports its FLAT
            // element count — the least-surprise reading of "direct primitive
            // reads" (`arrayElems` returns exactly that many elements), and the
            // only count an array has that does not require `Ix` math.
            //
            // A lazy `Cons` chain is WALKED (forcing each tail), which is what
            // stops Complete mode — the mode `compile` defaults to — from
            // reporting 0 for every cons-built list. The full lazy
            // consumer/producer work (infinite `from`, lazy `map`) is Task 5;
            // this is only enough to report the real count, so an INFINITE
            // chain still terminates by arena exhaustion rather than looping
            // forever.
            //
            // Nothing else has a length. The old arm answered 0 for every
            // non-container (`length 1.0`, `length (mappend 1.0 2.0)`), which
            // is a silent wrong answer; inference now rejects those, and this
            // arm faults loudly as a belt-and-suspenders so a path that ever
            // slipped through could not answer 0 either.
            let n: i64 = match Some(args[0]).and_then(|r| world.arena.get(r)) {
                Some(Value::Map { pairs, .. }) => pairs.len() as i64,
                Some(Value::Set { elems }) => elems.len() as i64,
                Some(Value::Array { elems, .. }) => elems.len() as i64,
                Some(Value::Nil) => 0,
                Some(Value::Cons(..)) => {
                    let Some(head) = Some(args[0]) else {
                        latch_fault(ir, world, "length: absent list operand");
                        return None;
                    };
                    let mut cur = head;
                    let mut count: i64 = 0;
                    loop {
                        let next = force(ir, world, cur, drops);
                        match world.arena.get(next) {
                            Some(Value::Cons(_, t)) => {
                                count += 1;
                                let tail = *t;
                                if tail == next {
                                    // A self-referential tail: stop instead of
                                    // spinning (the arena bound would otherwise
                                    // stop it, less legibly).
                                    break;
                                }
                                cur = tail;
                            }
                            Some(Value::Nil) => break,
                            _ => break,
                        }
                    }
                    count
                }
                _ => {
                    latch_fault(ir, world, "length: operand is not a list");
                    return None;
                }
            };
            // LIFTED: `length :: [a] -> Int` (§9.1), and `Int` is
            // `data Int = I# Int#` — one constructor over the unboxed word.
            // GHC 9.10.3 measures `length [1.0,2.0] + 1` as
            // `(+ $fNumInt (length …) (I# 1#))`, i.e. the length is a LIFTED
            // `Int` and `(+)` consumes lifted operands. Returning the bare word
            // put an UNLIFTED payload in a lifted position, which is the shape
            // "nothing exists without a constructor" forbids — measured as
            // "`Int` arithmetic needs `Int` operands" at the next operation.
            return alloc_int(ir, world, n);
        }
        Head => {
            let first = {
                let Some(r) = Some(args[0]) else {
                    return None;
                };
                match world.arena.get(r) {
                    Some(Value::Cons(h, _)) => Some(*h),
                    _ => None,
                }
            };
            return match first {
                // `Just e`: the Sum owns a counted ref on the element (the list
                // keeps its own ownership). `Nothing`: an empty sum payload.
                Some(e) => match copy_owned(ir, world, e) {
                    Some(ce) => {
                        let mut payload = match world.arena.take_buf(1) {
                            Ok(b) => b,
                            Err(_) => {
                                latch_exhaustion(ir, world, "value buffer pool");
                                return None;
                            }
                        };
                        payload.push(ce);
                        // `Just e` is tag 1: §6.1.8 declares
                        // `data Maybe a = Nothing | Just a`, and the tag is the
                        // declaration index (§4.2.1).
                        alloc_owned(ir, world, Value::Sum(1, payload))
                    }
                    None => None,
                },
                None => alloc_owned(ir, world, Value::Sum(0, vec![])),
            };
        }
        Map => {
            // map f xs: dispatch f per element via a one-arg closure call.
            let Some(src) = pooled_elems_of(ir, world, args[1], "map") else {
                return None;
            };
            let mut out = match world.arena.take_buf(src.len()) {
                Ok(b) => b,
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    return None;
                }
            };
            for e in &src {
                if let Some(o) = call_closure_single(ir, world, args[0], *e, drops) {
                    out.push(o);
                }
            }
            world.arena.put_buf(src);
            return alloc_cons_chain(ir, world, out);
        }
        ListEmpty => {
            // list: an empty List. Open collections have no capacity — the
            // list grows via cons/append up to the pre-allocated arena pool.
            return alloc_cons_chain(ir, world, Vec::new());
        }
        Tail => {
            // tail xs: the source without its head. For a lazy Cons the tail is
            // returned UNFORCED (a thunk, another cons, or Nil) — this is the
            // laziness that makes infinite sequences productive. For the
            // array-backed List the result claims elems[1..]: recount (RC++)
            // every element the source owns, allocate the tail list over the
            // kept slice, then release the extra count on the removed head —
            // the source keeps its single claim, and the head is never freed
            // mid-tick. An empty array list is its own tail; Nil's tail is Nil.
            match Some(args[0]).and_then(|r| world.arena.get(r)) {
                Some(Value::Cons(_, t)) => {
                    return copy_owned(ir, world, *t);
                }
                Some(Value::Nil) => {
                    return alloc_owned(ir, world, Value::Nil);
                }
                _ => {
                    let Some(mut kept) = pooled_elems_of(ir, world, args[0], "tail") else {
                        return None;
                    };
                    if kept.is_empty() {
                        return alloc_cons_chain(ir, world, Vec::new());
                    }
                    for e in &kept {
                        _ = world.arena.copy(*e);
                    }
                    let head = kept[0];
                    kept.remove(0);
                    return alloc_cons_chain(ir, world, kept);
                    world.arena.drop_ref(head);
                }
            }
        }
        Filter => {
            // filter p xs: keep the elements for which the unary predicate
            // returns Bool(true). A kept element is recounted (RC++) into the
            // result list so both the source and the result own it; the
            // predicate's Bool result is released after each call.
            let Some(src) = pooled_elems_of(ir, world, args[1], "filter") else {
                return None;
            };
            let mut kept = match world.arena.take_buf(src.len()) {
                Ok(b) => b,
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    return None;
                }
            };
            for e in &src {
                let pred = call_closure_single(ir, world, args[0], *e, drops);
                let is_keep = match pred {
                    Some(pr) => world
                        .arena
                        .get(pr)
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    None => false,
                };
                if is_keep {
                    if let Ok(c) = world.arena.copy(*e) {
                        kept.push(c);
                    }
                }
                if let Some(pr) = pred {
                    world.arena.drop_ref(pr);
                }
            }
            world.arena.put_buf(src);
            return alloc_cons_chain(ir, world, kept);
        }
        ConcatMap => {
            // bind xs f: for each element, call f -> a List, splicing all the
            // resulting lists into one (`concatMap`). Element and result
            // payloads are pooled.
            let Some(src) = pooled_elems_of(ir, world, args[1], "concatMap") else {
                return None;
            };
            let mut out = match world.arena.take_buf(src.len()) {
                Ok(b) => b,
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    return None;
                }
            };
            for e in &src {
                if let Some(lr) = call_closure_single(ir, world, args[0], *e, drops) {
                    if let Some(sub) = pooled_elems_of_ref(ir, world, lr) {
                        for s in &sub {
                            if let Ok(c) = world.arena.copy(*s) {
                                out.push(c);
                            }
                        }
                        world.arena.put_buf(sub);
                    }
                    world.arena.drop_ref(lr);
                }
            }
            world.arena.put_buf(src);
            return alloc_cons_chain(ir, world, out);
        }
        AppendList => {
            // __append_list xs ys: the concatenation of two lists (Monoid
            // mappend). Every element is recounted for the result.
            let Some(mut left) = pooled_elems_of(ir, world, args[0], "__append_list") else {
                return None;
            };
            let Some(mut right) = pooled_elems_of(ir, world, args[1], "__append_list") else {
                return None;
            };
            for e in &left {
                _ = world.arena.copy(*e);
            }
            for e in &right {
                _ = world.arena.copy(*e);
            }
            let mut out = match world.arena.take_buf(left.len() + right.len()) {
                Ok(b) => b,
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    return None;
                }
            };
            out.append(&mut left);
            out.append(&mut right);
            world.arena.put_buf(left);
            world.arena.put_buf(right);
            return alloc_cons_chain(ir, world, out);
        }
        ConcatString => {
            // `String` is `[Char]`, so concatenation IS list append: read both
            // sides as text at the boundary, then REBUILD the result as a cons
            // chain. Producing `Value::String` here was a second representation
            // of the same type, and the operations that read one form faulted on
            // the other.
            let text = chain_to_text(world, args[0])
                .zip(chain_to_text(world, args[1]))
                .map(|(a, b)| format!("{a}{b}"));
            return text.and_then(|t| chars_to_chain(ir, world, &t));
        }
        ShowDouble => {
            // `show_double x`: one projection (`unD#`) when `x` is a LIFTED
            // `Double` (`Sum(D#, [Double#])`), and the bare payload when IR wrote
            // one directly.
            let v = Some(args[0]).and_then(|r| {
                un_double_hash(&world.arena, r)
                    .or_else(|| world.arena.get(r).and_then(value_to_f64))
            });
            return v.and_then(|x| chars_to_chain(ir, world, &format!("{x:?}")));
        }
        ShowInt => {
            // `show_int 3` renders `3` (decimal, no fractional part). The operand
            // is a LIFTED `Int` — `data Int = I# Int#`, i.e. `Sum(I#, [Int#])` —
            // so the word is one projection down (`unI#`). A `Double` operand is
            // truncated defensively; typing makes it unreachable.
            let v = Some(args[0]).and_then(|r| {
                un_int_hash(&world.arena, r)
                    .or_else(|| world.arena.get(r).and_then(value_to_f64).map(|f| f as i64))
            });
            return v.and_then(|i| chars_to_chain(ir, world, &i.to_string()));
        }
        ShowInteger => {
            // Exact decimal expansion: no truncation fallback, because
            // `show_integer` is typed `Integer -> String` — a non-`Integer`
            // operand is a lowering bug and yields "no value", never a rounded
            // rendering of a bignum.
            let v = match Some(args[0]) {
                Some(r) => {
                    let head = force(ir, world, r, drops);
                    integer_of(&world.arena, head).map(|i| i.to_string())
                }
                None => None,
            };
            return v.and_then(|s| chars_to_chain(ir, world, &s));
        }
        IntegerTag => {
            // The `IS`/`IP`/`IN` boundary: "fits `Int#`" is
            // `BigInt::to_i64().is_some()`, NOT "magnitude below 64 bits" —
            // measured, `-2^63` is `IS` although its magnitude needs 64 bits.
            let big = forced_bigint(ir, world, args[0], drops);
            let Some(big) = big else {
                latch_fault(ir, world, "`integerTag` needs an Integer operand");
                return None;
            };
            let tag: i64 = if big.to_i64().is_some() {
                0
            } else if big.sign() == num_bigint::Sign::Minus {
                2
            } else {
                1
            };
            return alloc_int(ir, world, tag);
        }
        IntegerMagnitudeBytes => {
            let big = forced_bigint(ir, world, args[0], drops);
            let Some(big) = big else {
                latch_fault(ir, world, "`integerMagnitudeBytes` needs an Integer");
                return None;
            };
            return alloc_int(ir, world, integer_magnitude_bytes(&big).len() as i64);
        }
        Fault => {
            // `__fault` — the language's own bottom. It LATCHES; there is no value
            // to return. Its MESSAGE is its argument: the declaration is
            // `String -> a`, so the string is the fault text. The literal
            // `"__fault"` was the message before, which made the kernel's own
            // text the answer instead of the caller's.
            // `args` are ARENA refs (the same shape every other arm reads),
            // not register indices.
            // `String` is `[Char]`, so the message is a CONS CHAIN, not a
            // `Value::String` — reading the latter answered `None` and made the
            // kernel's own text the message (measured: `__fault "boom"` reported
            // `__fault`).
            let msg = args
                .first()
                .and_then(|r| chain_to_text(world, *r))
                .unwrap_or_else(|| "__fault".to_string());
            latch_fault(ir, world, &msg);
            return None;
        }
        // ---- Unary numeric primitives, ONE PER (operation, representation) ----
        //
        // Each arm KNOWS its own representation, because the name says it. That
        // is the point: a shared `abs` arm would have to choose between
        // `wrapping_abs` and an exact `BigInt` from the operand's RUNTIME shape,
        // and the shape cannot say — measured on GHC 9.10.3, `a = I# 42#` and
        // `b = IS 42#` are the same tag over the same `Int#` payload.
        NegateInt => {
            let v = Some(args[0]).and_then(|r| un_int_hash(&world.arena, r));
            return v.and_then(|i| alloc_int(ir, world, 0i64.wrapping_sub(i)));
        }
        AbsInt => {
            // `wrapping_abs`: `i64::MIN` has no positive counterpart, and GHC
            // 9.10.3's `abs (minBound :: Int)` is `minBound` — measured. The
            // exact answer belongs to `AbsInteger` below, not here.
            let v = Some(args[0]).and_then(|r| un_int_hash(&world.arena, r));
            return v.and_then(|i| alloc_int(ir, world, i.wrapping_abs()));
        }
        SignumInt => {
            let v = Some(args[0]).and_then(|r| un_int_hash(&world.arena, r));
            return v.and_then(|i| alloc_int(ir, world, i.signum()));
        }
        NegateInteger => {
            let v = Some(args[0]).and_then(|r| integer_of(&world.arena, r));
            return v.and_then(|i| alloc_integer(ir, world, num_bigint::BigInt::from(-i)));
        }
        AbsInteger => {
            // EXACT: no machine word, so `abs minBound :: Integer` is `+2^63`
            // (GHC agrees) — the OPPOSITE of `AbsInt`, which is why one
            // instruction cannot serve both.
            let v = Some(args[0]).and_then(|r| integer_of(&world.arena, r));
            return v.and_then(|i| alloc_integer(ir, world, i.magnitude().clone().into()));
        }
        SignumInteger => {
            let v = Some(args[0]).and_then(|r| integer_of(&world.arena, r));
            return v.and_then(|i| {
                let zero = num_bigint::BigInt::from(0);
                let sign = if i < zero {
                    num_bigint::BigInt::from(-1)
                } else if i > num_bigint::BigInt::from(0) {
                    num_bigint::BigInt::from(1)
                } else {
                    num_bigint::BigInt::from(0)
                };
                alloc_integer(ir, world, sign)
            });
        }
        NegateDouble => {
            // The operand is a LIFTED `Double` — `Sum(D#, [DoubleHash])` — so
            // the number is one projection down. Reading the arena slot
            // directly answered `None` for every real operand and the whole
            // application produced nothing (measured: `abs (0.0 - 3.5)`
            // returned the unapplied `BuiltinCallable`).
            let f = double_operand(ir, world, Some(args[0]), drops);
            return f.and_then(|f| alloc_double(ir, world, -f));
        }
        AbsDouble => {
            let f = double_operand(ir, world, Some(args[0]), drops);
            return f.and_then(|f| alloc_double(ir, world, f.abs()));
        }
        SignumDouble => {
            // GHC: `signum` of `-0.0` is `-0.0` and of `NaN` is `NaN`, so the
            // value passes through instead of being compared into `0.0`.
            let v = double_operand(ir, world, Some(args[0]), drops);
            return v.and_then(|f| {
                alloc_double(
                    ir,
                    world,
                    if f > 0.0 {
                        1.0
                    } else if f < 0.0 {
                        -1.0
                    } else {
                        f
                    },
                )
            });
        }
        RecipDouble => {
            let f = double_operand(ir, world, Some(args[0]), drops);
            return f.and_then(|f| alloc_double(ir, world, 1.0 / f));
        }
        RecipBuffer => {
            let handle = {
                let h = force(ir, world, args[0], drops);
                match world.arena.get(h) {
                    Some(Value::Buffer(handle)) => Some(handle.clone()),
                    _ => None,
                }
            };
            let Some(handle) = handle else {
                latch_fault(ir, world, "`recip` on a buffer needs a buffer operand");
                return None;
            };
            let page = buffer_unary_page(ir, world, ValueUnOp::Recip, handle)?;
            return alloc_owned(ir, world, Value::Buffer(page));
        }
        // ---- The BUFFER family ----
        //
        // A buffer is a whole block, not a number: `fromInteger` fills it with
        // the scalar and the ring operations are element-wise. One declaration
        // per operation covers every element type, because the element is a
        // type variable in the instance head.
        FromIntegerBuffer | FromRationalBuffer => {
            let v = match arithmetic_operand(ir, world, Some(args[0]), drops) {
                ArithmeticOperand::Double(f) => Some(f),
                ArithmeticOperand::Int(i) => Some(i as f64),
                ArithmeticOperand::Integer(ref i) => Some(integer_to_f64(i)),
                _ => None,
            };
            let Some(f) = v else {
                latch_fault(ir, world, "a buffer literal needs a numeric operand");
                return None;
            };
            return alloc_buffer_filled(ir, world, f);
        }
        AddBuffer => return buffer_bin_op(ir, world, args, drops, BinArith::Add),
        SubBuffer => return buffer_bin_op(ir, world, args, drops, BinArith::Sub),
        MulBuffer => return buffer_bin_op(ir, world, args, drops, BinArith::Mul),
        DivBuffer => return buffer_bin_op(ir, world, args, drops, BinArith::Div),
        // ---- The conversions the numeric instances' bodies call ----
        //
        // A method with a BODY calls a NAMED operation rather than relying on a
        // primitive dispatch: `fromInteger n = __from_integer_int n`. The
        // operation is the same conversion, and the instruction that performs it
        // is `Op::Builtin(FromInteger*)`.
        FromIntegerInt => {
            let src = alloc_from_integer(ir, world, args[0], crate::ir::ValueTyTag::Int, drops)?;
            return Some(src);
        }
        FromIntegerInteger => {
            let src =
                alloc_from_integer(ir, world, args[0], crate::ir::ValueTyTag::Integer, drops)?;
            return Some(src);
        }
        FromIntegerDouble => {
            let src = alloc_from_integer(ir, world, args[0], crate::ir::ValueTyTag::Double, drops)?;
            return Some(src);
        }
        FromRationalDouble => {
            let src =
                alloc_from_rational(ir, world, args[0], crate::ir::ValueTyTag::Double, drops)?;
            return Some(src);
        }
        // ---- Binary ring operations, one per type ----
        //
        // The operand is read on the DECLARATION's track, so `Int` wraps and
        // `Integer` is exact — the two share a runtime shape, so this is the
        // only place that can tell them apart.
        AddInt => scalar_bin_int(ir, world, args, drops, |a, b| a.wrapping_add(b)),
        SubInt => scalar_bin_int(ir, world, args, drops, |a, b| a.wrapping_sub(b)),
        MulInt => scalar_bin_int(ir, world, args, drops, |a, b| a.wrapping_mul(b)),
        AddInteger => scalar_bin_integer(ir, world, args, drops, |a, b| a + b),
        SubInteger => scalar_bin_integer(ir, world, args, drops, |a, b| a - b),
        MulInteger => scalar_bin_integer(ir, world, args, drops, |a, b| a * b),
        AddDouble => scalar_bin_double(ir, world, args, drops, |a, b| a + b),
        SubDouble => scalar_bin_double(ir, world, args, drops, |a, b| a - b),
        MulDouble => scalar_bin_double(ir, world, args, drops, |a, b| a * b),
        DivDouble => scalar_bin_double(ir, world, args, drops, |a, b| a / b),
        // ---- Ordering and equality, one per TYPE ----
        //
        // A type supplies `(==)` and `(<)`; `compare` is written in the
        // LANGUAGE over them, so these are the only two ordering facts a
        // declaration carries.
        LtInt => scalar_bin_bool(ir, world, args, drops, |arena, a, b| {
            match (un_int_hash(arena, a), un_int_hash(arena, b)) {
                (Some(x), Some(y)) => Some(x < y),
                _ => None,
            }
            .ok_or("`__lt_int` needs two `Int` operands")
        }),
        LtInteger => scalar_bin_bool(ir, world, args, drops, |arena, a, b| {
            match (integer_of(arena, a), integer_of(arena, b)) {
                (Some(x), Some(y)) => Some(x < y),
                _ => None,
            }
            .ok_or("`__lt_integer` needs two `Integer` operands")
        }),
        LtDouble => scalar_bin_bool(ir, world, args, drops, |arena, a, b| {
            // IEEE 754: `NaN < x` and `x < NaN` are both False, which is what
            // makes `compare` answer `GT` for an unordered pair in GHC's
            // definition (`if x < y then LT else if x == y then EQ else GT`).
            match (un_double_hash(arena, a), un_double_hash(arena, b)) {
                (Some(x), Some(y)) => Some(x < y),
                _ => None,
            }
            .ok_or("`__lt_double` needs two `Double` operands")
        }),
        LtChar => scalar_bin_bool(ir, world, args, drops, |arena, a, b| {
            match (un_char_hash(arena, a), un_char_hash(arena, b)) {
                (Some(x), Some(y)) => Some(x < y),
                _ => None,
            }
            .ok_or("`__lt_char` needs two `Char` operands")
        }),
        EqInt => scalar_bin_bool(ir, world, args, drops, |arena, a, b| {
            match (un_int_hash(arena, a), un_int_hash(arena, b)) {
                (Some(x), Some(y)) => Some(x == y),
                _ => None,
            }
            .ok_or("`__eq_int` needs two `Int` operands")
        }),
        EqInteger => scalar_bin_bool(ir, world, args, drops, |arena, a, b| {
            match (integer_of(arena, a), integer_of(arena, b)) {
                (Some(x), Some(y)) => Some(x == y),
                _ => None,
            }
            .ok_or("`__eq_integer` needs two `Integer` operands")
        }),
        EqDouble => scalar_bin_bool(ir, world, args, drops, |arena, a, b| {
            // IEEE 754: `NaN /= NaN`, which is why `Eq Double` cannot be a
            // structural comparison of two `DoubleHash` leaves.
            match (un_double_hash(arena, a), un_double_hash(arena, b)) {
                (Some(x), Some(y)) => Some(x == y),
                _ => None,
            }
            .ok_or("`__eq_double` needs two `Double` operands")
        }),
        EqChar => scalar_bin_bool(ir, world, args, drops, |arena, a, b| {
            match (un_char_hash(arena, a), un_char_hash(arena, b)) {
                (Some(x), Some(y)) => Some(x == y),
                _ => None,
            }
            .ok_or("`__eq_char` needs two `Char` operands")
        }),
        // ---- `Integral`, one declaration per (operation, type) ----
        //
        // §6.4.2's four division methods. `checked_*` because division by zero
        // and `Int`'s overflow have no total answer: GHC raises
        // `divide by zero` and, for `quot minBound (-1)`, overflows — so the
        // fault path here is the one place the arithmetic is allowed to be
        // partial, exactly as the `ValueQuot` kernel was.
        QuotInt => scalar_bin_int_checked(ir, world, args, drops, i64::checked_div),
        RemInt => scalar_bin_int_checked(ir, world, args, drops, i64::checked_rem),
        DivInt => scalar_bin_int_checked(ir, world, args, drops, int_div_floor),
        ModInt => scalar_bin_int_checked(ir, world, args, drops, int_mod_floor),
        QuotInteger => scalar_bin_integer_checked(ir, world, args, drops, |a, b| {
            if b == BigInt::from(0) {
                None
            } else {
                Some(a / b)
            }
        }),
        RemInteger => scalar_bin_integer_checked(ir, world, args, drops, |a, b| {
            if b == BigInt::from(0) {
                None
            } else {
                Some(a % b)
            }
        }),
        DivInteger => scalar_bin_integer_checked(ir, world, args, drops, |a, b| {
            if b == BigInt::from(0) {
                None
            } else {
                Some(integer_div_floor(a, b))
            }
        }),
        ModInteger => scalar_bin_integer_checked(ir, world, args, drops, |a, b| {
            if b == BigInt::from(0) {
                None
            } else {
                Some(integer_mod_floor(a, b))
            }
        }),
        ToIntegerInt => {
            let Some(&a) = args.first() else {
                latch_fault(ir, world, "`toInteger` needs one operand");
                return None;
            };
            let x = force(ir, world, a, drops);
            match un_int_hash(&world.arena, x) {
                Some(i) => alloc_integer(ir, world, BigInt::from(i)),
                None => {
                    latch_fault(ir, world, "`__to_integer_int` needs an `Int` operand");
                    None
                }
            }
        }
        ToIntegerInteger => {
            // The identity on `Integer`: `toInteger (n :: Integer)` is `n`, and
            // the operand is already the declared representation.
            let Some(&a) = args.first() else {
                latch_fault(ir, world, "`toInteger` needs one operand");
                return None;
            };
            let x = force(ir, world, a, drops);
            match integer_of(&world.arena, x) {
                Some(n) => alloc_integer(ir, world, n),
                None => {
                    latch_fault(
                        ir,
                        world,
                        "`__to_integer_integer` needs an `Integer` operand",
                    );
                    None
                }
            }
        }
        // ---- Immutable array storage (flat, type-agnostic) ----
        // The BUFFER instance's unary operations. A buffer is a whole block, so
        // these are element-wise slice operations rather than scalar payload
        // readers — and that is exactly why they are separate names: `Num
        // (FixedBuffer e)` is a `Num`, but its `negate` is not a number's.
        NegateBuffer => {
            let handle = {
                let h = force(ir, world, args[0], drops);
                match world.arena.get(h) {
                    Some(Value::Buffer(handle)) => Some(handle.clone()),
                    _ => None,
                }
            };
            let Some(handle) = handle else {
                latch_fault(ir, world, "`negate` on a buffer needs a buffer operand");
                return None;
            };
            let page = buffer_unary_page(ir, world, ValueUnOp::Negate, handle)?;
            return alloc_owned(ir, world, Value::Buffer(page));
        }
        AbsBuffer => {
            let handle = {
                let h = force(ir, world, args[0], drops);
                match world.arena.get(h) {
                    Some(Value::Buffer(handle)) => Some(handle.clone()),
                    _ => None,
                }
            };
            let Some(handle) = handle else {
                latch_fault(ir, world, "`abs` on a buffer needs a buffer operand");
                return None;
            };
            let page = buffer_unary_page(ir, world, ValueUnOp::Abs, handle)?;
            return alloc_owned(ir, world, Value::Buffer(page));
        }
        SignumBuffer => {
            let handle = {
                let h = force(ir, world, args[0], drops);
                match world.arena.get(h) {
                    Some(Value::Buffer(handle)) => Some(handle.clone()),
                    _ => None,
                }
            };
            let Some(handle) = handle else {
                latch_fault(ir, world, "`signum` on a buffer needs a buffer operand");
                return None;
            };
            let page = buffer_unary_page(ir, world, ValueUnOp::Signum, handle)?;
            return alloc_owned(ir, world, Value::Buffer(page));
        }
        ArrayFromList => {
            // arrayFromList bounds xs: store the bounds value verbatim (an
            // ordinary `Tuple2 i i`) together with the flat elements. Both the
            // bounds ref and every element ref are recounted, so the new array
            // owns them independently of the source registers.
            //
            // The flat storage needs the ARRAY-BACKED list form. A cons-built
            // list (`1.0 : 2.0 : []`, which Complete mode lowers to a lazy cons
            // chain) has no flat element Vec, so it is a clean fault — leaving
            // the destination silently unbound would be a wrong result on the
            // canonical Haskell list syntax.
            let Some(elems) = pooled_elems_of(ir, world, args[1], "arrayFromList") else {
                // (Pool exhaustion, if that was the cause, already latched;
                // first latch wins.)
                latch_fault(ir, world, "arrayFromList: expected a list of elements");
                return None;
            };
            let Some(bounds) = Some(args[0]) else {
                world.arena.put_buf(elems);
                latch_fault(ir, world, "arrayFromList: bounds operand is unbound");
                return None;
            };
            let Some(bounds) = copy_owned(ir, world, bounds) else {
                world.arena.put_buf(elems);
                return None;
            };
            for e in &elems {
                _ = world.arena.copy(*e);
            }
            return alloc_owned(ir, world, Value::Array { bounds, elems });
        }
        ArraySeed => {
            // arraySeed bounds init: build an array whose EVERY position is the
            // given seed value. `size` claims on the same init ref are pooled
            // (no per-position arena allocation; the array owns one ref per
            // slot, released on drop). Inverted bounds give a VALID EMPTY
            // array (Q3): `size <= 0` stores zero elements.
            // `arraySeed bounds size init` — the SIZE comes from the language
            // (`rangeSize b`), exactly as `Data.Array.Base`'s `newArray` gets its
            // extent from the class method. The bounds travel only to be STORED;
            // nothing here infers a shape from their value, so a user `Ix`
            // instance works.
            let Some(bounds) = Some(args[0]) else {
                latch_fault(ir, world, "arraySeed: bounds operand is unbound");
                return None;
            };
            let size = match forced_i64(ir, world, args[1], drops) {
                Some(n) => n,
                None => {
                    latch_fault(ir, world, "arraySeed: size is not an Int");
                    return None;
                }
            };
            let Some(init) = Some(args[2]) else {
                latch_fault(ir, world, "arraySeed: seed operand is unbound");
                return None;
            };
            let mut elems = Vec::new();
            if size > 0 {
                let n = usize::try_from(size).unwrap_or(usize::MAX);
                let mut buf = match world.arena.take_buf(n) {
                    Ok(b) => b,
                    Err(_) => {
                        latch_exhaustion(ir, world, "value buffer pool");
                        return None;
                    }
                };
                let mut ok = true;
                for _ in 0..n {
                    match world.arena.copy(init) {
                        Ok(r) => buf.push(r),
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    for r in &buf {
                        world.arena.drop_ref(*r);
                    }
                    world.arena.put_buf(buf);
                    latch_exhaustion(ir, world, "value arena capacity");
                    return None;
                }
                elems = buf;
            }
            let Some(bounds) = copy_owned(ir, world, bounds) else {
                for r in &elems {
                    world.arena.drop_ref(*r);
                }
                world.arena.put_buf(elems);
                return None;
            };
            return alloc_owned(ir, world, Value::Array { bounds, elems });
        }
        ArrayFromAssocs => {
            // arrayFromAssocs bounds assocs: build an immutable array whose
            // every position starts as ONE shared lazy hole (a callable over
            // the synthetic hole fragment), then overlay the index-typed
            // associations (last wins). Forcing an unlisted position runs the
            // hole fragment, which latches the clean "undefined array element"
            // fault (GHC's `undefined` for absent array positions). Large holes
            // are cheap: one callable claimed by every slot, no per-slot arena
            // allocation beyond the ref claims.
            let Some(bounds) = Some(args[0]) else {
                latch_fault(ir, world, "arrayFromAssocs: bounds operand is unbound");
                return None;
            };
            // `arrayFromAssocs bounds size assocs` — the SIZE comes from the
            // language (`rangeSize b`) and every association already carries a
            // FLAT offset (`index b i`), exactly as `Data.Array.Base`'s `array`
            // hands `unsafeArray` a `[(Int, e)]`. Nothing here reads the bounds'
            // shape, so any `Ix` instance works — including one whose index type
            // happens to have two fields, which no shape test can tell from a
            // 2-D index.
            let size = match forced_i64(ir, world, args[1], drops) {
                Some(n) => n,
                None => {
                    latch_fault(ir, world, "arrayFromAssocs: size is not an Int");
                    return None;
                }
            };
            let mut elems = Vec::new();
            if size > 0 {
                let n = usize::try_from(size).unwrap_or(usize::MAX);
                match world.arena.take_buf(n) {
                    Ok(buf) => elems = buf,
                    Err(_) => {
                        latch_exhaustion(ir, world, "value buffer pool");
                        return None;
                    }
                }
                // Build the ONE shared hole: a callable over the synthetic hole
                // fragment with an empty env (the body takes no captures) and a
                // memo cell (a forced hole memoizes bottom into the SHARED
                // cell, so every position observes the same divergence). The
                // construction shape mirrors `ValueCallLazy`.
                let Some(frag) = ir.array_hole_frag else {
                    world.arena.put_buf(elems);
                    latch_fault(ir, world, "arrayFromAssocs: no hole fragment");
                    return None;
                };
                let Some(cell) = alloc_owned(ir, world, Value::ThunkCell(ThunkState::Unforced))
                else {
                    world.arena.put_buf(elems);
                    return None;
                };
                let Some(env) = alloc_owned(ir, world, Value::Sum(0, vec![])) else {
                    world.arena.drop_ref(cell);
                    world.arena.put_buf(elems);
                    return None;
                };
                let Some(hole) = alloc_owned(
                    ir,
                    world,
                    Value::Callable {
                        fragment: frag,
                        env,
                        arg: None,
                        cell: Some(cell),
                    },
                ) else {
                    world.arena.drop_ref(env);
                    world.arena.drop_ref(cell);
                    world.arena.put_buf(elems);
                    return None;
                };
                // `size` claims on the same ref: one claim per slot, released
                // when the array (or a later association) drops it. The pooled
                // buffer starts EMPTY (`take_buf` returns len 0), so push one
                // claim per slot (mirrors the `arraySeed` fill).
                let mut ok = true;
                for _ in 0..n {
                    match world.arena.copy(hole) {
                        Ok(c) => elems.push(c),
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    for r in &elems {
                        world.arena.drop_ref(*r);
                    }
                    world.arena.drop_ref(hole);
                    world.arena.put_buf(elems);
                    latch_exhaustion(ir, world, "value arena capacity");
                    return None;
                }
                world.arena.drop_ref(hole);
            }
            // Overlay the associations: each already carries its FLAT offset
            // (computed by the language's `index b i`), so this reads the offset
            // and replaces the hole claim at that position. In-order application
            // gives last-wins, GHC's measured rule.
            let Some(assocs) = pooled_elems_of(ir, world, args[2], "array") else {
                for r in &elems {
                    world.arena.drop_ref(*r);
                }
                world.arena.put_buf(elems);
                latch_fault(
                    ir,
                    world,
                    "arrayFromAssocs: expected a list of associations",
                );
                return None;
            };
            let mut fault: Option<String> = None;
            let mut aborted = false;
            for pair in &assocs {
                let fields = match world.arena.get(*pair) {
                    Some(Value::Sum(_, fields)) if fields.len() == 2 => [fields[0], fields[1]],
                    _ => {
                        fault = Some(String::from("arrayFromAssocs: association is not a Tuple2"));
                        aborted = true;
                        break;
                    }
                };
                let Some(pos) = forced_i64(ir, world, fields[0], drops) else {
                    fault = Some(String::from("arrayFromAssocs: flat offset is not an Int"));
                    aborted = true;
                    break;
                };
                // An offset outside `[0, size)` is out of bounds: the language's
                // `safeIndex` checks this before the call, so reaching it here
                // means the index list was hand-built. Checked rather than
                // indexed, so it is a clean fault and not a panic.
                if pos < 0 || pos >= size {
                    fault = Some(String::from("arrayFromAssocs: index out of range"));
                    aborted = true;
                    break;
                }
                let Some(fresh) = copy_owned(ir, world, fields[1]) else {
                    aborted = true;
                    break;
                };
                let old = elems[pos as usize];
                elems[pos as usize] = fresh;
                world.arena.drop_ref(old);
            }
            world.arena.put_buf(assocs);
            if aborted {
                for r in &elems {
                    world.arena.drop_ref(*r);
                }
                world.arena.put_buf(elems);
                if let Some(why) = fault {
                    latch_fault(ir, world, &why);
                }
                return None;
            }
            let Some(bounds) = copy_owned(ir, world, bounds) else {
                for r in &elems {
                    world.arena.drop_ref(*r);
                }
                world.arena.put_buf(elems);
                return None;
            };
            return alloc_owned(ir, world, Value::Array { bounds, elems });
        }
        ArrayBounds => {
            // arrayBounds arr: a direct primitive read of the stored bounds
            // value. The result claims its own ref.
            let bounds = match Some(args[0]).and_then(|r| world.arena.get(r)) {
                Some(Value::Array { bounds, .. }) => Some(*bounds),
                _ => None,
            };
            return match bounds.and_then(|b| copy_owned(ir, world, b)) {
                Some(b) => Some(b),
                None => {
                    // (Arena exhaustion, if that was the cause, already
                    // latched; first latch wins.)
                    latch_fault(ir, world, "arrayBounds: operand is not an array");
                    None
                }
            };
        }
        ArrayElems => {
            // arrayElems arr: a direct primitive read of the flat elements as
            // a List. Every element is recounted for the new list.
            let Some(elems) = copy_array_elems(ir, world, args[0]) else {
                latch_fault(ir, world, "arrayElems: operand is not an array");
                return None;
            };
            return alloc_cons_chain(ir, world, elems);
        }
        ArrayFromListChecked => {
            // arrayFromListChecked bounds rangeSize xs: the lenient constructor
            // behind the language-level `listArray`, GHC-faithful. A list
            // SHORTER than `rangeSize` pads the tail with the ONE shared lazy
            // hole (the same fault-on-force object as `array`'s unlisted
            // positions); a LONGER list is silently truncated. The element
            // buffer holds BORROWED refs (no RC change) and the claim loop
            // below claims every slot exactly once, so padding pushes the RAW
            // hole ref and the builder's own claim (`rc 1` from `alloc_owned`)
            // is released only AFTER that loop — never before, when a freed
            // hole slot would make the loop's `copy` a dangling ref.
            let Some(mut elems) = pooled_elems_of(ir, world, args[2], "listArray") else {
                latch_fault(ir, world, "listArray: expected a list of elements");
                return None;
            };
            let size_reg = match Some(args[1]) {
                Some(r) => r,
                None => {
                    world.arena.put_buf(elems);
                    latch_fault(ir, world, "listArray: the rangeSize operand is unbound");
                    return None;
                }
            };
            let expected = match forced_i64(ir, world, size_reg, drops) {
                // A negative computed rangeSize means an empty domain (prelude
                // `Ix` returns 0 for inverted bounds; user instances could
                // return less — clamp defensively, mirroring GHC's
                // `safeRangeSize`).
                Some(n) => n.max(0),
                None => {
                    world.arena.put_buf(elems);
                    latch_fault(ir, world, "listArray: rangeSize is not an integral number");
                    return None;
                }
            };
            let mut pad_hole: Option<ArenaRef> = None;
            if elems.len() as i64 > expected {
                // Extras are silently dropped. They were BORROWED refs (owned by
                // the source list), so a plain truncate suffices — no per-ref
                // drop, no RC bookkeeping.
                elems.truncate(expected as usize);
            } else if (elems.len() as i64) < expected {
                // Ensure the buffer can hold the padded length WITHOUT
                // reallocating on the eval path: re-take a pooled buffer sized
                // for `expected`, copy the borrowed refs across (no RC), return
                // the old buffer.
                if elems.capacity() < expected as usize {
                    match world.arena.take_buf(expected as usize) {
                        Ok(mut bigger) => {
                            bigger.extend_from_slice(&elems);
                            world.arena.put_buf(elems);
                            elems = bigger;
                        }
                        Err(_) => {
                            world.arena.put_buf(elems);
                            latch_exhaustion(ir, world, "value buffer pool");
                            return None;
                        }
                    }
                }
                // Build the ONE shared hole exactly like `ArrayFromAssocs`: a
                // callable over the synthetic hole fragment with an empty env
                // and a memo cell (see that arm for the construction shape).
                let Some(frag) = ir.array_hole_frag else {
                    world.arena.put_buf(elems);
                    latch_fault(ir, world, "listArray: no hole fragment");
                    return None;
                };
                let Some(cell) = alloc_owned(ir, world, Value::ThunkCell(ThunkState::Unforced))
                else {
                    world.arena.put_buf(elems);
                    return None;
                };
                let Some(env) = alloc_owned(ir, world, Value::Sum(0, vec![])) else {
                    world.arena.drop_ref(cell);
                    world.arena.put_buf(elems);
                    return None;
                };
                let Some(hole) = alloc_owned(
                    ir,
                    world,
                    Value::Callable {
                        fragment: frag,
                        env,
                        arg: None,
                        cell: Some(cell),
                    },
                ) else {
                    world.arena.drop_ref(env);
                    world.arena.drop_ref(cell);
                    world.arena.put_buf(elems);
                    return None;
                };
                // Push the RAW hole ref (NO `copy`): the claim loop below gives
                // each padded slot exactly one claim; the builder's own claim
                // keeps the target alive until the loop has run.
                while elems.len() < expected as usize {
                    elems.push(hole);
                }
                pad_hole = Some(hole);
            }
            let Some(bounds) = Some(args[0]) else {
                world.arena.put_buf(elems);
                if let Some(hole) = pad_hole {
                    world.arena.drop_ref(hole);
                }
                latch_fault(ir, world, "listArray: bounds operand is unbound");
                return None;
            };
            let Some(bounds) = copy_owned(ir, world, bounds) else {
                world.arena.put_buf(elems);
                if let Some(hole) = pad_hole {
                    world.arena.drop_ref(hole);
                }
                return None;
            };
            for e in &elems {
                _ = world.arena.copy(*e);
            }
            if let Some(hole) = pad_hole {
                // Release the builder's claim AFTER the claim loop: the slot now
                // has one claim per padded copy, which the array's drop
                // balances.
                world.arena.drop_ref(hole);
            }
            return alloc_owned(ir, world, Value::Array { bounds, elems });
        }
        ListRange => {
            // listRange (l, u): the inclusive `[l..=u]` as a flat Int list —
            // the single list-GENERATING primitive, and what `Ix.range` is
            // built on. `l > u` is the empty list (the canonical empty range is
            // `(0, -1)`, which therefore yields no elements). The size is
            // bounded by the arena's free slots up front, so an absurd computed
            // range is a clean fault rather than a long futile allocation.
            let bounds_fields: Option<Vec<ArenaRef>> = Some(args[0])
                .and_then(|r| world.arena.get(r))
                .map(|v| match v {
                    // A `Tuple2` is a product — constructor 0 of its type — so it
                    // may arrive as a tagless `Record` or a `Sum(0, …)`.
                    Value::Sum(_, fields) => fields.clone(),
                    _ => Vec::new(),
                });
            let Some(fields) = bounds_fields else {
                latch_fault(ir, world, "listRange: bounds operand is not a Tuple2");
                return None;
            };
            if fields.len() != 2 {
                latch_fault(ir, world, "listRange: bounds operand is not a Tuple2");
                return None;
            }
            // An `Int` bounds pair is the ordinary case; an `Integer` pair is
            // what `Ix Integer` (the standard instance, and where defaulting
            // lands an unconstrained bounds literal) hands over. Both are read
            // here because they are the same concept — an integral bounds pair
            // — and the enumerated list's ELEMENT type follows the operand.
            //
            // The element kind must be read off the operand BEFORE any
            // narrowing: `forced_i64` answers for an `Integer` slot too (it
            // narrows through `i64::try_from`), so asking it first classified a
            // pair of `Integer`s as an `Int` pair and enumerated `Int` elements
            // for an `Integer` index type. The list then disagreed with its own
            // declared element type, and `indices a` on an `Array Integer e`
            // handed out `Int`s that no `Ix Integer` method accepts — reading
            // `a ! ix` over `indices a` faulted out of range because the offset
            // came from the `Ix Integer` instance while the stored flat layout
            // was addressed with the narrowed value. Classifying by the
            // OPERAND's own kind keeps the two in step.
            let integral_kind = |v: &Value<T>| match v {
                Value::Sum(..) => Some(true),
                Value::IntHash(_) => Some(false),
                _ => None,
            };
            let (k0, k1) = match (
                world
                    .arena
                    .get(fields[0])
                    .map(|v| integral_kind(v).is_some()),
                world
                    .arena
                    .get(fields[1])
                    .map(|v| integral_kind(v).is_some()),
            ) {
                (Some(true), Some(true)) => (true, true),
                _ => (false, false),
            };
            if !(k0 && k1) {
                latch_fault(ir, world, "listRange: bounds are not integral numbers");
                return None;
            }
            // Any `Integer` operand makes the range an `Integer` range: the
            // element type follows the WIDEST operand, and a pair is always
            // homogeneous in a well-typed program.
            let integer = world
                .arena
                .get(fields[0])
                .map(|v| matches!(v, Value::Sum(..)))
                .unwrap_or(false)
                || world
                    .arena
                    .get(fields[1])
                    .map(|v| matches!(v, Value::Sum(..)))
                    .unwrap_or(false);
            let (lo, hi) = match (
                forced_bigint(ir, world, fields[0], drops),
                forced_bigint(ir, world, fields[1], drops),
            ) {
                (Some(lo), Some(hi)) => match (i64::try_from(&lo), i64::try_from(&hi)) {
                    (Ok(lo), Ok(hi)) => (lo, hi),
                    _ => {
                        latch_fault(
                            ir,
                            world,
                            "listRange: bounds exceed the arena's element space",
                        );
                        return None;
                    }
                },
                _ => {
                    latch_fault(ir, world, "listRange: bounds are not integral numbers");
                    return None;
                }
            };
            let n = if hi < lo {
                0usize
            } else {
                // `hi - lo + 1` cannot overflow for a sane bounds pair; a
                // pathological one saturates and is then rejected by the
                // free-slot bound below.
                usize::try_from((hi as i128) - (lo as i128) + 1).unwrap_or(usize::MAX)
            };
            let free_slots = world.arena.capacity().saturating_sub(world.arena.live());
            if n > free_slots {
                latch_fault(
                    ir,
                    world,
                    "listRange: range exceeds the value arena capacity",
                );
                return None;
            }
            let Some(mut elems) = (match world.arena.take_buf(n) {
                Ok(b) => Some(b),
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    None
                }
            }) else {
                return None;
            };
            for k in 0..n {
                let elem = if integer {
                    // A `Sum` owns its payload ref, so the element is built by
                    // `alloc_integer` rather than inline.
                    match alloc_integer(ir, world, BigInt::from(lo + k as i64)) {
                        Some(r) => r,
                        None => {
                            return None;
                        }
                    }
                } else {
                    match alloc_owned(ir, world, Value::IntHash(lo + k as i64)) {
                        Some(r) => r,
                        None => {
                            return None;
                        }
                    }
                };
                // `elem` is already an arena ref (both branches allocate), so it
                // is pushed directly — wrapping it again would double-own it.
                elems.push(elem);
            }
            return alloc_cons_chain(ir, world, elems);
        }
        ArrayIndexFlat => {
            // arrayIndexFlat arr i: read a FLAT offset (the language computed
            // it via `Ix`). The three failure causes stay distinct — a
            // non-array operand, a non-Int offset, and an out-of-range offset;
            // the last is a clean runtime fault through the latched channel,
            // never a panic and never an index into the element Vec (design
            // §Fault policy).
            let len = match Some(args[0]).and_then(|r| world.arena.get(r)) {
                Some(Value::Array { elems, .. }) => elems.len(),
                _ => {
                    latch_fault(ir, world, "arrayIndexFlat: operand is not an array");
                    return None;
                }
            };
            // The index is a LIFTED `Int` (`Sum(I#, [Int#])`), so it is read
            // through `forced_i64` — the ONE Int reader, which also accepts an
            // `Integer` index and a Double that is integral. Matching
            // `Value::IntHash` directly read the UNLIFTED payload, which a
            // typed program never puts in a value position.
            let offset = match Some(args[1]).and_then(|r| forced_i64(ir, world, r, drops)) {
                Some(i) => i,
                None => {
                    latch_fault(ir, world, "arrayIndexFlat: index is not an Int");
                    return None;
                }
            };
            let Some(pos) = flat_index_in_range(offset, len) else {
                latch_fault(ir, world, "arrayIndexFlat: index out of range");
                return None;
            };
            let elem = match Some(args[0]).and_then(|r| world.arena.get(r)) {
                Some(Value::Array { elems, .. }) => Some(elems[pos]),
                _ => None,
            };
            return match elem.and_then(|e| copy_owned(ir, world, e)) {
                Some(e) => Some(e),
                None => {
                    latch_fault(ir, world, "arrayIndexFlat: element is unreadable");
                    None
                }
            };
        }
        ArrayUpdate | ArrayAccum => {
            // arrayUpdate arr assocs / arrayAccum arr f assocs: build a NEW
            // array (the source is never mutated). The source elements are
            // recounted into the result payload, then each INDEX-TYPED
            // (index, value) association — resolved against the source's STORED
            // bounds through the shared shape helper — replaces one element
            // (update) or folds the old value with the new one through `f`
            // (accum). Every failure keeps its own message (the op name plus
            // the specific cause): unsupported index shape, out-of-rectangle
            // index, malformed association, non-callable accumulator — all
            // through the clean fault channel.
            let op_name = if matches!(op, ArrayUpdate) {
                "arrayUpdate"
            } else {
                "arrayAccum"
            };
            let assoc_reg = if matches!(op, ArrayUpdate) {
                args[1]
            } else {
                args[2]
            };
            let Some(assocs) = pooled_elems_of(ir, world, assoc_reg, "array associations") else {
                latch_fault(
                    ir,
                    world,
                    &format!("{op_name}: expected a list of associations"),
                );
                return None;
            };
            let Some(mut out) = copy_array_elems(ir, world, args[0]) else {
                world.arena.put_buf(assocs);
                latch_fault(ir, world, &format!("{op_name}: operand is not an array"));
                return None;
            };
            // The associations arrive with FLAT offsets, computed in the
            // language by `index (arrayBounds a) i` — `Data.Array.Base`'s
            // `(//)`/`accum` do exactly this (`safeIndex (l,u) (numElements
            // arr) i`). Nothing here reads the stored bounds' shape, so any `Ix`
            // instance works; the size bound for the check below is the element
            // count the array already carries.
            let size = out.len() as i64;
            // `Some` carries a cause; `None` while `aborted` means the failure
            // was already latched (arena exhaustion).
            let mut fault: Option<String> = None;
            let mut aborted = false;
            for pair in &assocs {
                // Read the association in a short borrow, then mutate the
                // payload (an `accum` closure call may dispatch a fragment).
                let (index, val) = match indexed_assoc(world, *pair) {
                    Ok(a) => a,
                    Err(why) => {
                        fault = Some(format!("{op_name}: {why}"));
                        aborted = true;
                        break;
                    }
                };
                let Some(offset) = forced_i64(ir, world, index, drops) else {
                    fault = Some(format!("{op_name}: flat offset is not an Int"));
                    aborted = true;
                    break;
                };
                if offset < 0 || offset >= size {
                    fault = Some(format!("{op_name}: index out of range"));
                    aborted = true;
                    break;
                }
                // `offset` is in `[0, size)` of the STORED bounds; the recounted
                // payload has exactly `size` claims, so it is in range.
                let Some(pos) = flat_index_in_range(offset, out.len()) else {
                    fault = Some(format!("{op_name}: index out of range"));
                    aborted = true;
                    break;
                };
                let fresh = if matches!(op, ArrayUpdate) {
                    // Update: the result claims the new value directly.
                    // (`copy_owned` latches exhaustion itself.)
                    copy_owned(ir, world, val)
                } else {
                    // Accum: `f old new`, applied through the closure register
                    // (a curried nest handles the two-argument application).
                    call_closure_args(ir, world, args[1], &[out[pos], val], drops)
                };
                match fresh {
                    Some(f) => {
                        // Replace the result's claim on the old element; the
                        // source array keeps its own claim, so nothing is freed
                        // mid-tick and the original stays intact.
                        let old = out[pos];
                        out[pos] = f;
                        world.arena.drop_ref(old);
                    }
                    None => {
                        // An update only fails on arena exhaustion (already
                        // latched); an accum fails when `f` is not callable.
                        if matches!(op, ArrayAccum) {
                            fault = Some(format!("{op_name}: accumulator is not a function"));
                        }
                        aborted = true;
                        break;
                    }
                }
            }
            world.arena.put_buf(assocs);
            if aborted {
                // Release exactly the claims the result payload holds (the
                // source array's claims are untouched).
                for r in &out {
                    world.arena.drop_ref(*r);
                }
                world.arena.put_buf(out);
                if let Some(why) = fault {
                    latch_fault(ir, world, &why);
                }
                return None;
            }
            let Some(Value::Array { bounds, .. }) = Some(args[0]).and_then(|r| world.arena.get(r))
            else {
                unreachable!("the source was read as an array above");
            };
            let Some(bounds) = world.arena.copy(*bounds).ok() else {
                for r in &out {
                    world.arena.drop_ref(*r);
                }
                world.arena.put_buf(out);
                return None;
            };
            return alloc_owned(ir, world, Value::Array { bounds, elems: out });
        }
        ArrayFromBuffer => {
            // arrayFromBuffer buf: copy the live block (`block_len` samples)
            // into an immutable `Int`-indexed `Double` array with bounds
            // `(0, len - 1)`. The samples are read out first (a short buffer
            // borrow) so the per-element arena allocations happen afterwards.
            let si = buffer_page(ir, world, Some(args[0]));
            // The copy length is bounded by the SOURCE handle as well as the
            // block: a handle shorter than `block_len` would make the slice
            // ranges disagree and panic inside the slab. `block_len` alone was
            // the bound, which held only while every page was exactly `BUF`.
            let n = world.block_len.min(world.page_pool.len()).min(si.len());
            if n == 0 {
                return None;
            }
            let mut scratch = [T::ZERO; BUF];
            si.with_data(|s| scratch[..n].copy_from_slice(&s[..n]));
            let mut elems = match world.arena.take_buf(n) {
                Ok(b) => b,
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    return None;
                }
            };
            for sample in &scratch[..n] {
                // An array element is a LIFTED `Double` (`Sum(D#, [Double#])`).
                match alloc_double(ir, world, sample.to_f64()) {
                    Some(r) => elems.push(r),
                    None => {
                        for r in &elems {
                            world.arena.drop_ref(*r);
                        }
                        world.arena.put_buf(elems);
                        latch_exhaustion(ir, world, "value arena capacity");
                        return None;
                    }
                }
            }
            // `lo = 0`, `hi = len - 1` (an empty buffer yields `(0, -1)`, the
            // conventional empty range).
            let Some(bounds) = alloc_int_bounds(ir, world, 0, n as i64 - 1) else {
                for r in &elems {
                    world.arena.drop_ref(*r);
                }
                world.arena.put_buf(elems);
                return None;
            };
            return alloc_owned(ir, world, Value::Array { bounds, elems });
        }
        BufferFromArray => {
            // bufferFromArray arr: copy the array's samples into a program
            // buffer. The destination is the destination register's 1:1 buffer
            // (the whole-buffer value convention), so the result is a
            // `Value::Buffer` usable anywhere a signal buffer is.
            //
            // Buffers are allocated 1:1 with value registers
            // (`Ir::num_buffers == Ir::next_value_reg`) and `dst` arrives
            // ABSOLUTE (the caller already added `base`), so the destination
            // buffer index is `dst` itself. `buffer_page` must not be used
            // here: it would add `base` a second time.
            let elems = match Some(args[0]).and_then(|r| world.arena.get(r)) {
                Some(Value::Array { elems, .. }) => Some(elems),
                _ => None,
            };
            let Some(elems) = elems else {
                latch_fault(ir, world, "bufferFromArray: operand is not an array");
                return None;
            };
            let len = elems.len();
            if len > BUF {
                latch_fault(
                    ir,
                    world,
                    "bufferFromArray: array exceeds the buffer capacity",
                );
                return None;
            }
            let mut scratch = [T::ZERO; BUF];
            for (i, r) in elems.iter().enumerate() {
                // Each element is a LIFTED `Double` (`Sum(D#, [Double#])`), so
                // the sample is one projection down. Reading `Value::DoubleHash`
                // directly left the whole buffer ZERO — measured as
                // `[0.0, 0.0, 0.0]` for every `bufferFromArray` program once
                // `D#` became a constructor.
                if let Some(f) = un_double_hash(&world.arena, *r) {
                    scratch[i] = T::from_f64(f);
                }
            }
            let Some(di) = take_buffer_page(ir, world) else {
                return None;
            };
            let n = world.block_len.min(world.page_pool.len());
            di.with_data_mut(|b| {
                let copy = len.min(n);
                b[..copy].copy_from_slice(&scratch[..copy]);
                // Zero-pad a shorter array so the live block is deterministic.
                if copy < n {
                    b[copy..n].fill(T::ZERO);
                }
            });
            return alloc_owned(ir, world, Value::Buffer(di));
        }
        BufferCompare => {
            // Element-wise comparison of two blocks, IN PLACE.
            //
            // Both operands are read through their pages; nothing is copied. The
            // answer is the `Ordering` tag (0 LT, 1 EQ, 2 GT) — the shape
            // `compare` returns, so the language-side `Ord (FixedBuffer a)` can
            // be `bufferCompare x y` with no conversion.
            //
            // A CURRIED primitive is applied ONE argument per call, so a partial
            // application arrives with fewer than two. `buffer_page` is the ONE
            // accessor (it faults on a non-buffer rather than inventing a page),
            // and `first`/`get` keep a partial application from indexing past the
            // end — measured, `args[1]` panicked with "index out of bounds: the
            // len is 1" on `bufferCompare b1`.
            let (Some(&ar), Some(&br)) = (args.first(), args.get(1)) else {
                latch_fault(ir, world, "bufferCompare needs two operands");
                return None;
            };
            let xa = buffer_page(ir, world, Some(ar));
            let ya = buffer_page(ir, world, Some(br));
            // Read both blocks, then compare. `total_cmp` is a genuine total
            // order (`NaN` sorts greatest and `NaN ≡ NaN`), so the relation is
            // transitive and a buffer stays usable as a sorted-collection key —
            // the same reason the `DoubleHash` arm of `value_cmp` uses it.
            // The declaration's `1` (`EQ`) is the value used when `with_data`
            // never runs its closure; the dependency-order default is the same
            // answer. The closure ALWAYS leaves `tag` set on its own path, so it
            // must not re-assign the default first — that write was dead.
            let mut tag = 1u32; // EQ
            xa.with_data(|xs| {
                ya.with_data(|ys| {
                    for (x, y) in xs.iter().zip(ys.iter()) {
                        let c = x.to_f64().total_cmp(&y.to_f64());
                        if c != std::cmp::Ordering::Equal {
                            tag = if c == std::cmp::Ordering::Less { 0 } else { 2 };
                            return;
                        }
                    }
                    tag = match xs.len().cmp(&ys.len()) {
                        std::cmp::Ordering::Less => 0,
                        std::cmp::Ordering::Equal => 1,
                        std::cmp::Ordering::Greater => 2,
                    };
                });
            });
            // The `Ordering` VALUE: `data Ordering = LT | EQ | GT` is the tag.
            return alloc_owned(ir, world, Value::Sum(tag, Vec::new()));
        }
        BufferFromDouble => {
            // bufferFromDouble x: fill the WHOLE live block with the scalar.
            //
            // This is the explicit `Double → FixedBuffer Double` constructor.
            // The block constant `ValueBufferConst` already performs this (the
            // `Num (FixedBuffer e)` instance's `fromInteger` fills a block), so
            // the value side needs no new runtime behaviour — what was missing
            // was a NAME and a TYPE for it (OD-69). Like `BufferFromArray`, the
            // destination buffer index is `dst` itself: buffers are 1:1 with
            // value registers and `dst` arrives already offset by `base`.
            let v = match arithmetic_operand(ir, world, Some(args[0]), drops) {
                ArithmeticOperand::Double(f) => Some(T::from_f64(f)),
                ArithmeticOperand::Int(i) => Some(T::from_f64(i as f64)),
                ArithmeticOperand::Integer(ref i) => {
                    num_traits::ToPrimitive::to_f64(i).map(T::from_f64)
                }
                ArithmeticOperand::Bottom => {
                    return alloc_owned(ir, world, Value::Bottom);
                }
                // A non-numeric operand is a typing bug: the signature demands a
                // scalar, so never substitute a number.
                _ => None,
            };
            let Some(value) = v else {
                latch_fault(ir, world, "bufferFromDouble: operand is not a scalar");
                return None;
            };
            let Some(di) = take_buffer_page(ir, world) else {
                return None;
            };
            let n = world.block_len.min(world.page_pool.len());
            di.with_data_mut(|b| b[..n].fill(value));
            return alloc_owned(ir, world, Value::Buffer(di));
        }
        Gcd => {
            // `gcd :: Integral a => a -> a -> a`. The kernel body is `BigInt`
            // arithmetic; the BOUNDARY accepts an `Int` field too and gives the
            // result back on that track, so `gcd (12 :: Int) 18` is `Int` 6.
            let a = integral_operand(
                ir,
                world,
                Some(args[0]),
                "gcd: operand is not an Integral",
                drops,
            );
            let b = integral_operand(
                ir,
                world,
                Some(args[1]),
                "gcd: operand is not an Integral",
                drops,
            );
            return match (a, b) {
                (Ok((a, track)), Ok((b, _))) => {
                    let g = integer_gcd(&a, &b);
                    match track {
                        IntegralTrack::Int => {
                            alloc_owned(ir, world, Value::IntHash(g.to_i64().unwrap_or(0)))
                        }
                        IntegralTrack::Integer => alloc_integer(ir, world, g),
                    }
                }
                (Err(why), _) | (_, Err(why)) => {
                    latch_fault(ir, world, why);
                    None
                }
            };
        }
        RatioPercent => {
            // `(%) :: Integer -> Integer -> Ratio Integer` — Data.Ratio's smart
            // constructor, and the ONE normalisation site (`numerator` and
            // `denominator` are field projections, so a value built here is
            // already in lowest terms with `den > 0`).
            let n = integral_operand(
                ir,
                world,
                Some(args[0]),
                "Ratio: operand is not an Integral",
                drops,
            );
            let d = integral_operand(
                ir,
                world,
                Some(args[1]),
                "Ratio: operand is not an Integral",
                drops,
            );
            let field_track = match (&n, &d) {
                (Ok((_, IntegralTrack::Int)), _) | (_, Ok((_, IntegralTrack::Int))) => {
                    IntegralTrack::Int
                }
                _ => IntegralTrack::Integer,
            };
            let (n, d) = match (n, d) {
                (Ok((n, _)), Ok((d, _))) => match ratio_normalized(n, d) {
                    Ok(pair) => pair,
                    Err(why) => {
                        // A zero denominator is H2010's `Ratio has zero
                        // denominator`. The fault is latched here (cited, not
                        // routed through a source name) so a user `error`
                        // cannot answer this branch — the defect Task 3's fix
                        // closed for the arithmetic bottoms.
                        latch_fault(ir, world, why);
                        return None;
                    }
                },
                (Err(why), _) | (_, Err(why)) => {
                    latch_fault(ir, world, why);
                    return None;
                }
            };
            let mk = |ir: &Ir, world: &mut WorldState<T, BUF>, v: BigInt| match field_track {
                IntegralTrack::Int => {
                    alloc_owned(ir, world, Value::IntHash(v.to_i64().unwrap_or(0)))
                }
                IntegralTrack::Integer => alloc_integer(ir, world, v),
            };
            let Some(num_ref) = mk(ir, world, n) else {
                return None;
            };
            let Some(den_ref) = mk(ir, world, d) else {
                world.arena.drop_ref(num_ref);
                return None;
            };
            let mut fields = match world.arena.take_buf(2) {
                Ok(b) => b,
                Err(_) => {
                    latch_exhaustion(ir, world, "value buffer pool");
                    world.arena.drop_ref(num_ref);
                    world.arena.drop_ref(den_ref);
                    return None;
                }
            };
            fields.push(num_ref);
            fields.push(den_ref);
            // `data Ratio a = a :% a` — ONE constructor, so its tag is 0. A
            // `Ratio` is an ordinary declared `data` value like any other
            // (`ValueConstructSum`), not a record: the record shape was a
            // second representation of the same thing.
            return alloc_owned(ir, world, Value::Sum(0, fields));
        }
    }
}

/// Bind `args` as a callable call's argument registers and run the fragment,
/// returning the copied result ref (or `None` on any unbound/errored step).
///
/// The arg refs are placed in the pre-allocated call-scratch slots as raw
/// borrows — `run_call` copies each (RC++) into the same slots before running
/// and drains them on return, so the source containers keep their own ownership
/// and the borrow never leaks. `result_reg` is a program-level register (below
/// the scratch watermark), so the drained range cannot reclaim it; its previous
/// occupant is dropped first, because `run_call` overwrites `dst` without
/// releasing the old ref.
fn call_closure_args<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    closure: ArenaRef,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    // NO REGISTER participates in this walk. A callee is an `ArenaRef` and the
    // result of one application is another `ArenaRef`, so a curried chain is
    // carried entirely in arena values. The previous signature took a
    // `closure_reg` and a `result_reg` and parked each intermediate result in a
    // register only to read it back on the next iteration — a register whose
    // value the caller already held.
    let mut callee = closure;
    let mut start = 0usize;
    loop {
        let (env_ref, fragment_id) = match world.arena.get(callee) {
            Some(Value::Callable {
                fragment,
                env,
                cell: None,
                ..
            }) => (*env, *fragment),
            _ => return None,
        };
        let frag = ir.fragments.get(fragment_id as usize).cloned()?;
        let Some(&arg) = args.get(start) else {
            return None;
        };
        let out = run_call(ir, world, &frag, env_ref, Some(arg), None, drops);
        start += 1;
        if start >= args.len() {
            return out;
        }
        callee = out?;
    }
}

/// Thin wrapper over [`call_closure_args`] for a one-argument closure.
fn call_closure_single<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    closure: ArenaRef,
    elem: ArenaRef,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    call_closure_args(ir, world, closure, std::slice::from_ref(&elem), drops)
}

/// A fragment call's ONE value argument, or `None` for a niladic call.
///
/// There used to be an `ArgsSource` enum with a `Registers { regs, base }`
/// variant, and it was redundant twice over:
///
///   * its `regs` slice always held exactly ONE index (`apply_callable` takes
///     `.min(1)`, and `emit_call` splits every multi-argument source form into
///     a chain), so the slice was a one-element vector;
///   * it addressed the SAME `value_regs[base]` slot that the direct
///     `ArenaRef` variant writes, so the two variants were one binding seen
///     through two accessors.
///
/// The three things a call binds are distinct and none of them overlaps:
/// the ARGUMENT lands in the fragment's leading value register (`Some(ref)`),
/// the CAPTURES live in `frag_cells` (`ValueReadCell`), and a NILADIC call
/// binds no parameter at all (`None`).
type ArgsSource = Option<crate::arena::ArenaRef>;

/// What an [`apply_callable`] callee resolves to after forcing.
enum CallableKind {
    /// A primitive closure with its captured argument record.
    Effect(crate::arena::PrimOp, crate::arena::ArenaRef),
    /// An ordinary function closure: fragment id + captured env record.
    Func(u32, crate::arena::ArenaRef),
}

/// Apply a first-class callable to ONE argument and return the result as a
/// fresh owner.
///
/// Two callable kinds are handled uniformly:
/// - [`Value::Callable`]: dispatch to its fragment, binding the argument as the
///   fragment's single value parameter (the ordinary curried-call path).
/// - [`Value::BuiltinCallable`]: run the primitive effect it names, applied to
///   the argument (the STState token threading an ST region).
///
/// The argument ref is only BORROWED: the fragment call copies it into its
/// frame, and the effect handler copies whatever it stores. The caller keeps
/// its own ownership.
/// What a niladic application's forced callee turned out to be.
///
/// Extracted before the call so the arena borrow ends: the callee ref is read
/// out here, and the branch that follows takes `world` mutably.
enum NilKind {
    /// A primitive: runs when applied, taking no token argument here.
    Effect(crate::arena::PrimOp, crate::arena::ArenaRef),
    /// A compiled body, run with no parameter bound.
    Func(u32, crate::arena::ArenaRef),
    /// Not a callable (an unbound or faulted slot).
    Missing,
}

/// How many fields a callable's argument record holds.
fn fields_len_of<T: Transcendental, const BUF: usize>(
    world: &WorldState<T, BUF>,
    env: ArenaRef,
) -> usize {
    match world.arena.get(env) {
        Some(Value::Sum(_, fs)) => fs.len(),
        _ => 0,
    }
}

fn apply_callable<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    callee: crate::arena::ArenaRef,
    arg: crate::arena::ArenaRef,
    drops: &mut Vec<crate::arena::ArenaRef>,
) -> Option<crate::arena::ArenaRef> {
    // A complete-mode `let` may hold the callee as a lazy thunk: force to WHNF
    // first (a no-op for an eager closure/effect).
    let head = force(ir, world, callee, drops);
    let kind = match world.arena.get(head) {
        Some(Value::BuiltinCallable { op, env, .. }) => CallableKind::Effect(*op, *env),
        Some(Value::Callable {
            fragment,
            env,
            arg: None,
            cell: None,
        }) => CallableKind::Func(*fragment, *env),
        _ => return None,
    };
    match kind {
        CallableKind::Effect(crate::arena::PrimOp::Value(op), env) => {
            // A CURRIED VALUE OPERATION. Each application appends ONE argument
            // to the callable's env; the application that completes the
            // operation runs it and returns its value.
            //
            // The record is rebuilt rather than mutated: a partially applied
            // operation can be shared (`let f = fold g 0.0`), so one caller's
            // argument must not appear in another's.
            let mut fields: Vec<ArenaRef> = match world.arena.get(env) {
                Some(Value::Sum(_, fs)) => {
                    let fs = fs.clone();
                    for f in &fs {
                        let _ = world.arena.copy(*f);
                    }
                    fs
                }
                _ => return None,
            };
            fields.push(match world.arena.copy(arg) {
                Ok(c) => c,
                Err(_) => {
                    for f in &fields {
                        world.arena.drop_ref(*f);
                    }
                    return None;
                }
            });
            let grown = alloc_owned(ir, world, Value::Sum(0, fields));
            let Some(grown) = grown else { return None };
            if fields_len_of(world, grown) < op.arity() {
                // Not enough arguments yet: hand back a callable carrying them.
                return alloc_owned(
                    ir,
                    world,
                    Value::BuiltinCallable {
                        op: crate::arena::PrimOp::Value(op),
                        env: grown,
                        cell: None,
                    },
                );
            }
            // COMPLETE: run it. The env is the operation's temporary argument
            // record, so it is released whatever the operation returns.
            let out = exec_value_call_builtin(ir, world, op, grown, drops);
            world.arena.drop_ref(grown);
            out
        }
        CallableKind::Effect(crate::arena::PrimOp::Effect(e), env) => {
            exec_effect(ir, world, e, env, Some(arg), drops)
        }
        CallableKind::Func(fragment, env) => {
            let frag = ir.fragments.get(fragment as usize).cloned()?;
            // NO scratch slot: `run_call` binds the argument by VALUE into the
            // fragment's leading register, so parking it in a scratch register
            // only spent a slot from the call-scratch tail — measured: a
            // one-argument `show (1 :: Int)` exhausted `max_call_regs` with the
            // park and fits without it.
            run_call(ir, world, &frag, env, Some(arg), None, drops)
        }
    }
}

/// Force a call result to WHNF and return it as a fresh OWNER.
///
/// The applied result of a complete-mode computation may be a suspended call
/// (`Value::Callable` with a memo cell). Comparing the forced ref against the
/// input tells whether the caller's own reference is already the WHNF value
/// (then it stays the owner) or a borrowed memoized value (then it is copied).
fn force_owned<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: crate::arena::ArenaRef,
    drops: &mut Vec<crate::arena::ArenaRef>,
) -> Option<crate::arena::ArenaRef> {
    let head = force(ir, world, r, drops);
    if head == r {
        Some(r)
    } else {
        let owned = copy_owned(ir, world, head);
        world.arena.drop_ref(r);
        owned
    }
}

/// The value ref stored in an `STRef` cell (a short borrow, no recount).
///
/// `Some(None)` is an unset slot (an uninitialized cell reads as unit,
/// defensively); `None` latches a wrong-kind fault — a handle pointing at an
/// `STArray` cell, which typed code cannot produce.
fn st_ref_cell_value<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    h: usize,
) -> Option<Option<ArenaRef>> {
    match world.st_cells.get(h).and_then(|slot| slot.as_ref()) {
        Some(StCell::Ref(r)) => Some(Some(*r)),
        Some(StCell::Array { .. }) => {
            latch_fault(ir, world, "STRef operation on an STArray handle");
            None
        }
        None => Some(None),
    }
}

/// Store `stored` in an `STRef` cell, releasing the previous value's claim.
///
/// A handle that does not name a live `STRef` cell — a wrong-kind `STArray`
/// handle, or a released cell — latches its own fault and drops `stored`, so the
/// refcount stays balanced and the store is never a SILENT no-op. Typed code
/// cannot produce either handle.
fn st_ref_cell_store<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    h: usize,
    stored: ArenaRef,
) {
    // Classify BEFORE mutating: `latch_fault` borrows the whole program, so the
    // cell cannot stay borrowed across it.
    match world.st_cells.get(h).and_then(|slot| slot.as_ref()) {
        Some(StCell::Ref(_)) => {}
        Some(StCell::Array { .. }) => {
            latch_fault(ir, world, "STRef operation on an STArray handle");
            world.arena.drop_ref(stored);
            return;
        }
        None => {
            latch_fault(ir, world, "STRef store on a released cell");
            world.arena.drop_ref(stored);
            return;
        }
    }
    match world.st_cells.get_mut(h) {
        // The classification above guarantees this arm.
        Some(Some(StCell::Ref(slot))) => {
            let old = std::mem::replace(slot, stored);
            world.arena.drop_ref(old);
        }
        _ => world.arena.drop_ref(stored),
    }
}

/// The flat element count of an `STArray` cell, or `None` after latching a
/// wrong-kind/released-cell fault (typed code cannot reach either).
fn st_array_len<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    h: usize,
) -> Option<usize> {
    match world.st_cells.get(h).and_then(|slot| slot.as_ref()) {
        Some(StCell::Array { elems, .. }) => Some(elems.len()),
        Some(StCell::Ref(_)) => {
            latch_fault(ir, world, "STArray operation on an STRef handle");
            None
        }
        None => {
            latch_fault(ir, world, "STArray operation on a released cell");
            None
        }
    }
}

/// The stored bounds ref of an `STArray` cell (`None` latches a fault).
fn st_array_bounds<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    h: usize,
) -> Option<ArenaRef> {
    match world.st_cells.get(h).and_then(|slot| slot.as_ref()) {
        Some(StCell::Array { bounds, .. }) => Some(*bounds),
        Some(StCell::Ref(_)) => {
            latch_fault(ir, world, "STArray operation on an STRef handle");
            None
        }
        None => {
            latch_fault(ir, world, "STArray operation on a released cell");
            None
        }
    }
}

/// The element ref at `pos` of an `STArray` cell (a borrow, no recount).
///
/// Both failure causes are named explicitly: a wrong-kind `STRef` handle must not
/// be reported as a released cell (the callers' `st_array_len` guard happens to
/// run first, but the message must not depend on that ordering).
fn st_array_elem<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    h: usize,
    pos: usize,
) -> Option<ArenaRef> {
    match world.st_cells.get(h).and_then(|slot| slot.as_ref()) {
        Some(StCell::Array { elems, .. }) => elems.get(pos).copied(),
        Some(StCell::Ref(_)) => {
            latch_fault(ir, world, "STArray operation on an STRef handle");
            None
        }
        None => {
            latch_fault(ir, world, "STArray element read on a released cell");
            None
        }
    }
}

/// Store `stored` at `pos` of an `STArray` cell, releasing the previous
/// element's claim.
///
/// A handle/position that does not name a live element latches its own fault and
/// drops `stored`, so the refcount stays balanced and the store is never a
/// SILENT no-op (unreachable through typed code).
fn st_array_elem_store<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    h: usize,
    pos: usize,
    stored: ArenaRef,
) {
    // Classify BEFORE mutating: `latch_fault` borrows the whole program.
    match world.st_cells.get(h).and_then(|slot| slot.as_ref()) {
        Some(StCell::Array { elems, .. }) if pos < elems.len() => {}
        Some(StCell::Array { .. }) => {
            latch_fault(ir, world, "STArray element store: offset out of range");
            world.arena.drop_ref(stored);
            return;
        }
        Some(StCell::Ref(_)) => {
            latch_fault(ir, world, "STArray operation on an STRef handle");
            world.arena.drop_ref(stored);
            return;
        }
        None => {
            latch_fault(ir, world, "STArray element store on a released cell");
            world.arena.drop_ref(stored);
            return;
        }
    }
    match world.st_cells.get_mut(h) {
        // The classification above guarantees this arm.
        Some(Some(StCell::Array { elems, .. })) if pos < elems.len() => {
            let old = std::mem::replace(&mut elems[pos], stored);
            world.arena.drop_ref(old);
        }
        _ => world.arena.drop_ref(stored),
    }
}

/// Snapshot an `STArray` cell's element refs into a pooled buffer.
///
/// No recount: the cell keeps its own claims, and the caller `copy`s exactly
/// the ones its result claims.
fn st_array_elems_of<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    h: usize,
) -> Option<Vec<ArenaRef>> {
    let len = match world.st_cells.get(h).and_then(|slot| slot.as_ref()) {
        Some(StCell::Array { elems, .. }) => elems.len(),
        Some(StCell::Ref(_)) => {
            latch_fault(ir, world, "STArray operation on an STRef handle");
            return None;
        }
        None => {
            latch_fault(ir, world, "getElems on a released STArray cell");
            return None;
        }
    };
    let mut out = match world.arena.take_buf(len) {
        Ok(b) => b,
        Err(_) => {
            latch_exhaustion(ir, world, "value buffer pool");
            return None;
        }
    };
    if let Some(StCell::Array { elems, .. }) = world.st_cells.get(h).and_then(|slot| slot.as_ref())
    {
        out.extend_from_slice(elems);
    }
    Some(out)
}

/// Release one ST cell's arena claims (region exit, or a wrong-kind overwrite).
///
/// The element payload buffer returns to the pool, keeping the take/put pairs
/// balanced across ticks.
fn release_st_cell<T: Transcendental, const BUF: usize>(
    _ir: &Ir,
    world: &mut WorldState<T, BUF>,
    cell: StCell,
) {
    match cell {
        StCell::Ref(r) => world.arena.drop_ref(r),
        StCell::Array { bounds, elems } => {
            world.arena.drop_ref(bounds);
            for e in &elems {
                world.arena.drop_ref(*e);
            }
            world.arena.put_buf(elems);
        }
    }
}

/// Force `r` and read its numeric payload as an integer.
///
/// The static type is `Int`, but the runtime payload of a NEGATED literal
/// (`-1`) is a `Double`: value-track arithmetic (negation included) is
/// Double-only, so an `Int`-typed slot can hold either kind. An accepted `Double`
/// must be INTEGRAL (`fract() == 0.0`) — truncating `1.5` to `1` would silently
/// address the wrong element. A non-numeric or fractional operand yields `None`;
/// the caller latches the operation-specific fault.
/// Read a SCALAR sample out of an `ArenaRef`.
///
/// The effect family receives ARENA refs (`exec_effect`'s convention), so the
/// register-indexed `double_operand` cannot be used there: a lifted `Double` is
/// `Sum(D#, [Double#])` and its payload is one projection down.
fn sample_of_ref<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
    drops: &mut Vec<ArenaRef>,
) -> Option<f64> {
    let r = force(ir, world, r, drops);
    match world.arena.get(r) {
        Some(Value::DoubleHash(f)) => Some(*f),
        Some(Value::IntHash(i)) => Some(*i as f64),
        Some(Value::Sum(..)) => un_double_hash(&world.arena, r),
        _ => None,
    }
}

fn forced_i64<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: ArenaRef,
    drops: &mut Vec<ArenaRef>,
) -> Option<i64> {
    let r = force(ir, world, r, drops);
    match world.arena.get(r) {
        Some(Value::IntHash(i)) => Some(*i),
        // An `Integer` index is what `default (Integer, Double)` produces for an
        // unconstrained bounds/index literal; an offset that fits an `i64` is the
        // same offset on either integral track.
        Some(Value::Sum(..)) => integer_of(&world.arena, r).and_then(|i| i64::try_from(i).ok()),
        // A `Double` is NOT an integer. Measured on GHC 9.10.3, this is
        // impossible for a well-typed program: `Ix.index :: (a, a) -> a -> Int`
        // and `Ix.rangeSize :: (a, a) -> Int` return `Int`, so an offset is
        // never a `Double`. Reaching here is a LOWERING DEFECT (the `index`
        // method's result lost its declared type), and the reader says "no
        // value" rather than truncating: a fractional offset that silently
        // rounds would address a neighbouring cell.
        _ => None,
    }
}

/// Execute one primitive effect against the threading `state` token and return
/// `Tuple2 token result` as a fresh owner.
///
/// `env` is the effect closure's captured argument record (in application
/// order); `state` is the current token (`Value::Opaque`): the region id for the
/// `STRef`/`STArray` operations, the realized `World` token for the io-streams
/// operations. The returned `Tuple2` holds a FRESH token and the operation's
/// result:
/// - `NewStRef` → the new cell handle,
/// - `ReadStRef` → the cell's value,
/// - `WriteStRef`/`ModifyStRef` → `Void`,
/// - `NewArrayFlat` → the new array cell handle,
/// - `ReadArrayFlat` → the element at the flat offset,
/// - `WriteArrayFlat`/`ModifyArrayFlat` → `Void`,
/// - `GetArrayBounds` → the cell's `Tuple2 i i` bounds,
/// - `GetArrayElems` → the cell's current elements as a `List e`,
/// - `StreamFromList` → the stream handle,
/// - `StreamToList` → the drained `List`,
/// - `StreamWrite` → `Void`.
fn exec_effect<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    op: crate::ir::ValueEffectOp,
    env: crate::arena::ArenaRef,
    // The region token. `World`/`STState` is the ARENA ITSELF — GHC measures
    // `State# RealWorld :: ZeroBitType`, zero bits, and nothing at the value
    // level accepts one — so there is no node to read. The region id is the
    // field, and `None` simply means "no boxed token was passed".
    state: Option<crate::arena::ArenaRef>,
    drops: &mut Vec<crate::arena::ArenaRef>,
) -> Option<crate::arena::ArenaRef> {
    // An ST region may still hand over an explicit opque handle; an IO action
    // passes none. Either way the REGION id is what the effects use.
    let token = match state.map(|s| world.arena.get(s)) {
        Some(Some(Value::Opaque(id))) => *id,
        _ => world.region_ids.last().copied().unwrap_or(WORLD_TOKEN),
    };
    // The token IS the region id (no stack-depth arithmetic).
    let region_id = token;
    // The captured operands, borrowed from the env record.
    let args: Vec<crate::arena::ArenaRef> = match world.arena.get(env) {
        Some(Value::Sum(0, fields)) => fields.clone(),
        _ => Vec::new(),
    };
    // The cell handle is the first captured operand of the ref operations. A
    // `do`-bound `r <- newSTRef …` is bound lazily, so the captured operand may
    // still be an unforced thunk: force it to WHNF before reading its payload.
    let handle =
        |ir: &Ir, world: &mut WorldState<T, BUF>, drops: &mut Vec<ArenaRef>| -> Option<usize> {
            let r = force(ir, world, *args.first()?, drops);
            match world.arena.get(r) {
                Some(Value::Opaque(h)) => Some(*h as usize),
                _ => None,
            }
        };
    let result: Option<crate::arena::ArenaRef> = match op {
        // `retry`: raise the signal. The block walker checks it right after the
        // instruction, so nothing after this point in the block runs — the
        // interpreter's equivalent of GHC's `retry#` never returning.
        crate::ir::ValueEffectOp::Retry => {
            world.retry_pending = true;
            alloc_owned(ir, world, Value::Retry)
        }
        crate::ir::ValueEffectOp::Atomically => {
            let st = *args.first()?;
            exec_atomically(ir, world, st, drops)
        }
        // `newTVar v`: allocate in the SHARED store and hand back a handle.
        crate::ir::ValueEffectOp::NewTVar => {
            let init_ref = *args.first()?;
            let store = world.stm_store();
            let init = shared_of(ir, world, init_ref, drops)?;
            let id = store.new_var(Some(init));
            alloc_owned(ir, world, Value::Opaque(id))
        }
        // `readTVar t`: project the stored value into THIS arena and record the
        // version that was seen, for later validation.
        crate::ir::ValueEffectOp::ReadTVar => {
            let t = handle(ir, world, drops)? as u32;
            // ALWAYS record the read, pending write or not: the version is what
            // validation compares, and skipping it would let a transaction
            // commit over a concurrent change.
            let pending: Option<crate::shared_value::SharedValue> = world
                .tx
                .as_ref()
                .and_then(|tx| tx.pending(t))
                .map(|a| (**a).clone());
            let store = world.stm_store();
            let tv = store.get(t)?;
            let (val, ver) = tv.read();
            if let Some(tx) = world.tx.as_mut() {
                tx.note_read(t, ver);
            }
            // A transaction sees its OWN pending write before the store: GHC's
            // `writeTVar t 42 >> readTVar t` is 42, not the pre-write value.
            let shared = pending.or_else(|| val.map(|a| (*a).clone()));
            let Some(shared) = shared else {
                return alloc_unit(ir, world);
            };
            rebuild_shared(ir, world, &shared)
        }
        // `writeTVar t v`: LOG the write. Nothing reaches the store until the
        // transaction commits, so `retry` discards it for free.
        crate::ir::ValueEffectOp::WriteTVar => {
            let t = handle(ir, world, drops)? as u32;
            let v = *args.get(1)?;
            let shared = shared_of(ir, world, v, drops)?;
            match world.tx.as_mut() {
                Some(tx) => tx.write(t, std::sync::Arc::new(shared)),
                // A write outside a transaction is a typing error (`writeTVar`
                // is `STM`-only); fail loudly rather than silently dropping it.
                None => latch_fault(ir, world, "`writeTVar` outside a transaction"),
            }
            alloc_unit(ir, world)
        }
        // `orElse a b`: run `a`; if it raised `retry`, run `b` instead.
        // `forkIO action`: take our OWN claim on the action and queue it. The
        // claim is what lets the fork outlive the region that made it — region
        // exit releases the region's claim, not ours.
        crate::ir::ValueEffectOp::ForkIO => {
            let action = *args.first()?;
            let action = force(ir, world, action, drops);
            let owned = copy_owned(ir, world, action)?;
            world.forked.push(owned);
            alloc_unit(ir, world)
        }
        // `orElse a b`: an STM-level choice. Run `a`'s transaction body; if it
        // reached `retry`, run `b`'s instead — in the SAME attempt, keeping the
        // writes `b` makes and discarding `a`'s.
        //
        // Both operands are `STM` values (`{ unSTM: state -> Tuple2 state a }`),
        // so each is applied to the very token this effect received: they are
        // alternatives at the same point of the transaction, not nested actions.
        crate::ir::ValueEffectOp::OrElse => {
            let a = *args.first()?;
            let b = *args.get(1)?;
            let mark = world.tx.as_ref().map(|t| t.write_mark()).unwrap_or(0);
            let first = run_stm_value(ir, world, a, state, drops);
            if !world.retry_pending {
                // A branch yields a VALUE; the shared tail wraps it in the
                // `Tuple2 next_state value` every STM effect produces. Returning
                // the branch's pair here would double-wrap it.
                first
            } else {
                // `a` retried: its WRITES are discarded (as `retry` requires),
                // but its READS are kept, so the commit still validates the
                // variables this branch was waiting on. `b` runs from the same
                // committed state.
                world.retry_pending = false;
                if let Some(tx) = world.tx.as_mut() {
                    tx.truncate_writes(mark);
                }
                run_stm_value(ir, world, b, state, drops)
            }
        }
        crate::ir::ValueEffectOp::NewStRef => {
            let init = *args.first()?;
            // The cell owns its own ref; the operand's owner keeps its.
            let stored = copy_owned(ir, world, init)?;
            let id = world.st_cells.len() as u32;
            world.st_cells.push(Some(StCell::Ref(stored)));
            let region = world.region_mut(region_id)?;
            region.cells.push(id);
            alloc_owned(ir, world, Value::Opaque(id))
        }
        crate::ir::ValueEffectOp::ReadStRef => {
            let h = handle(ir, world, drops)?;
            match st_ref_cell_value(ir, world, h)? {
                Some(v) => copy_owned(ir, world, v),
                // The CELL sentinel: a cell that holds no value, which typing
                // makes unreachable. It is NOT the unit value — `()` is the
                // declared constructor `Sum(0, [])`, and a cell holding nothing
                // is a different fact from a cell holding `()`.
                None => alloc_owned(ir, world, Value::Void),
            }
        }
        crate::ir::ValueEffectOp::WriteStRef => {
            let h = handle(ir, world, drops)?;
            let src = *args.get(1)?;
            let stored = copy_owned(ir, world, src)?;
            st_ref_cell_store(ir, world, h, stored);
            alloc_unit(ir, world)
        }
        crate::ir::ValueEffectOp::ModifyStRef => {
            let h = handle(ir, world, drops)?;
            let f = *args.get(1)?;
            let old = st_ref_cell_value(ir, world, h).flatten()?;
            // The stored value may be an unforced thunk: the modifier function
            // receives its WHNF form.
            let old = force(ir, world, old, drops);
            // Apply the function to a copy of the current value (the cell keeps
            // its own ref while the call runs).
            let arg = copy_owned(ir, world, old)?;
            let new_value = apply_callable(ir, world, f, arg, drops);
            world.arena.drop_ref(arg);
            let new_value = new_value?;
            let stored = copy_owned(ir, world, new_value);
            world.arena.drop_ref(new_value);
            let stored = stored?;
            st_ref_cell_store(ir, world, h, stored);
            alloc_unit(ir, world)
        }
        // ---- mutable-array (STArray) effects ----
        //
        // Both a flat SIZE and a flat OFFSET are computed by the LANGUAGE (the
        // `Ix` class lands in a later task), so the interpreter trusts a numeric
        // operand only after bounding it: a size is checked against the arena's
        // free slots, an offset against the cell's element count. Every failure
        // is a distinct, latched fault — never a panic and never an OOB index.
        crate::ir::ValueEffectOp::NewArrayFlat => {
            let bounds_src = *args.first()?;
            let Some(size) = forced_i64(ir, world, *args.get(1)?, drops) else {
                latch_fault(
                    ir,
                    world,
                    "newArrayFlat: flat size is not an integral number",
                );
                return None;
            };
            let init = *args.get(2)?;
            if size < 0 {
                latch_fault(ir, world, "newArrayFlat: negative flat size");
                return None;
            }
            let n = size as usize;
            // The flat size is not known at build time, so it is not part of the
            // pre-allocated arena budget: bound it by the FREE slots up front so
            // an absurd computed size is a clean fault instead of a long futile
            // allocation loop.
            let free_slots = world.arena.capacity().saturating_sub(world.arena.live());
            if n > free_slots {
                latch_fault(
                    ir,
                    world,
                    "newArrayFlat: flat size exceeds the value arena capacity",
                );
                return None;
            }
            let bounds = copy_owned(ir, world, bounds_src)?;
            let mut elems = match world.arena.take_buf(n) {
                Ok(b) => b,
                Err(_) => {
                    world.arena.drop_ref(bounds);
                    latch_exhaustion(ir, world, "value buffer pool");
                    return None;
                }
            };
            for _ in 0..n {
                match copy_owned(ir, world, init) {
                    Some(c) => elems.push(c),
                    None => {
                        world.arena.drop_ref(bounds);
                        for e in &elems {
                            world.arena.drop_ref(*e);
                        }
                        world.arena.put_buf(elems);
                        return None;
                    }
                }
            }
            let id = world.st_cells.len() as u32;
            world.st_cells.push(Some(StCell::Array { bounds, elems }));
            let region = world.region_mut(region_id)?;
            region.cells.push(id);
            alloc_owned(ir, world, Value::Opaque(id))
        }
        crate::ir::ValueEffectOp::NewArrayFromListFlat => {
            // newArrayFromListFlat bounds rangeSize xs: allocate a cell seeded
            // from a list — the lenient `newListArray`, GHC-faithful. A list
            // SHORTER than `rangeSize` pads the tail with the ONE shared lazy
            // hole (the same fault-on-force object as `array`'s unlisted
            // positions); a LONGER list is silently truncated. The element
            // buffer holds BORROWED refs (no RC change) and the claim loop
            // below claims every slot exactly once, so padding pushes the RAW
            // hole ref and the builder's own claim (`rc 1` from `alloc_owned`)
            // is released only AFTER that loop — never before, when a freed
            // hole slot would make the loop's `copy` a dangling ref. The
            // operands arrive as ARENA refs (this is an effect, not a
            // register-indexed value builtin), so the element list is read
            // through its ref — the same convention as `ReadArrayFlat`.
            let bounds_src = *args.first()?;
            let Some(mut elems) = pooled_elems_of_ref(ir, world, *args.get(2)?) else {
                latch_fault(ir, world, "newListArray: expected a list of elements");
                return None;
            };
            let expected = match forced_i64(ir, world, *args.get(1)?, drops) {
                // A negative computed rangeSize means an empty domain (prelude
                // `Ix` returns 0 for inverted bounds; user instances could
                // return less — clamp defensively, mirroring GHC's
                // `safeRangeSize`).
                Some(n) => n.max(0),
                None => {
                    world.arena.put_buf(elems);
                    latch_fault(
                        ir,
                        world,
                        "newListArray: rangeSize is not an integral number",
                    );
                    return None;
                }
            };
            let mut pad_hole: Option<ArenaRef> = None;
            if elems.len() as i64 > expected {
                // Extras are silently dropped. They were BORROWED refs (owned by
                // the source list), so a plain truncate suffices — no per-ref
                // drop, no RC bookkeeping.
                elems.truncate(expected as usize);
            } else if (elems.len() as i64) < expected {
                // Ensure the buffer can hold the padded length WITHOUT
                // reallocating on the eval path: re-take a pooled buffer sized
                // for `expected`, copy the borrowed refs across (no RC), return
                // the old buffer.
                if elems.capacity() < expected as usize {
                    match world.arena.take_buf(expected as usize) {
                        Ok(mut bigger) => {
                            bigger.extend_from_slice(&elems);
                            world.arena.put_buf(elems);
                            elems = bigger;
                        }
                        Err(_) => {
                            world.arena.put_buf(elems);
                            latch_exhaustion(ir, world, "value buffer pool");
                            return None;
                        }
                    }
                }
                // Build the ONE shared hole exactly like `ArrayFromAssocs`: a
                // callable over the synthetic hole fragment with an empty env
                // and a memo cell (see that arm for the construction shape).
                let Some(frag) = ir.array_hole_frag else {
                    world.arena.put_buf(elems);
                    latch_fault(ir, world, "newListArray: no hole fragment");
                    return None;
                };
                let Some(cell) = alloc_owned(ir, world, Value::ThunkCell(ThunkState::Unforced))
                else {
                    world.arena.put_buf(elems);
                    return None;
                };
                let Some(env) = alloc_owned(ir, world, Value::Sum(0, vec![])) else {
                    world.arena.drop_ref(cell);
                    world.arena.put_buf(elems);
                    return None;
                };
                let Some(hole) = alloc_owned(
                    ir,
                    world,
                    Value::Callable {
                        fragment: frag,
                        env,
                        arg: None,
                        cell: Some(cell),
                    },
                ) else {
                    world.arena.drop_ref(env);
                    world.arena.drop_ref(cell);
                    world.arena.put_buf(elems);
                    return None;
                };
                // Push the RAW hole ref (NO `copy`): the claim loop below gives
                // each padded slot exactly one claim; the builder's own claim
                // keeps the target alive until the loop has run.
                while elems.len() < expected as usize {
                    elems.push(hole);
                }
                pad_hole = Some(hole);
            }
            let bounds = match copy_owned(ir, world, bounds_src) {
                Some(b) => b,
                None => {
                    world.arena.put_buf(elems);
                    if let Some(hole) = pad_hole {
                        world.arena.drop_ref(hole);
                    }
                    return None;
                }
            };
            // The cell owns its elements independently of the source list.
            for e in &elems {
                _ = world.arena.copy(*e);
            }
            if let Some(hole) = pad_hole {
                // Release the builder's claim AFTER the claim loop: the slot now
                // has one claim per padded copy, which the cell's drop balances.
                world.arena.drop_ref(hole);
            }
            let id = world.st_cells.len() as u32;
            world.st_cells.push(Some(StCell::Array { bounds, elems }));
            let region = world.region_mut(region_id)?;
            region.cells.push(id);
            alloc_owned(ir, world, Value::Opaque(id))
        }
        crate::ir::ValueEffectOp::ReadArrayFlat => {
            let h = handle(ir, world, drops)?;
            let Some(offset) = forced_i64(ir, world, *args.get(1)?, drops) else {
                latch_fault(
                    ir,
                    world,
                    "readArrayFlat: flat offset is not an integral number",
                );
                return None;
            };
            let len = st_array_len(ir, world, h)?;
            let Some(pos) = flat_index_in_range(offset, len) else {
                latch_fault(
                    ir,
                    world,
                    &format!("readArrayFlat: index {offset} out of range"),
                );
                return None;
            };
            let elem = st_array_elem(ir, world, h, pos)?;
            copy_owned(ir, world, elem)
        }
        crate::ir::ValueEffectOp::WriteArrayFlat => {
            let h = handle(ir, world, drops)?;
            let Some(offset) = forced_i64(ir, world, *args.get(1)?, drops) else {
                latch_fault(
                    ir,
                    world,
                    "writeArrayFlat: flat offset is not an integral number",
                );
                return None;
            };
            let src = *args.get(2)?;
            let len = st_array_len(ir, world, h)?;
            let Some(pos) = flat_index_in_range(offset, len) else {
                latch_fault(
                    ir,
                    world,
                    &format!("writeArrayFlat: index {offset} out of range"),
                );
                return None;
            };
            // The cell owns its own ref; the operand's owner keeps its.
            let stored = copy_owned(ir, world, src)?;
            st_array_elem_store(ir, world, h, pos, stored);
            alloc_unit(ir, world)
        }
        crate::ir::ValueEffectOp::ModifyArrayFlat => {
            let h = handle(ir, world, drops)?;
            let Some(offset) = forced_i64(ir, world, *args.get(1)?, drops) else {
                latch_fault(
                    ir,
                    world,
                    "modifyArrayFlat: flat offset is not an integral number",
                );
                return None;
            };
            let f = *args.get(2)?;
            let len = st_array_len(ir, world, h)?;
            let Some(pos) = flat_index_in_range(offset, len) else {
                latch_fault(
                    ir,
                    world,
                    &format!("modifyArrayFlat: index {offset} out of range"),
                );
                return None;
            };
            // The stored element may be an unforced thunk: the modifier function
            // receives its WHNF form.
            let elem = st_array_elem(ir, world, h, pos)?;
            let old = force(ir, world, elem, drops);
            // Apply to a copy: the cell keeps its own claim while the call runs.
            let arg = copy_owned(ir, world, old)?;
            let new_value = apply_callable(ir, world, f, arg, drops);
            world.arena.drop_ref(arg);
            let new_value = new_value?;
            let stored = copy_owned(ir, world, new_value);
            world.arena.drop_ref(new_value);
            let stored = stored?;
            st_array_elem_store(ir, world, h, pos, stored);
            alloc_unit(ir, world)
        }
        crate::ir::ValueEffectOp::GetArrayBounds => {
            let h = handle(ir, world, drops)?;
            let bounds = st_array_bounds(ir, world, h)?;
            copy_owned(ir, world, bounds)
        }
        crate::ir::ValueEffectOp::GetArrayElems => {
            let h = handle(ir, world, drops)?;
            let elems = st_array_elems_of(ir, world, h)?;
            // Recount every element: the new list owns them independently of the
            // cell (the cell keeps its own claims). `copy` shares the same ref
            // with a fresh claim.
            for e in &elems {
                _ = world.arena.copy(*e);
            }
            alloc_cons_chain(ir, world, elems)
        }
        // ---- STBuffer: a mutable BLOCK living in an ST region ----
        //
        // The value is a `Value::Buffer` over a `RegionHandle` — a typed,
        // reference-counted view of contiguous memory — so these operations run
        // `rill-core`'s whole-block kernels instead of walking per-sample refs.
        // Every one of them writes IN PLACE: the operand's own page is the
        // destination, so no second page is taken and no physical
        // representation is copied. Only the handle (`Rc`) ever travels.
        crate::ir::ValueEffectOp::NewBuffer => {
            let n = forced_i64(ir, world, *args.first()?, drops)?;
            if n < 0 {
                latch_fault(ir, world, "newBuffer: negative sample count");
                return None;
            }
            let init = *args.get(1)?;
            let Some(v) = sample_of_ref(ir, world, init, drops) else {
                latch_fault(ir, world, "newBuffer: initial value is not a sample");
                return None;
            };
            alloc_buffer_filled(ir, world, v)
        }
        crate::ir::ValueEffectOp::BufferFill => {
            // `bufferFillInPlace v b`: `v` is the sample, `b` the block, in the
            // order the signature writes them. The block is `b`'s OWN page.
            let v_ref = *args.first()?;
            let b = *args.get(1)?;
            let Some(v) = sample_of_ref(ir, world, v_ref, drops) else {
                latch_fault(ir, world, "bufferFillInPlace: value is not a sample");
                return None;
            };
            let page = buffer_page(ir, world, Some(b));
            let n = world.block_len;
            let value = T::from_f64(v);
            page.with_data_mut(|d| d[..n].fill(value));
            // The SAME value: the operation mutated the page it was handed.
            copy_owned(ir, world, b)
        }
        // `RunST`/`RunSTArray` are emitted directly as instructions, never as
        // effect closures: they consume the whole `ST` value.
        crate::ir::ValueEffectOp::RunST | crate::ir::ValueEffectOp::RunSTArray => None,
        // ---- io-streams effects (the World token threads them) ----
        crate::ir::ValueEffectOp::StreamFromList => exec_stream_from_list(ir, world, &args, drops),
        crate::ir::ValueEffectOp::StreamToList => {
            exec_stream_to_list(ir, world, &args, token, drops)
        }
        crate::ir::ValueEffectOp::StreamWrite => exec_stream_write(ir, world, &args, token, drops),
        crate::ir::ValueEffectOp::StreamRead => exec_stream_read(ir, world, &args, token, drops),
        crate::ir::ValueEffectOp::StreamAtEnd => exec_stream_at_end(ir, world, &args, token, drops),
        crate::ir::ValueEffectOp::StreamUnread => exec_stream_unread(ir, world, &args, drops),
        crate::ir::ValueEffectOp::StreamConnect => {
            exec_stream_connect(ir, world, &args, token, drops)
        }
        crate::ir::ValueEffectOp::StreamMakeInput => {
            exec_stream_make_input(ir, world, &args, drops)
        }
        crate::ir::ValueEffectOp::StreamMakeOutput => {
            exec_stream_make_output(ir, world, &args, drops)
        }
    };
    let result = result?;
    // Thread a FRESH state token alongside the result. The payload identifies
    // the same region / the same realized world, so the successor is identical.
    let Some(next_state) = alloc_owned(ir, world, Value::Opaque(token)) else {
        latch_exhaustion(ir, world, "value arena (effect token)");
        return None;
    };
    let pair = alloc_owned(ir, world, Value::Sum(0, vec![next_state, result]));
    if pair.is_none() {
        latch_exhaustion(ir, world, "value arena (effect result)");
    }
    pair
}

/// Collect a (possibly lazy) list value into the stream table as a memory input
/// stream, returning its opaque handle.
///
/// The list's spine is forced element by element, so an infinite `cons` chain
/// drains until the fixed arena budget is exhausted — that exhaustion is
/// latched as a user-facing capacity error rather than looping forever.
fn exec_stream_from_list<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let src = *args.first()?;
    let mut elems: Vec<ArenaRef> = Vec::new();
    let mut cur = force(ir, world, src, drops);
    loop {
        // Snapshot the spine node before copying its elements: the copy borrows
        // the arena mutably, so the node's refs must outlive that borrow.
        let node = match world.arena.get(cur) {
            Some(Value::Cons(head, tail)) => Some((*head, *tail)),
            Some(Value::Nil) => None,
            _ => {
                for r in elems.drain(..) {
                    world.arena.drop_ref(r);
                }
                latch_fault(ir, world, "io stream expects a list");
                return None;
            }
        };
        match node {
            None => break,
            Some((head, tail)) => {
                match copy_owned(ir, world, head) {
                    Some(c) => elems.push(c),
                    None => {
                        for r in elems.drain(..) {
                            world.arena.drop_ref(r);
                        }
                        latch_exhaustion(ir, world, "value arena (io stream)");
                        return None;
                    }
                }
                let next = force(ir, world, tail, drops);
                if next == cur {
                    // A self-referential tail: treat it as the end of the list
                    // rather than spinning (the arena bound would eventually
                    // stop it, but this keeps the failure immediate).
                    break;
                }
                cur = next;
            }
        }
    }
    let idx = alloc_stream(
        ir,
        world,
        StreamHandle::Input {
            elems,
            pos: 0,
            pushback: Vec::new(),
        },
    )?;
    alloc_owned(ir, world, Value::Opaque(STREAM_HANDLE_TAG | idx as u32))
}

/// Register a stream handle in the World's stream table, returning its index.
///
/// The index is tagged into the high half of the `Value::Opaque` payload space
/// ([`STREAM_HANDLE_TAG`]); the table bound keeps the two halves disjoint. A
/// handle that cannot be registered releases the refs it owns.
fn alloc_stream<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    handle: StreamHandle,
) -> Option<usize> {
    let idx = world.streams.len();
    if idx > (STREAM_HANDLE_TAG - 1) as usize {
        latch_exhaustion(ir, world, "stream table");
        handle.drop_refs(&mut world.arena);
        return None;
    }
    world.streams.push(handle);

    // A program-owned stream is REGION-SCOPED: it holds arena refs, so it must
    // die with the region that created it. The console slots (0..=2) are the
    // world's and never reach here.
    if let Some(region) = world.regions.last_mut() {
        region.streams.push(idx as u32);
    }
    Some(idx)
}

/// Drain an input stream into a `List` value.
///
/// A memory stream (`fromList`) hands over its remaining elements directly and
/// releases the consumed prefix. A cursor/closure-backed stream (`stdin`, a
/// `makeInputStream` source) is drained through the ordinary read path until
/// EOF, exactly like io-streams' `toList`: the source's action runs once per
/// element, and the stream is spent afterwards.
fn exec_stream_to_list<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    token: u32,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    /// What the stream table says about draining this handle.
    enum Drain {
        /// The remaining memory-stream elements, already owned by the pull.
        Items(Vec<ArenaRef>),
        /// A cursor/closure-backed input: pull through `stream_read` until EOF.
        Read,
        /// A writing end (or no stream at all).
        Fault,
    }
    // The stream operand may arrive as an unforced thunk (a `do`-bound
    // `xs <- fromList …` is bound lazily): force it before reading its payload.
    let handle_ref = force(ir, world, *args.first()?, drops);
    let h = stream_handle_index(ir, world, handle_ref)?;
    // The consumed prefix is released only after the stream-table borrow ends:
    // the table and the arena both live in the world now, so they cannot be
    // borrowed at the same time.
    let mut stale: Vec<ArenaRef> = Vec::new();
    let drain = match world.streams.get_mut(h) {
        Some(StreamHandle::Input {
            elems,
            pos,
            pushback,
        }) => {
            // Pushed-back elements come first, most recently pushed first.
            let mut rest: Vec<ArenaRef> = pushback.drain(..).rev().collect();
            let tail = elems.split_off(*pos);
            // The consumed prefix is no longer reachable: release it.
            stale.append(elems);
            *pos = 0;
            rest.extend(tail);
            Drain::Items(rest)
        }
        Some(StreamHandle::Source { .. }) | Some(StreamHandle::Stdin { .. }) => Drain::Read,
        _ => Drain::Fault,
    };
    for r in stale {
        world.arena.drop_ref(r);
    }
    let items = match drain {
        Drain::Items(items) => items,
        Drain::Fault => {
            latch_fault(ir, world, "`toList` applied to a non-input stream");
            return None;
        }
        Drain::Read => {
            let mut items: Vec<ArenaRef> = Vec::new();
            loop {
                match stream_read(ir, world, h, token, drops) {
                    ReadOutcome::Elem(r) => items.push(r),
                    ReadOutcome::Eof => break,
                    ReadOutcome::Fault => {
                        // The read path latched the fault; release the prefix.
                        for r in items {
                            world.arena.drop_ref(r);
                        }
                        return None;
                    }
                }
            }
            items
        }
    };
    let n = items.len();
    let mut buf = match world.arena.take_buf(n) {
        Ok(b) => b,
        Err(_) => {
            for r in items {
                world.arena.drop_ref(r);
            }
            latch_exhaustion(ir, world, "value buffer pool (io stream)");
            return None;
        }
    };
    buf.extend(items);
    alloc_cons_chain(ir, world, buf)
}

/// Perform `write mb out`: push `Just x` into an output stream, or close it on
/// `Nothing`. The stdio targets append the string to the captured console.
fn exec_stream_write<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    token: u32,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let mb = force(ir, world, *args.first()?, drops);
    // `Maybe a` — DECLARATION ORDER, which is what fixes the tags (§4.2.1:
    // "The declared order of the constructors … determines the ordering", and
    // the tag IS that index). §6.1.8 declares
    //
    //      data Maybe a = Nothing | Just a
    //
    // so `Nothing` is tag 0 and `Just` tag 1. This read the OPPOSITE order,
    // which was right only while the compiler assembled `Maybe` in Rust with
    // `Just` first; once the Prelude's own text declares it, the tags follow
    // the Report.
    let payload = match world.arena.get(mb) {
        Some(Value::Sum(1, fields)) => Some(fields.first().copied()),
        Some(Value::Sum(0, _)) => None,
        _ => {
            latch_fault(ir, world, "`write` expects a Maybe");
            return None;
        }
    };
    // Read the written item before touching the stream table so an allocation
    // failure cannot leave the table half-updated.
    let item = match payload {
        None => None,
        Some(Some(r)) => {
            let r = force(ir, world, r, drops);
            Some(copy_owned(ir, world, r)?)
        }
        Some(None) => {
            latch_fault(ir, world, "`write` expects a Maybe");
            return None;
        }
    };
    let handle_ref = force(ir, world, *args.get(1)?, drops);
    let h = stream_handle_index(ir, world, handle_ref)?;
    if !stream_write(ir, world, h, item, token, drops) {
        return None;
    }
    alloc_unit(ir, world)
}

/// Perform `read s`: pull the next element (`Just`) or report EOF (`Nothing`).
fn exec_stream_read<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    token: u32,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let handle_ref = force(ir, world, *args.first()?, drops);
    let h = stream_handle_index(ir, world, handle_ref)?;
    match stream_read(ir, world, h, token, drops) {
        // `Just r` is tag 1, `Nothing` tag 0 (§6.1.8's declaration order).
        ReadOutcome::Elem(r) => alloc_owned(ir, world, Value::Sum(1, vec![r])),
        ReadOutcome::Eof => alloc_owned(ir, world, Value::Sum(0, vec![])),
        ReadOutcome::Fault => None,
    }
}

/// Perform `atEnd s`: report whether the input stream is at EOF, leaving the
/// pending element readable (`read` is followed by a push-back when the stream
/// is a wrapped source; a memory stream is checked by its cursor).
fn exec_stream_at_end<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    token: u32,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    /// What the stream table says without running any IO.
    enum Check {
        /// EOF status is known without touching the stream.
        Known(bool),
        /// A wrapped source: a pull is needed to know.
        Source,
        /// The handle names a writing end (or no stream at all).
        Fault,
    }
    let handle_ref = force(ir, world, *args.first()?, drops);
    let h = stream_handle_index(ir, world, handle_ref)?;
    let check = match world.streams.get(h) {
        Some(StreamHandle::Input {
            elems,
            pos,
            pushback,
            ..
        }) => Check::Known(!pushback.is_empty() || *pos >= elems.len()),
        Some(StreamHandle::Source { eof, pushback, .. }) => {
            if !pushback.is_empty() {
                Check::Known(false)
            } else if *eof {
                Check::Known(true)
            } else {
                Check::Source
            }
        }
        Some(StreamHandle::Stdin {
            lines,
            pos,
            pushback,
        }) => Check::Known(!pushback.is_empty() || *pos >= lines.len()),
        _ => Check::Fault,
    };
    let at_end = match check {
        Check::Known(b) => b,
        Check::Fault => {
            latch_fault(ir, world, "`atEnd` applied to a non-input stream");
            return None;
        }
        // io-streams `atEnd` on a closure-backed source reads one element and
        // pushes it back, leaving the stream unchanged.
        Check::Source => match stream_read(ir, world, h, token, drops) {
            ReadOutcome::Elem(r) => {
                if !push_back(ir, world, h, r) {
                    return None;
                }
                false
            }
            ReadOutcome::Eof => true,
            ReadOutcome::Fault => return None,
        },
    };
    alloc_owned(ir, world, Value::bool(at_end))
}

/// Perform `unread x s`: push a value back onto an input stream so the next
/// `read` returns it.
fn exec_stream_unread<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let value = force(ir, world, *args.first()?, drops);
    let owned = copy_owned(ir, world, value)?;
    let handle_ref = force(ir, world, *args.get(1)?, drops);
    let h = stream_handle_index(ir, world, handle_ref)?;
    if !push_back(ir, world, h, owned) {
        return None;
    }
    alloc_unit(ir, world)
}

/// Perform `connect input output`: pull from the input into the output until the
/// input reaches EOF, then close the output (`write Nothing`). Unequal lengths
/// end cleanly at input EOF.
fn exec_stream_connect<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    token: u32,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let in_ref = force(ir, world, *args.first()?, drops);
    let input = stream_handle_index(ir, world, in_ref)?;
    let out_ref = force(ir, world, *args.get(1)?, drops);
    let output = stream_handle_index(ir, world, out_ref)?;
    loop {
        match stream_read(ir, world, input, token, drops) {
            ReadOutcome::Elem(r) => {
                if !stream_write(ir, world, output, Some(r), token, drops) {
                    return None;
                }
            }
            ReadOutcome::Eof => break,
            ReadOutcome::Fault => return None,
        }
    }
    // io-streams `connect` closes the output when the input ends.
    if !stream_write(ir, world, output, None, token, drops) {
        return None;
    }
    alloc_unit(ir, world)
}

/// Perform `makeInputStream act`: wrap the program's `IO (Maybe a)` action as a
/// memory source stream. The action is captured by the handle and applied to the
/// `World` token on every `read`.
fn exec_stream_make_input<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let _ = drops;
    let action = copy_owned(ir, world, *args.first()?)?;
    let idx = alloc_stream(
        ir,
        world,
        StreamHandle::Source {
            action,
            eof: false,
            pushback: Vec::new(),
        },
    )?;
    alloc_owned(ir, world, Value::Opaque(STREAM_HANDLE_TAG | idx as u32))
}

/// Perform `makeOutputStream sink`: wrap the program's `Maybe a -> IO ()`
/// handler as a memory sink stream. The handler is captured by the handle and
/// applied to every written element (and to the closing `Nothing`).
fn exec_stream_make_output<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    args: &[ArenaRef],
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    let _ = drops;
    let handler = copy_owned(ir, world, *args.first()?)?;
    let idx = alloc_stream(
        ir,
        world,
        StreamHandle::Sink {
            handler,
            closed: false,
        },
    )?;
    alloc_owned(ir, world, Value::Opaque(STREAM_HANDLE_TAG | idx as u32))
}

/// One pull from an input stream.
enum ReadOutcome {
    /// An element, as a fresh owner the caller must release.
    Elem(ArenaRef),
    /// The stream is at EOF.
    Eof,
    /// A latched fault (already recorded as a `ProcessError`).
    Fault,
}

/// Pull one element from the input stream at `idx`, running a wrapped
/// `makeInputStream` action when the stream is a closure-backed source.
fn stream_read<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    idx: usize,
    token: u32,
    drops: &mut Vec<ArenaRef>,
) -> ReadOutcome {
    /// The stream table's verdict for one pull.
    enum Step {
        /// An element the table still owns (the cursor path): the pull copies it.
        Borrowed(ArenaRef),
        /// An element popped from the pushback stack: the pull owns it.
        Owned(ArenaRef),
        /// A console-input line: the pull allocates it as a `String` value.
        Line(String),
        /// A wrapped source: run this `IO (Maybe a)` action.
        Action(ArenaRef),
        Eof,
        Fault,
    }
    let step = match world.streams.get_mut(idx) {
        Some(StreamHandle::Input {
            elems,
            pos,
            pushback,
            ..
        }) => {
            if let Some(r) = pushback.pop() {
                Step::Owned(r)
            } else if let Some(r) = elems.get(*pos).copied() {
                *pos += 1;
                Step::Borrowed(r)
            } else {
                Step::Eof
            }
        }
        Some(StreamHandle::Source {
            action,
            eof,
            pushback,
        }) => {
            if let Some(r) = pushback.pop() {
                Step::Owned(r)
            } else if *eof {
                Step::Eof
            } else {
                Step::Action(*action)
            }
        }
        Some(StreamHandle::Stdin {
            lines,
            pos,
            pushback,
        }) => {
            if let Some(r) = pushback.pop() {
                Step::Owned(r)
            } else if let Some(line) = lines.get(*pos) {
                *pos += 1;
                Step::Line(line.clone())
            } else {
                Step::Eof
            }
        }
        _ => Step::Fault,
    };
    match step {
        // The popped pushback ref already transfers ownership to the caller.
        Step::Owned(r) => ReadOutcome::Elem(r),
        // A console line: the interpreter allocates the `String` element.
        Step::Line(line) => match chars_to_chain(ir, world, &line) {
            Some(r) => ReadOutcome::Elem(r),
            None => ReadOutcome::Fault,
        },
        Step::Borrowed(r) => match copy_owned(ir, world, r) {
            Some(c) => ReadOutcome::Elem(c),
            None => ReadOutcome::Fault,
        },
        Step::Eof => ReadOutcome::Eof,
        Step::Fault => {
            latch_fault(ir, world, "`read` applied to a non-input stream");
            ReadOutcome::Fault
        }
        Step::Action(action) => {
            let Some(mb) = run_io_action(ir, world, action, token, drops) else {
                return ReadOutcome::Fault;
            };
            let mb = force(ir, world, mb, drops);
            // The action yields `IO (Maybe a)`: `Nothing` = Sum(0, []),
            // `Just payload` = Sum(1, [payload]) — §6.1.8's declaration order.
            enum Shape {
                Just(Option<ArenaRef>),
                Nothing,
                Invalid,
            }
            let shape = match world.arena.get(mb) {
                Some(Value::Sum(1, fields)) => Shape::Just(fields.first().copied()),
                Some(Value::Sum(0, _)) => Shape::Nothing,
                _ => Shape::Invalid,
            };
            match shape {
                Shape::Just(Some(r)) => {
                    let r = force(ir, world, r, drops);
                    let out = copy_owned(ir, world, r);
                    world.arena.drop_ref(mb);
                    match out {
                        Some(r) => ReadOutcome::Elem(r),
                        None => ReadOutcome::Fault,
                    }
                }
                Shape::Nothing => {
                    world.arena.drop_ref(mb);
                    if let Some(StreamHandle::Source { eof, .. }) = world.streams.get_mut(idx) {
                        *eof = true;
                    }
                    ReadOutcome::Eof
                }
                Shape::Just(None) | Shape::Invalid => {
                    world.arena.drop_ref(mb);
                    latch_fault(ir, world, "`makeInputStream` action must yield a Maybe");
                    ReadOutcome::Fault
                }
            }
        }
    }
}

/// Push `value` (an owned ref) back onto the input stream at `idx`. Returns
/// whether the push succeeded; a non-input stream is a latched fault.
fn push_back<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    idx: usize,
    value: ArenaRef,
) -> bool {
    let pushed = match world.streams.get_mut(idx) {
        Some(StreamHandle::Input { pushback, .. })
        | Some(StreamHandle::Source { pushback, .. })
        | Some(StreamHandle::Stdin { pushback, .. }) => {
            pushback.push(value);
            // Record ownership with the REGION, not the stream: `stdin` is the
            // world's, so nothing else would ever release this arena ref.
            if let Some(region) = world.regions.last_mut() {
                region.pushed_back.push((idx as u32, value));
            }
            true
        }
        _ => false,
    };
    if !pushed {
        world.arena.drop_ref(value);
        latch_fault(ir, world, "`unread`/`atEnd` applied to a non-input stream");
        return false;
    }
    true
}

/// Push `item` (an owned ref, or `None` for the closing `Nothing`) into the
/// output stream at `idx`. Returns false on a latched fault.
fn stream_write<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    idx: usize,
    item: Option<ArenaRef>,
    token: u32,
    drops: &mut Vec<ArenaRef>,
) -> bool {
    /// Where a written element goes.
    enum Target {
        Stdout,
        Stderr,
        Sink { handler: ArenaRef, closed: bool },
        Input,
        Invalid,
    }
    let target = match world.streams.get(idx) {
        Some(StreamHandle::Stdout) => Target::Stdout,
        Some(StreamHandle::Stderr) => Target::Stderr,
        Some(StreamHandle::Sink { handler, closed }) => Target::Sink {
            handler: *handler,
            closed: *closed,
        },
        Some(StreamHandle::Input { .. }) | Some(StreamHandle::Source { .. }) => Target::Input,
        Some(StreamHandle::Stdin { .. }) => Target::Input,
        // A write to a stream whose region has exited: the slot is a tombstone,
        // so this is a clean failure, not a silent no-op.
        Some(StreamHandle::Closed) | None => Target::Invalid,
    };
    match target {
        Target::Stdout => write_console(ir, world, item, false),
        Target::Stderr => write_console(ir, world, item, true),
        Target::Sink { handler, closed } => {
            // A closed sink ignores writes (io-streams close semantics): an
            // element is dropped and a repeated `Nothing` is inert.
            let closing = item.is_none();
            if closed {
                if let Some(r) = item {
                    world.arena.drop_ref(r);
                }
                return true;
            }
            // The handler receives an owned `Maybe a` argument; the tags are
            // §6.1.8's declaration order (`Nothing` = 0, `Just` = 1).
            let arg = match item {
                Some(r) => alloc_owned(ir, world, Value::Sum(1, vec![r])),
                None => alloc_owned(ir, world, Value::Sum(0, vec![])),
            };
            let Some(arg) = arg else {
                return false;
            };
            let action = apply_callable(ir, world, handler, arg, drops);
            world.arena.drop_ref(arg);
            let Some(action) = action else {
                latch_fault(ir, world, "`makeOutputStream` handler is not callable");
                return false;
            };
            // The handler's `IO ()` payload is a fresh owner: release it, or a
            // sink write sequence leaks one arena slot per element and can
            // exhaust the (statically sized) arena.
            let out = run_io_action(ir, world, action, token, drops);
            world.arena.drop_ref(action);
            let ran = out.is_some();
            if let Some(r) = out {
                world.arena.drop_ref(r);
            }
            if !ran {
                return false;
            }
            // The closing `Nothing` (`item == None`) closes the sink; ordinary
            // elements leave it open.
            if closing {
                if let Some(StreamHandle::Sink { closed, .. }) = world.streams.get_mut(idx) {
                    *closed = true;
                }
            }
            true
        }
        Target::Input => {
            if let Some(r) = item {
                world.arena.drop_ref(r);
            }
            latch_fault(ir, world, "`write` applied to an input stream");
            false
        }
        Target::Invalid => {
            if let Some(r) = item {
                world.arena.drop_ref(r);
            }
            latch_fault(ir, world, "invalid stream handle");
            false
        }
    }
}

/// Append a `String` element to the captured console.
///
/// The console streams are output handles of the runner's `realWorld`, not
/// program-owned streams: writing `Nothing` to one is accepted as the (inert)
/// io-streams close signal but never closes the process console, so later
/// writes still appear. Module-owned sinks (`makeOutputStream`) do close.
fn write_console<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    item: Option<ArenaRef>,
    stderr: bool,
) -> bool {
    let Some(r) = item else {
        return true;
    };
    // THE FFI BOUNDARY: `String` is `[Char]` (Haskell 2010 §6.1.2), so a
    // language-side value arrives as a CONS CHAIN and the host side wants text.
    // `chain_to_text` is the one conversion.
    let text = chain_to_text(world, r);
    world.arena.drop_ref(r);
    let Some(text) = text else {
        latch_fault(ir, world, "stdio stream expects a String element");
        return false;
    };
    if stderr {
        world.stderr.push(text);
    } else {
        world.stdout.push(text);
    }
    true
}

/// Run a `make*Stream`-captured `IO a` action against the `World` token and
/// return its payload as a fresh owner.
fn run_io_action<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    action: ArenaRef,
    token: u32,
    drops: &mut Vec<ArenaRef>,
) -> Option<ArenaRef> {
    // The action may be a lazy thunk (`let`-bound); force it to WHNF (the IO
    // record) before projecting `unIO`.
    let action = force(ir, world, action, drops);
    let un_io = newtype_payload(world, action);
    let Some(un_io) = un_io else {
        latch_fault(ir, world, "`make*Stream` operand is not an IO action");
        return None;
    };
    // `IO a = { unIO: World -> Tuple2 World a }`: apply to a fresh World token.
    let token_ref = alloc_owned(ir, world, Value::Opaque(token))?;
    let pair = apply_callable(ir, world, un_io, token_ref, drops);
    world.arena.drop_ref(token_ref);
    let Some(pair) = pair else {
        latch_fault(ir, world, "`make*Stream` action is not callable");
        return None;
    };
    let pair = force_owned(ir, world, pair, drops)?;
    let payload = match world.arena.get(pair) {
        Some(Value::Sum(_, fields)) => fields.get(1).copied(),
        _ => None,
    };
    let out = payload.and_then(|p| {
        let p = force(ir, world, p, drops);
        copy_owned(ir, world, p)
    });
    world.arena.drop_ref(pair);
    if payload.is_none() {
        latch_fault(ir, world, "`make*Stream` action produced no result");
    }
    out
}

/// Resolve an opaque stream-handle value to its stream-table index.
fn stream_handle_index<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    value: ArenaRef,
) -> Option<usize> {
    match world.arena.get(value) {
        Some(Value::Opaque(payload)) if *payload >= STREAM_HANDLE_TAG => {
            Some((payload & !STREAM_HANDLE_TAG) as usize)
        }
        _ => {
            latch_fault(ir, world, "expected a stream handle");
            None
        }
    }
}

/// The computation inside a `newtype`-shaped effect value.
///
/// `ST s a`, `STM a` and `IO a` are `newtype`s, and a newtype's in-memory
/// representation IS its field's (GHC 9.10.3): `mk = \ds -> ds `cast`` in Core,
/// a bare `jmp` in the asm. Lowering therefore builds NO wrapper node — the
/// effect register already holds the computation — so a consumer that projects
/// "field 0" has nothing to project and must take the value itself.
///
/// `Record`/`Sum` are still accepted because a value can reach a runner inside
/// one (a `Tuple2`'s field, an older lowering path).
///
/// Anything else IS the computation: a newtype has no representation, so there
/// is no wrapper node to strip.
fn newtype_payload<T: Transcendental, const BUF: usize>(
    world: &WorldState<T, BUF>,
    r: crate::arena::ArenaRef,
) -> Option<crate::arena::ArenaRef> {
    match world.arena.get(r) {
        Some(Value::Sum(_, fields)) => fields.first().copied(),
        // The newtype's field IS the value: no node was built.
        _ => Some(r),
    }
}

/// Run one `runST`/`runSTArray`: enter a fresh region, apply the `ST` value's
/// `unST` closure to the region token, discard the final state, and release
/// every cell the region allocated.
///
/// With `freeze_array` (`runSTArray`), the region's result must be an `STArray`
/// handle; the cell is frozen into an ordinary `Array i e` by a refcount
/// TRANSFER: one fresh claim per element and on the bounds record goes to the
/// frozen array, and the region's own cell claims are released by
/// [`finish_region`] — net refcount unchanged, no element copies. Without it
/// (`runST`) the region result is returned as a fresh owner.
/// Project an arena value into its `Send` form, failing loudly on anything that
/// may not cross a thread boundary.
fn shared_of<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    r: crate::arena::ArenaRef,
    drops: &mut Vec<crate::arena::ArenaRef>,
) -> Option<crate::shared_value::SharedValue> {
    let head = force(ir, world, r, drops);
    let arena = world.arena();
    match crate::shared_value::to_shared(arena.get(head)?, &|x| arena.get(x)) {
        Ok(v) => Some(v),
        Err(why) => {
            let msg = why.reason();
            latch_fault(ir, world, msg);
            None
        }
    }
}

/// Rebuild a `Send` value in this world's arena.
fn rebuild_shared<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    v: &crate::shared_value::SharedValue,
) -> Option<crate::arena::ArenaRef> {
    let mut built: Vec<crate::arena::ArenaRef> = Vec::new();
    let out = crate::shared_value::from_shared::<T>(v, &mut |val| {
        let r = world.arena.alloc(val).ok();
        if let Some(r) = r {
            built.push(r);
        }
        r
    });
    if out.is_none() {
        for r in built {
            world.arena.drop_ref(r);
        }
        latch_fault(ir, world, "STM: could not rebuild the value in this arena");
    }
    out
}

/// Run an STM transaction: apply its body, and if it raises `retry`, run the
/// body AGAIN from the start.
///
/// This is the whole of `retry`'s semantics, and it is why continuations are not
/// needed: `retry` never asks to resume in the middle, only to abandon the
/// attempt. GHC discards a retried transaction's writes and re-runs the body;
/// here the body is a call whose effects live in a region that is released and
/// rebuilt per attempt, so the same guarantee holds by construction.
///
/// Blocking (waiting for a TVar to change) is NOT part of this prototype: the
/// loop re-runs at once. `retry` without a TVar would spin, so the attempt bound
/// below turns that into a loud error instead of a hang.
/// Run every action `forkIO` queued, each in its OWN region.
///
/// This is where a fork actually runs: a thread here is a region, so the action
/// enters a region in the same world, runs to completion, and that region is
/// closed. Forks may fork again, so the queue is drained until it is empty.
///
/// The order is FIFO, which makes a program's output deterministic — a real
/// scheduler would not promise that, but determinism is what makes this testable
/// and what a single-threaded interpreter can honestly offer.
fn run_forked<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    drops: &mut Vec<ArenaRef>,
) {
    loop {
        // FIFO: the queue documents that order, and `pop` alone would be LIFO —
        // measured, two forks that write then read a TVar saw the writer run
        // SECOND, so the reader observed 0 instead of the written value.
        let Some(action) = (!world.forked.is_empty()).then(|| world.forked.remove(0)) else {
            return;
        };
        // The action is a first-class `IO ()`: project `unIO` and apply it to
        // the world token, exactly as the entry driver does.
        let head = force(ir, world, action, drops);
        let un_io = newtype_payload(world, head);
        if let Some(un_io) = un_io {
            let region_id = world.next_region;
            world.next_region += 1;
            world.region_ids.push(region_id);
            world.regions.push(crate::program::RegionState {
                id: region_id,
                ..Default::default()
            });
            world.arena.set_region(region_id);
            if let Some(token_ref) = world_token_ref(ir, world) {
                let pair = apply_callable(ir, world, un_io, token_ref, drops);
                world.arena.drop_ref(token_ref);
                if let Some(pair) = pair.and_then(|p| force_owned(ir, world, p, drops)) {
                    world.arena.drop_ref(pair);
                }
            }
            finish_region(ir, world);
        }
        // The queue's own claim: released after the action has run.
        world.arena.drop_ref(action);
    }
}

/// Apply one `STM` value to the region token and yield its result.
///
/// `STM a = { unSTM: State -> Tuple2 State a }`: field 0 is the computation, the
/// result is the pair's `second`. Shared by `atomically` and `orElse` so both
/// drive a transaction body the same way.
fn run_stm_value<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    stm_value: crate::arena::ArenaRef,
    state: Option<crate::arena::ArenaRef>,
    drops: &mut Vec<crate::arena::ArenaRef>,
) -> Option<crate::arena::ArenaRef> {
    let head = force(ir, world, stm_value, drops);
    let un_stm = newtype_payload(world, head);
    // Exactly what `atomically` does with a transaction body, so a branch and a
    // whole transaction cannot disagree about ownership.
    let pair = un_stm
        .and_then(|f| match state {
            Some(s) => Some((f, s)),
            // No boxed token: the region is the world's. Give the body the
            // same token shape every other path uses so the call is uniform.
            None => alloc_owned(
                ir,
                world,
                Value::Opaque(world.region_ids.last().copied().unwrap_or(WORLD_TOKEN)),
            )
            .map(|s| (f, s)),
        })
        .and_then(|(f, s)| apply_callable(ir, world, f, s, drops))
        .and_then(|p| force_owned(ir, world, p, drops));
    let out = pair.and_then(|p| match world.arena.get(p) {
        Some(Value::Sum(_, fields)) => fields.get(1).copied(),
        _ => None,
    });
    let out = out.and_then(|r| copy_owned(ir, world, r));
    if let Some(p) = pair {
        world.arena.drop_ref(p);
    }
    out
}

fn exec_atomically<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    st_value: crate::arena::ArenaRef,
    drops: &mut Vec<crate::arena::ArenaRef>,
) -> Option<crate::arena::ArenaRef> {
    const MAX_ATTEMPTS: usize = 1024;
    for attempt in 0..MAX_ATTEMPTS {
        world.retry_pending = false;
        // A fresh log per attempt: a retried attempt's writes are discarded by
        // dropping it, which is what makes `retry` leave no trace.
        world.tx = Some(crate::stm::TxLog::default());
        let st_ref = force(ir, world, st_value, drops);
        // `STM a` is `newtype STM a = STM (State -> Tuple2 State a)`, shaped like
        // `ST a`: the transaction body IS the value.
        let un_st = newtype_payload(world, st_ref);
        let region_id = world.next_region;
        world.next_region += 1;
        world.region_ids.push(region_id);
        world.regions.push(crate::program::RegionState {
            id: region_id,
            ..Default::default()
        });
        world.arena.set_region(region_id);
        let Some(state) = alloc_owned(ir, world, Value::Opaque(region_id)) else {
            finish_region(ir, world);
            return None;
        };
        let pair = match un_st {
            Some(un_st) => apply_callable(ir, world, un_st, state, drops)
                .and_then(|p| force_owned(ir, world, p, drops)),
            None => None,
        };
        world.arena.drop_ref(state);
        if world.retry_pending {
            finish_region(ir, world);
            // Abandon this attempt; the region is already gone and the log is
            // dropped, so neither the algorithm state nor the writes leak into
            // the next try. A `retry` that can never be satisfied would spin, so
            // wait for a change first — and if nothing can change it, the attempt
            // bound turns it into a loud error.
            world.retry_pending = false;
            world.tx = None;
            let store = world.stm_store();
            if attempt > 0 {
                store.wait_for_change();
            }
            continue;
        }
        // Extract the RESULT while the region still owns it: the pair and its
        // payload were allocated inside the region, so closing it first would
        // free the value being read (measured: an `orElse` whose first branch
        // succeeded lost its result — "thunk body produced no result").
        let out = pair.and_then(|p| match world.arena.get(p) {
            Some(Value::Sum(_, fields)) => fields.get(1).copied(),
            _ => None,
        });
        let out = out.and_then(|r| copy_owned(ir, world, r));
        if let Some(p) = pair {
            world.arena.drop_ref(p);
        }
        // The transaction RETURNS a value, and returning it is the one thing
        // that crosses the boundary — `atomically (newTVar 9.0)` hands back a
        // handle a later transaction still uses. Without the retag the handle
        // dies with the region that made it (MEASURED: "a handle that escapes
        // its transaction still names the shared variable" failed with "thunk
        // body produced no result").
        let out = escape_region(world, out);
        finish_region(ir, world);
        // Commit: validate the read set and apply the writes, atomically.
        let log = world.tx.take().unwrap_or_default();
        let store = world.stm_store();
        if !log.try_commit(&store) {
            // A variable we read moved while we ran: the attempt is stale and
            // must be re-run, so a program sees serializable behaviour.
            if attempt + 1 < MAX_ATTEMPTS {
                continue;
            }
        }
        return out;
    }
    latch_fault(ir, world, "atomically: retry with no observable change");
    None
}

fn exec_runst<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    st_value: crate::arena::ArenaRef,
    drops: &mut Vec<crate::arena::ArenaRef>,
    freeze_array: bool,
) -> Option<crate::arena::ArenaRef> {
    // The argument may arrive as a THUNK, not an eager record: lowering
    // re-inlines typeclass instance bodies, so a `let`-bound `ST` value lowers
    // to a `ValueMakeClosure` (lazy) thunk whose register is handed straight to `runST`.
    // Force it to WHNF before projecting `unST`. (`force` memoizes in place and
    // the caller keeps ownership of `st_value`, so no drop happens here.)
    let st_ref = force(ir, world, st_value, drops);
    // `ST s a` is `newtype ST s a = ST (STState -> Tuple2 STState a)`, so the
    // region computation IS the value (no wrapper node).
    let un_st = newtype_payload(world, st_ref);
    // A region id is a HANDLE, not a stack depth: two live regions must not
    // share one. `next_region` only ever grows, so a released id is never
    // reused by a later region (a stale token would alias it).
    let region_id = world.next_region;
    world.next_region += 1;
    world.region_ids.push(region_id);
    world.regions.push(crate::program::RegionState {
        id: region_id,
        ..Default::default()
    });
    world.arena.set_region(region_id);
    let result = match un_st {
        Some(un_st) => {
            // Allocate the region token only once there is computation to run;
            // the `None` arm below then has nothing to release.
            let Some(state) = alloc_owned(ir, world, Value::Opaque(region_id)) else {
                finish_region(ir, world);
                return None;
            };
            // `unST` is a complete-mode computation: the applied result may be
            // a suspended call, so force it to WHNF before reading the Tuple2.
            let pair = apply_callable(ir, world, un_st, state, drops)
                .and_then(|p| force_owned(ir, world, p, drops));
            // The effect closure only borrowed the token.
            world.arena.drop_ref(state);
            // The region result is the pair's `second` field; the final state
            // (`first`) is discarded with the pair.
            match pair {
                Some(pair) => {
                    // Force the region result: leaving the region is a strict
                    // boundary, so the payload must be materialized while its
                    // cells are still alive.
                    let forced = match world.arena.get(pair) {
                        Some(Value::Sum(_, fields)) => fields.get(1).copied(),
                        _ => None,
                    };
                    let forced = forced.map(|r| force(ir, world, r, drops));
                    let out = if freeze_array {
                        forced.and_then(|r| freeze_starray(ir, world, r))
                    } else {
                        forced.and_then(|r| copy_owned(ir, world, r))
                    };
                    world.arena.drop_ref(pair);
                    out
                }
                None => None,
            }
        }
        None => None,
    };
    // The result CROSSES the boundary, so it belongs to the enclosing region
    // before this one is destroyed.
    let result = escape_region(world, result);
    finish_region(ir, world);
    result
}

/// Freeze an `STArray` region result into an immutable `Array i e`.
///
/// `payload` is the region result (the opaque array-cell handle). The cell's
/// bounds ref and every element ref receive ONE fresh claim for the frozen
/// array; the cell's own claims are released when the region unwinds
/// ([`finish_region`]), so the transfer is refcount-only — no element is
/// copied and no value slot is allocated for one.
fn freeze_starray<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    payload: ArenaRef,
) -> Option<ArenaRef> {
    let cell_id = match world.arena.get(payload) {
        Some(Value::Opaque(id)) => *id as usize,
        _ => {
            latch_fault(ir, world, "runSTArray: region result is not an STArray");
            return None;
        }
    };
    let bounds = st_array_bounds(ir, world, cell_id)?;
    let elems = st_array_elems_of(ir, world, cell_id)?;
    let Some(bounds) = copy_owned(ir, world, bounds) else {
        world.arena.put_buf(elems);
        return None;
    };
    // Refcount transfer: one fresh claim per element ref for the frozen array.
    // `copy` shares the same ref with a fresh claim (no element is copied).
    for e in &elems {
        _ = world.arena.copy(*e);
    }
    alloc_owned(ir, world, Value::Array { bounds, elems })
}

/// Leave the innermost `ST` region: release every cell it allocated and
/// truncate the cell table back to the region's mark. Regions nest LIFO, so no
/// outer cell is lost. The caller supplies the region's result; this only
/// unwinds.
/// Hand a value that CROSSES a region boundary to the enclosing region.
///
/// A region returns a value, and returning it is the one thing that survives the
/// boundary: `runST (do { r <- newSTRef 1.0; readSTRef r })` is `1.0` outside.
/// The value was allocated inside, so its tag must move before the region is
/// destroyed — otherwise `release_region` frees what the caller is about to use
/// (MEASURED: every `ST` test failed with "copy of a DANGLING arena ref").
fn escape_region<T: Transcendental, const BUF: usize>(
    world: &mut WorldState<T, BUF>,
    r: Option<crate::arena::ArenaRef>,
) -> Option<crate::arena::ArenaRef> {
    let r = r?;
    // `regions` still holds the region being closed as its LAST entry, so the
    // enclosing one is the entry BELOW it. Taking `last()` would retag the
    // value into the region about to be destroyed — MEASURED: the result was
    // freed by the close that followed it.
    let enclosing = world
        .regions
        .iter()
        .rev()
        .nth(1)
        .map(|region| region.id)
        .unwrap_or(rill_core::memory::arena::NO_REGION);
    world.arena.retag(r, enclosing);
    Some(r)
}

fn finish_region<T: Transcendental, const BUF: usize>(ir: &Ir, world: &mut WorldState<T, BUF>) {
    let Some(region) = world.regions.pop() else {
        return;
    };
    world.region_ids.pop();
    // THE REGION BOUNDARY: destroy every arena slot this region allocated,
    // ignoring reference counts. "Nothing may outlive the context it was created
    // in" is the whole reason a region exists, so an escaped ref must not keep
    // its storage alive.
    //
    // This runs BEFORE the table cleanup below, so a table entry that still
    // names a ref sees a dangling slot rather than a recycled one, and the
    // tables themselves are corrected by the lists the region recorded.
    let released = world.arena.release_region(region.id);
    // Restore the enclosing region's tag, so allocations made after this
    // boundary belong to whoever opened the region we are inside of.
    world.arena.set_region(
        world
            .regions
            .last()
            .map(|r| r.id)
            .unwrap_or(rill_core::memory::arena::NO_REGION),
    );
    // Release exactly what THIS region created, by id. No base mark and no
    // truncation: a region need not be the innermost one, so two live regions
    // release independently.
    for id in region.cells {
        if let Some(slot) = world.st_cells.get_mut(id as usize) {
            if let Some(cell) = slot.take() {
                release_st_cell(ir, world, cell);
            }
        }
    }
    // Module-owned streams die with the region: their arena refs (element
    // lists, captured actions/handlers) belong to it. The console slots are the
    // world's and are never in this list.
    // Elements this region pushed onto a stream it does NOT own: drop the refs
    // and remove them from that stream's pushback.
    for (idx, val) in region.pushed_back {
        if let Some(slot) = world.streams.get_mut(idx as usize) {
            if let Some(stack) = slot.pushback_mut() {
                if let Some(at) = stack.iter().rposition(|r| *r == val) {
                    stack.remove(at);
                }
            }
        }
        world.arena.drop_ref(val);
    }
    for slot in region.streams {
        if let Some(h) = world.streams.get_mut(slot as usize) {
            h.drop_refs(&mut world.arena);
            // Leave a tombstone rather than shrinking the table: stream indices
            // are embedded in `Value::Opaque` handles that may still be alive.
            *h = crate::program::StreamHandle::Closed;
        }
    }
    for id in region.builtins {
        let Some(slot) = world.builtins.get_mut(id as usize) else {
            continue;
        };
        // An instance whose handle escaped stays alive; the count decides.
        let free = slot.as_ref().map(|i| i.refs.handles() == 0).unwrap_or(true);
        if free {
            *slot = None;
        }
    }
}

/// Execute a fragment body for a callable value: binds the captured env fields
/// as cells in a temporary frame, runs the fragment's value instructions
/// against a scratch register slice, and returns the copied result ref.
///
/// Register-offset scheme: a fragment's instructions are reused across calls
/// and reference fragment-local registers `0..num_value_regs`. The interpreter
/// records `base = value_regs_top`, runs each instruction with every register
/// field offset by `base` (threaded into [`exec_value_instr`]), and unwinds
/// the watermark — the store is pre-sized to `num_value_regs + max_call_regs`
/// at construction, so no growth or reallocation happens on the RT path. Value
/// args are copied (RC++) into the fragment's leading registers; the caller
/// keeps its own ownership.
///
/// Capture scheme: the env Record's fields (the lambda's free variables, in
/// declaration order) become cells in the shared `frag_cells` store at the
/// current top; `frag_cells_base` marks the active frame so the fragment's
/// `ValueReadCell { cell: i }` resolves to `frag_cells[frag_cells_base + i]`.
/// A capture cell holds an INDEPENDENT copy of the field's value, so the cell
/// owns it and the env record is untouched. Deferred drops queue on the
/// pre-sized `drops` scratch threaded from the value track — every nesting
/// depth reuses the same reserved buffer.
///
/// `args` selects the arg source: caller registers (an eager closure call) or
/// the env-record tail (a lazy thunk). `dst`, when `Some`, receives the copied
/// result ref (`None` when the fragment declares no output register); `None`
/// when the caller wants the result purely via the return (the lazy forcing
/// path memoizes the returned ref).
///
/// Every call unwinds its scratch and cells on return — there is no
/// `no_unwind` path. The top-level entry is NOT a call: [`exec_entry`] walks the
/// program's own value blocks directly, so the flag has no site here.
fn run_call<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    frag: &std::sync::Arc<FragmentIr>,
    env_ref: crate::arena::ArenaRef,
    args: ArgsSource,
    dst: Option<usize>,
    drops: &mut Vec<crate::arena::ArenaRef>,
) -> Option<crate::arena::ArenaRef> {
    // A BUILTIN BODY RUNS ITS PRIMITIVE — there are no blocks to walk.
    //
    // The kind of a body is the FRAGMENT's fact (see `FragmentBody`), so this is
    // the one place that has to ask. A curried builtin body consumes ONE
    // argument per application, exactly as its `Blocks` counterpart does, and
    // the primitive's own executor is `exec_value_call_builtin` — the same one a
    // `BuiltinCallable` uses, so there is no second call mechanism.
    if let Some(op) = frag.builtin_op() {
        let Some(arg) = args else {
            // No argument to consume yet: the body is still curried. Its
            // remaining arity is one less, so the closure it returns runs the
            // same primitive at one lower arity.
            let _ = op;
            return None;
        };
        // The primitive's arguments ARE an env record (the same shape a
        // `BuiltinCallable`'s partial application grows), so one argument is a
        // one-field record.
        let Some(env) = alloc_owned(ir, world, Value::Sum(0, vec![arg])) else {
            return None;
        };
        let out = exec_value_call_builtin(ir, world, op, env, drops);
        world.arena.drop_ref(env);
        if let (Some(d), Some(v)) = (dst, out) {
            world.value_regs[d] = Some(v);
        }
        return out;
    }
    // 0. Reserve the call-scratch slice BEFORE binding capture cells, so a
    //    recursion depth beyond `max_call_regs` latches a ProcessError instead
    //    of a release-mode Vec OOB (deep-but-finite recursion can legitimately
    //    exceed the acyclic bound). The watermark grows into the reserved tail.
    let base = world.value_regs_top;
    let top = base + frag.num_value_regs;
    if top > world.value_regs.len() {
        // A LAZY program's recursion depth is data-dependent: `foldl` over a
        // 1000-element list nests one fragment frame per element, so the
        // acyclic build-time bound (`fragments × max_regs`) is only a starting
        // capacity. Growing the call scratch here is the lazy-mode counterpart
        // of the arena's growable pool; the RT contract keeps the hard bound.
        if ir.suspends_calls() {
            let new_len = top.max(world.value_regs.len().saturating_mul(2));
            world.value_regs.resize(new_len, None);
        } else {
            latch_exhaustion(ir, world, "call scratch (max_call_regs)");
            return None;
        }
    }
    // 1. Bind the env Record fields as capture cells. For an eager call every
    //    field is a capture (the args come from the caller's registers); for a
    //    lazy call the FIRST `num_capture_cells` fields are the lambda's free
    //    variables and the REST are the function's arguments. The boundary is
    //    the fragment's own capture count — an exact number, not a difference.
    let cell_base = world.frag_cells.len();
    if let Some(Value::Sum(0, fields)) = world.arena.get(env_ref) {
        // Clone the field refs so the arena can be borrowed mutably while the
        // capture cells are allocated below.
        let fields = fields.clone();
        // The env record is the CLOSURE CONTEXT: every field is a capture, so
        // its length is EXACTLY the fragment's capture count. There is no
        // "boundary inside the record" any more — the argument travels in the
        // callable's own `arg` field, which is why a mis-built record can no
        // longer make the callee read a capture as an argument.
        let n_capture = fields.len();
        debug_assert_eq!(
            n_capture, frag.num_capture_cells,
            "env has {n_capture} field(s) but the fragment captures {}",
            frag.num_capture_cells
        );
        for f in fields.iter() {
            // Clone the field value so the arena borrow ends before the
            // mutable alloc_copy below (mirrors the outer `fields.clone()`).
            let cell = match world.arena.get(*f).cloned() {
                Some(v) => alloc_copy(ir, world, &v),
                None => world.arena.alloc(Value::Void).ok(),
            };
            if let Some(c) = cell {
                world.frag_cells.push(c);
            }
        }
    }
    let saved_cells_base = world.frag_cells_base;
    world.frag_cells_base = cell_base;
    // 2. The pre-sized store guarantees the reserved slice is available here.
    world.value_regs_top = top;
    // 3. Value args: bind the fragment's leading registers. Each copy is a
    //    fresh owner (RC++) so the caller (or the thunk's env) keeps its own
    //    ref.
    if let Some(a) = args {
        // ONE argument, bound to the fragment's leading value register. It is a
        // fresh owner (RC++) so the caller keeps its own reference — the same
        // rule every other ref-valued load follows.
        if let Some(c) = copy_owned(ir, world, a) {
            world.value_regs[base] = Some(c);
        }
    }
    // 4. Run the fragment's value blocks with the register offset. Drops queue
    //    on the threaded scratch above this call's mark and are drained below,
    //    so a nested dispatch's drops never collide.
    let drops_mark = drops.len();
    // The walk returns the body's VALUE or the fault that stopped it. Both
    // travel on this return, so a caller cannot continue past a failure.
    // The bound argument IS the walk's initial value: a body can be nothing
    // but its parameter (`\x -> x`, measured: empty body, arrow type).
    let seed = world.value_regs.get(base).copied().flatten();
    let walk = run_blocks(
        ir,
        world,
        &frag.blocks_ref(),
        frag.entry(),
        base,
        drops,
        seed,
    );
    for r in drops.drain(drops_mark..) {
        world.arena.drop_ref(r);
    }
    // 5. Copy the value out (a fresh owner via `copy`) and, when a destination
    //    is given, write it there. A `Fault` is passed through unchanged.
    let result: Option<ArenaRef> = match walk.as_ref().ok().copied() {
        Some(sr) => copy_owned(ir, world, sr),
        None => None,
    };
    if let Some(d) = dst {
        world.value_regs[d] = result;
    }
    // 6. Drain the scratch slice (dropping every fragment-local register's
    //    counted ref — value args and body temps own arena slots, so removing
    //    the slots without `drop_ref` would leak them on EVERY call and exhaust
    //    the fixed arena across runs), unwind the watermark, release the
    //    capture cells, and restore the caller's frame. There is no
    //    `no_unwind` path — the top-level entry is walked directly by
    //    `exec_entry` (not via `run_call`), so every call here unwinds fully.
    for i in base..world.value_regs_top {
        if let Some(r) = world.value_regs[i].take() {
            world.arena.drop_ref(r);
        }
    }
    world.value_regs_top = base;
    world.frag_cells_base = saved_cells_base;
    for c in world.frag_cells.drain(cell_base..) {
        world.arena.drop_ref(c);
    }
    // A fault is returned as absence PLUS the latch: `run_call`'s signature is
    // `Option<ArenaRef>` because callers treat "no value" uniformly, and the
    // latch is turned back into a `Fault` at the walk's next instruction
    // boundary (`run_blocks`). That keeps the divergence guard for the sites
    // whose signature cannot carry a `Fault` directly.
    // A fault is returned as absence PLUS the latch for the sites whose
    // signature cannot carry a `Fault` — but `Retry` is NOT a fault. It is a
    // CONTROL SIGNAL that exactly one addressee consumes (`exec_atomically`,
    // which reruns the attempt). Latching it turns the signal into a string and
    // strands the transaction: measured as
    // "value-track fault: value-track fault: value-track fault: retry", where
    // each level re-wrapped the previous one's text.
    //
    // So `Retry` travels WITHOUT being latched, and `exec_atomically` reads it
    // from `world.retry_pending` — the flag the `retry` op raises. Keeping the
    // flag AND the `Err` is deliberate: the flag is what the transaction driver
    // checks (its return type cannot carry a `Fault` yet), and the `Err` is
    // what stops the rest of the block from running.
    if let Err(f) = &walk {
        if !matches!(f, Fault::Retry) && world.value_error.is_none() {
            world.value_error = Some(ProcessError::processing(format!("value-track fault: {f}")));
        }
    }
    result
}

/// Force `r` to WHNF and return the head ref. Idempotent via the memo cell.
///
/// The returned ref is a BORROWED view — the memo cell (or the caller's own
/// operand) owns it. A caller that stores it must `copy` it first; a caller
/// that only reads it must not drop it. `drops` is the shared deferred-drop
/// scratch threaded from the value track: forcing runs the body, whose
/// instructions may queue drops.
///
/// Loop semantics (call-by-need): a value that is not a lazy callable is
/// already WHNF. A lazy callable (`Value::Callable { cell: Some(c), .. }`)
/// inspects its memo cell:
/// - `Forced(res)`: memo hit — chase `res` (a result may itself be a thunk).
/// - `Unforced`: mark the cell `Forcing` (the black-hole marker), run the body
///   fragment with the captured env, memoize the result as `Forced(result)`.
///   A body that RE-ENTERS this cell while it is `Forcing` has hit a black
///   hole: the cell now memoizes a bottom slot and the callable is divergent.
/// - `Forcing`: re-entry — the black hole; the cell memoizes a bottom slot.
/// - `Bottom`: a previously-divergent cell; memoize a bottom slot.
///
/// A divergent cell is memoized as `Forced(bottom_slot)` (rather than the bare
/// `Bottom` state) so the bottom is borrowed like every other forced result,
/// the SAME bottom ref is returned on every force, and no slot leaks.
pub(crate) fn force<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    mut r: ArenaRef,
    drops: &mut Vec<ArenaRef>,
) -> ArenaRef {
    // Cells memoized into a `Forced` result during this chase. Re-entering one
    // is a self/mutual-recursion cycle (`a = a`, `a = b; b = a`), which is
    // bottom, not a hang.
    let mut seen_cells: Vec<ArenaRef> = Vec::new();
    loop {
        let v = match world.arena.get(r) {
            Some(v) => v,
            None => return r, // dangling: caller's bug; treat as-is
        };
        // A THUNK is a callable with a memo cell. Its `arg` is the suspended
        // application's argument (part of the record the thunk body reads), so
        // forcing it runs the body WITH that argument — never through the env
        // record, which holds captures only.
        let Value::Callable {
            fragment,
            env,
            arg,
            cell: Some(cell),
        } = v
        else {
            return r; // already WHNF (eager callable, or a non-callable value)
        };
        let (fragment, env, arg, cell) = (*fragment, *env, *arg, *cell);
        let state: Option<Value<T>> = world.arena.get(cell).cloned();
        match state {
            Some(Value::ThunkCell(ThunkState::Forced(res))) => {
                // Cycle guard: a memoized result that re-enters a cell already
                // forced in this chase is a self-referential loop.
                if let Some(Value::Callable { cell: Some(c2), .. }) = world.arena.get(res) {
                    if seen_cells.contains(c2) {
                        return memoize_bottom(ir, world, cell);
                    }
                }
                r = res;
                continue;
            }
            Some(Value::ThunkCell(ThunkState::Bottom)) => {
                // A previously-divergent cell: memoize a bottom slot and
                // return it (borrowed, cell-owned).
                return memoize_bottom(ir, world, cell);
            }
            Some(Value::ThunkCell(ThunkState::Unforced)) => {
                // Mark the cell Forcing (black hole) before dispatching.
                let _ = world.arena.mutate_slot(cell, |v| {
                    if let Value::ThunkCell(st) = v {
                        *st = ThunkState::Forcing;
                    }
                });
                let result: Option<ArenaRef> = match ir.fragments.get(fragment as usize).cloned() {
                    Some(frag) => match arg {
                        Some(a) => run_call(ir, world, &frag, env, Some(a), None, drops),
                        None => run_call(ir, world, &frag, env, None, None, drops),
                    },
                    None => {
                        debug_assert!(false, "thunk body fragment {fragment} does not exist");
                        None
                    }
                };
                let result = match result {
                    Some(r) => r,
                    None => {
                        // The body produced no result because a deeper recursion
                        // already exhausted the arena/pool (latched above) or the
                        // body legitimately yielded nothing — either way this
                        // thunk cannot compute, so it is bottom (a latched
                        // ProcessError surfaces at tick end).
                        latch_exhaustion(ir, world, "thunk body produced no result");
                        // MEMOIZE THE BOTTOM AND STOP. `r = result; continue`
                        // would chase the same divergent computation again: the
                        // latch is set, the body still yields nothing, and the
                        // loop never ends. MEASURED: that shape overflowed the
                        // native stack instead of reporting exhaustion.
                        let bottom = try_alloc_bottom(ir, world).unwrap_or(env);
                        if world.arena.get(cell).is_some() {
                            let _ = world.arena.mutate_slot(cell, |v| {
                                if let Value::ThunkCell(st) = v {
                                    *st = ThunkState::Forced(bottom);
                                }
                            });
                        }
                        return bottom;
                    }
                };
                // Re-entrancy guard: a body that forced ITSELF left a black-
                // hole bottom behind while its cell was Forcing. Such a thunk
                // is divergent — keep the bottom, discard the body result.
                match world.arena.get(cell).cloned() {
                    Some(Value::ThunkCell(ThunkState::Forcing)) => {
                        // Normal completion — unless the body produced a thunk
                        // that re-enters THIS cell (a self-cycle).
                        let cyclic = matches!(
                            world.arena.get(result),
                            Some(Value::Callable { cell: Some(c2), .. })
                                if *c2 == cell || seen_cells.contains(c2)
                        );
                        if cyclic {
                            world.arena.drop_ref(result);
                            return memoize_bottom(ir, world, cell);
                        }
                        seen_cells.push(cell);
                        let _ = world.arena.mutate_slot(cell, |v| {
                            if let Value::ThunkCell(st) = v {
                                *st = ThunkState::Forced(result);
                            }
                        });
                        r = result;
                        continue;
                    }
                    Some(Value::ThunkCell(ThunkState::Forced(b))) => {
                        world.arena.drop_ref(result);
                        r = b;
                        continue;
                    }
                    Some(Value::ThunkCell(ThunkState::Bottom)) => {
                        world.arena.drop_ref(result);
                        return memoize_bottom(ir, world, cell);
                    }
                    _ => {
                        world.arena.drop_ref(result);
                        return r;
                    }
                }
            }
            Some(Value::ThunkCell(ThunkState::Forcing)) => {
                // Black hole re-entry: divergent. Memoize a bottom slot.
                return memoize_bottom(ir, world, cell);
            }
            _ => return r,
        }
    }
}

/// Allocate a bottom slot, memoize it into `cell` as `Forced(bottom)`, and
/// return the bottom ref. The cell owns the bottom (kept alive via
/// `visit_refs`); the returned ref is borrowed by the caller.
fn memoize_bottom<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    cell: ArenaRef,
) -> ArenaRef {
    match try_alloc_bottom(ir, world) {
        Some(b) => {
            let _ = world.arena.mutate_slot(cell, |v| {
                if let Value::ThunkCell(st) = v {
                    *st = ThunkState::Forced(b);
                }
            });
            b
        }
        None => cell, // arena exhausted (build-time budget bug); caller treats as bottom-ish
    }
}

/// Execute a whole-buffer foreign built-in over `Value::Buffer` operands.
///
/// The `ValueCallForeign` arm. UNBOXES the operand into samples (a buffer's
/// own page, or a scalar broadcast), calls `Algorithm::process`, and BOXES the
/// single result into `dst` as one arena value. The algorithm keeps its
/// plain-slice API: everything about how a value becomes samples lives on this
/// side of the call.
///
/// The operand is FORCED first. A foreign arrow is an ordinary function value,
/// so in `Mode::Complete` the register may hold a suspended call
/// (`Value::Callable { cell: Some(_) }`); the unbox below knows only real
/// values. MEASURED before this: `onepole 200.0 (square 0.0 1.0 0.0)` under
/// `ProgramRunner` (which always compiles `Mode::Complete`) faulted with
/// "foreign operand is not a sample value" while the same expression under
/// `Mode::Realtime` ran — the same missing force `apply_callable` already does.
#[allow(clippy::too_many_arguments)]
fn exec_value_foreign<T: Transcendental, const BUF: usize>(
    ir: &Ir,
    world: &mut WorldState<T, BUF>,
    first_dst: usize,
    arg: Option<usize>,
    instance: usize,
    base: usize,
    drops: &mut Vec<crate::arena::ArenaRef>,
) {
    let n = world.block_len;

    // UNBOX the operand BEFORE the algorithm runs: a buffer yields its page
    // (passed directly as a `FixedBuffer` slice — no copy). A scalar at a
    // `FixedBuffer` parameter is a TYPE error, so only `Value::Buffer` reaches
    // this boundary; this is why `Algorithm::process` keeps its plain-slice API.
    //
    // The operand follows the ARGUMENT rule `ValueApply` uses: read its register
    // ONCE, FORCE it (a complete-mode call is suspended, and an algorithm needs
    // real samples), and pass the VALUE on. Nothing is written back to the
    // register — `apply_callable` does not do that either, and parking a copy
    // would spend a call-scratch slot the bound does not expect.
    let mut input_page: Option<rill_core::memory::RegionHandle<T>> = None;
    match arg {
        // NILADIC: a GENERATOR (`Double -> … -> FixedBuffer elem`) has no buffer
        // parameter — its buffers are the RESULT. Nothing to unbox.
        None => {}
        Some(a) => {
            let held = world.value_regs.get(a + base).copied().flatten();
            let operand = held.map(|h| force(ir, world, h, drops));
            match operand.and_then(|r| world.arena.get(r)) {
                Some(Value::Buffer(handle)) => input_page = Some(handle.clone()),
                _ => {
                    world.value_regs[first_dst + base] = None;
                    latch_fault(ir, world, "foreign operand is not a buffer value");
                    return;
                }
            }
        }
    }

    // BOX the result: an algorithm produces ONE buffer of samples, and the
    // boundary turns it into ONE arena value. Whether that page is the input's
    // own (in place) or a fresh one is the algorithm's business, not ours — the
    // runtime only allocates when it must.
    let Some(out_page) = take_buffer_page(ir, world) else {
        world.value_regs[first_dst + base] = None;
        return;
    };
    let mut out_fb = rill_core::buffer::FixedBuffer::<T, BUF>::from_handle(out_page)
        .expect("a buffer page is exactly one FixedBuffer");

    // Feed the algorithm through `FixedBuffer` accessors: the input is the
    // operand's own page, and the output is written DIRECTLY into the result
    // page (no intermediate `scratch_out`).
    let input_fb = input_page.map(|p| {
        rill_core::buffer::FixedBuffer::<T, BUF>::from_handle(p)
            .expect("an input buffer page is exactly one FixedBuffer")
    });
    if let Some(inst) = world.builtins.get_mut(instance).and_then(|s| s.as_mut()) {
        if arg.is_none() {
            out_fb.with_data_mut(|o| {
                let _ = inst.algo.process(None, &mut o[..n]);
            });
        } else if let Some(input_fb) = input_fb.as_ref() {
            input_fb.with_data(|i| {
                out_fb.with_data_mut(|o| {
                    let _ = inst.algo.process(Some(&i[..n]), &mut o[..n]);
                });
            });
        }
    }
    world.value_regs[first_dst + base] =
        alloc_owned(ir, world, Value::Buffer(out_fb.into_handle()));
}

// ---- T-typed whole-buffer ops (block steps) via the vector eDSL ----

fn apply_un_slice<T: Transcendental>(op: UnOp, src: &[T], out: &mut [T]) {
    use rill_core::math::vector::math::{
        abs_slice, cos_slice, exp_slice, ln_slice, sin_slice, sqrt_slice, tan_slice,
    };
    match op {
        UnOp::Neg => {
            for (o, &x) in out.iter_mut().zip(src.iter()) {
                *o = T::ZERO - x;
            }
        }
        UnOp::Abs => abs_slice::<T, 4, ScalarVector4<T>>(src, out),
        UnOp::Sin => sin_slice::<T, 4, ScalarVector4<T>>(src, out),
        UnOp::Cos => cos_slice::<T, 4, ScalarVector4<T>>(src, out),
        UnOp::Tan => tan_slice::<T, 4, ScalarVector4<T>>(src, out),
        UnOp::Sqrt => sqrt_slice::<T, 4, ScalarVector4<T>>(src, out),
        UnOp::Exp => exp_slice::<T, 4, ScalarVector4<T>>(src, out),
        UnOp::Ln => ln_slice::<T, 4, ScalarVector4<T>>(src, out),
        UnOp::Tanh => {
            for (o, &x) in out.iter_mut().zip(src.iter()) {
                *o = x.tanh();
            }
        }
    }
}

fn apply_bin_slice<T: Transcendental>(op: BinArith, a: &[T], b: &[T], out: &mut [T]) {
    use rill_core::math::vector::math::{atan2_slice, max_slice, min_slice};
    use rill_core::math::vector::ops::SlicePair;
    match op {
        BinArith::Add => SlicePair::new(a, b).add_into::<4, ScalarVector4<T>>(out),
        BinArith::Sub => SlicePair::new(a, b).sub_into::<4, ScalarVector4<T>>(out),
        BinArith::Mul => SlicePair::new(a, b).mul_into::<4, ScalarVector4<T>>(out),
        BinArith::Div => SlicePair::new(a, b).div_into::<4, ScalarVector4<T>>(out),
        BinArith::Min => min_slice::<T, 4, ScalarVector4<T>>(a, b, out),
        BinArith::Max => max_slice::<T, 4, ScalarVector4<T>>(a, b, out),
        BinArith::Rem => SlicePair::new(a, b).rem_into::<4, ScalarVector4<T>>(out),
        // The one binary operation the vector layer does not already expose,
        // now a `rill-core` slice function like the others: the operands are
        // loaded a vector at a time and the angle is computed per lane, so the
        // access stays contiguous instead of walking single samples here.
        BinArith::Atan2 => atan2_slice::<T, 4, ScalarVector4<T>>(a, b, out),
    }
}

#[cfg(test)]
mod closure_dispatch_tests {
    use crate::backend::interp::exec_entry;
    use crate::ir::{Atom, FragmentIr, Ir, Lit, Op, Rhs, Stmt, Term, ValueBlock, ValueLayout};
    use crate::program::{WorldConfig, WorldState};

    /// The module id these fixtures stand for. A hand-built `Ir` has no
    /// compilation behind it, so it has no module of its own; the value is a
    /// nameless placeholder that only satisfies `Ir::module`'s type.
    const TEST_MODULE: crate::types::ty::ModuleId = 0;

    #[test]
    fn call_dispatch_runs_fragment() {
        // env reg 0 holds a Void cell (dummy env); MakeClosure binds it; the
        // fragment computes const int 7; CallFunc copies the result to the
        // output register.
        let __decls = crate::backend::interp::entry_decl(
            "main",
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Prim {
                            op: Op::BindCell,
                            args: vec![],
                        },
                    },
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Closure {
                            fragment: 0 as u32,
                            captures: vec![],
                            lazy: false,
                        },
                    },
                    Stmt::Let {
                        dst: Some(2),
                        rhs: Rhs::Prim {
                            op: Op::Apply { lazy: false },
                            args: vec![Atom::Reg(1)],
                        },
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            3,
        )
        .0;
        let ir = Ir {
            module: TEST_MODULE,
            names: Default::default(),
            state: Default::default(),
            builtins: Vec::new(),
            params: Vec::new(),
            decls: __decls,
            exports: vec!["main".to_string()],
            num_value_regs: 3,
            max_call_regs: 2,
            value_state: ValueLayout {
                capacity: 16,
                buffer_budget: 0,
            },
            num_buffers: 0,

            dicts: Vec::new(),
            dict_gaps: Vec::new(),
            fragments: vec![std::sync::Arc::new(FragmentIr::blocks_from(
                vec![ValueBlock {
                    instrs: vec![Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Int(7))),
                    }],
                    term: Term::Halt,
                    ..Default::default()
                }],
                0,
                FragmentIr::test_ty(),
                1,
                0,
            ))],
            array_hole_frag: None,
        };
        let mut world = WorldState::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).unwrap();
        exec_entry(&ir, &mut world, "main").unwrap();
        let v = world.result().unwrap();
        assert_eq!(
            world.arena().get(v).unwrap(),
            &crate::arena::Value::IntHash(7)
        );
    }

    #[test]
    fn lazy_call_forces_a_thunk_callee() {
        // A `ValueCallLazy` whose callee register holds a THUNK (a `ValueMakeClosure` (lazy)
        // binding, as produced by a lowering-inlined `let` or a recursive CAF)
        // must force the callee and apply it. The callee thunk's fragment 0
        // returns an EAGER closure over fragment 1, which echoes its argument;
        // register 3 is that argument (9).
        let ir = Ir {
            module: TEST_MODULE,
            names: Default::default(),
            state: Default::default(),
            builtins: Vec::new(),
            params: Vec::new(),
            decls: crate::backend::interp::entry_decl(
                "main",
                vec![ValueBlock {
                    instrs: vec![
                        // Dummy `Void` cell as the thunk's capture environment (the
                        // same shape `emit_env_snapshot` uses when nothing is
                        // captured).
                        Stmt::Let {
                            dst: Some(0),
                            rhs: Rhs::Prim {
                                op: Op::BindCell,
                                args: vec![],
                            },
                        },
                        Stmt::Let {
                            dst: Some(1),
                            rhs: Rhs::Closure {
                                fragment: 0 as u32,
                                captures: vec![],
                                lazy: true,
                            },
                        },
                        Stmt::Let {
                            dst: Some(3),
                            rhs: Rhs::Atom(Atom::Lit(Lit::Int(9))),
                        },
                        Stmt::Let {
                            dst: Some(2),
                            rhs: Rhs::Prim {
                                op: Op::Apply { lazy: true },
                                args: vec![Atom::Reg(1), Atom::Reg(3)],
                            },
                        },
                    ],
                    term: Term::Halt,
                    ..Default::default()
                }],
                4,
            )
            .0,
            exports: vec!["main".to_string()],
            num_value_regs: 4,
            max_call_regs: 2,
            value_state: ValueLayout {
                capacity: 16,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dicts: Vec::new(),
            dict_gaps: Vec::new(),
            fragments: vec![
                // Thunk body: return an eager closure over fragment 1.
                std::sync::Arc::new(FragmentIr::blocks_from(
                    vec![ValueBlock {
                        instrs: vec![
                            Stmt::Let {
                                dst: Some(0),
                                rhs: Rhs::Prim {
                                    op: Op::BindCell,
                                    args: vec![],
                                },
                            },
                            Stmt::Let {
                                dst: Some(1),
                                rhs: Rhs::Closure {
                                    fragment: 1 as u32,
                                    captures: vec![],
                                    lazy: false,
                                },
                            },
                        ],
                        term: Term::Halt,
                        ..Default::default()
                    }],
                    0,
                    FragmentIr::test_ty(),
                    2,
                    0,
                )),
                // Applied body: echo the single argument (register 0).
                std::sync::Arc::new(FragmentIr::blocks_from(
                    vec![ValueBlock {
                        instrs: vec![],
                        term: Term::Halt,
                        ..Default::default()
                    }],
                    0,
                    FragmentIr::test_ty(),
                    1,
                    0,
                )),
            ],
            array_hole_frag: None,
        };
        let mut world = WorldState::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).unwrap();
        exec_entry(&ir, &mut world, "main").unwrap();
        let v = world.result().expect("the lazy call must produce a value");
        assert_eq!(
            world.arena().get(v).unwrap(),
            &crate::arena::Value::IntHash(9)
        );
    }
}

#[cfg(test)]
mod value_track_tests {
    use super::*;

    /// `Ir::module` for a hand-built fixture: no compilation produced it, so the
    /// id only satisfies the field's type.
    const TEST_MODULE: crate::types::ty::ModuleId = 0;
    use crate::ir::{Atom, Ir, Lit, Op, Rhs, StateLayout, Stmt, Term, ValueBlock, ValueLayout};
    use crate::program::WorldConfig;

    fn prog_with(
        value_blocks: Vec<ValueBlock>,
        entry: usize,
        num_value_regs: usize,
    ) -> (Ir, WorldState<f32, 256>) {
        let decls = vec![crate::ir::DeclIr {
            name: "main".to_string(),
            ty: unnamed_ty(),
            fragment: Some(crate::ir::FragmentIr::blocks_from(
                value_blocks,
                entry,
                FragmentIr::test_ty(),
                num_value_regs,
                0,
            )),
        }];
        let ir = Ir {
            module: TEST_MODULE,
            names: Default::default(),
            decls,
            exports: vec!["main".to_string()],
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: Vec::new(),
            num_value_regs,
            fragments: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 16,
                buffer_budget: 64,
            },
            num_buffers: 0,

            dicts: Vec::new(),
            dict_gaps: Vec::new(),
        };
        let mut world = WorldState::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).unwrap();
        (ir, world)
    }

    #[test]
    fn const_int_and_const_float_run_per_tick() {
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Int(42))),
                    },
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(1.5))),
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            2,
        );
        // Drive the value track directly (the full tick additionally clears
        // the per-tick registers at the end) so the registers and arena can be
        // inspected mid-tick.
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        assert_eq!(world.value_regs[0], Some(0));
        let slot0 = world.arena.get(0).unwrap().clone();
        assert_eq!(slot0, crate::arena::Value::IntHash(42));
        let slot1 = world.arena.get(1).unwrap().clone();
        assert_eq!(slot1, crate::arena::Value::DoubleHash(1.5));
    }

    #[test]
    fn a_cell_binds_reads_and_writes() {
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Int(7))),
                    },
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Prim {
                            op: Op::BindCell,
                            args: vec![],
                        },
                    },
                    Stmt::Let {
                        dst: None,
                        rhs: Rhs::Prim {
                            op: Op::WriteCell { cell: 1 },
                            args: vec![Atom::Reg(0)],
                        },
                    },
                    Stmt::Let {
                        dst: Some(2),
                        rhs: Rhs::Prim {
                            op: Op::ReadCell(1),
                            args: vec![],
                        },
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            3,
        );
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        let cell = world.value_regs[1].unwrap();
        let val = world.arena.get(cell).unwrap();
        assert_eq!(val, &crate::arena::Value::IntHash(7));
        let read = world.value_regs[2].unwrap();
        assert_eq!(
            world.arena.get(read).unwrap(),
            &crate::arena::Value::IntHash(7)
        );
    }

    #[test]
    fn effect_closure_with_unbound_operand_is_a_latched_fault() {
        // Neither operand register is bound. The effect closure must NOT be
        // built from the remaining operands: `exec_effect` reads the
        // captured fields positionally, so a shortened record would turn the
        // stored value into the cell handle. The op yields no value and latches
        // a (user-facing) fault instead.
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![Stmt::Let {
                    dst: Some(1),
                    rhs: Rhs::Prim {
                        op: Op::Effect(crate::ir::ValueEffectOp::WriteStRef),
                        args: vec![Atom::Reg(0), Atom::Reg(0)],
                    },
                }],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            2,
        );
        let err = run_entry_blocks_for_tests(&ir, &mut world)
            .expect_err("an unbound operand must latch a fault");
        assert!(
            format!("{err}").contains("unbound operand"),
            "expected the effect-fault message, got: {err}"
        );
        assert_eq!(world.value_regs[1], None, "the effect must yield no value");
    }

    #[test]
    fn value_regs_are_cleared_per_run() {
        // Value registers are per-run scratch: after a run they must be
        // cleared and their refs released, so a repeated-run value program
        // cannot exhaust the fixed arena (one leaked slot per register per
        // run). The run's result is captured into `world.main` (a fresh owner
        // held across runs), so exactly one slot stays live.
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Int(42))),
                    },
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(1.5))),
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            2,
        );
        exec_entry(&ir, &mut world, "main").unwrap();
        assert_eq!(world.value_regs[0], None);
        assert_eq!(world.value_regs[1], None);
        assert_eq!(
            world.arena.live(),
            1,
            "only the captured result survives the run"
        );
        exec_entry(&ir, &mut world, "main").unwrap();
        assert_eq!(world.arena.live(), 1, "second run leaks nothing");
    }

    /// The `Double#` payload of a value register's LIFTED `Double`.
    ///
    /// `data Double = D# Double#`, so a value-track arithmetic result is
    /// `Sum(D#, [Double#])` — the payload is one projection down.
    fn reg_double(world: &WorldState<f32, 256>, reg: usize) -> f64 {
        let v = world.arena.get(world.value_regs[reg].unwrap()).unwrap();
        match v {
            Value::DoubleHash(f) => *f,
            Value::Sum(_, fields) => match world.arena.get(fields[0]).unwrap() {
                Value::DoubleHash(f) => *f,
                other => panic!("expected a Double# payload, got {other:?}"),
            },
            other => panic!("expected a Double, got {other:?}"),
        }
    }

    #[test]
    fn value_arith_computes_float_result() {
        // Int and Double operands widen to f64; the result is always Double.
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(3.0))),
                    },
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(2.0))),
                    },
                    Stmt::Let {
                        dst: Some(2),
                        rhs: Rhs::Prim {
                            op: Op::Builtin(ValueBuiltinOp::AddDouble),
                            args: vec![Atom::Reg(0), Atom::Reg(1)],
                        },
                    },
                    Stmt::Let {
                        dst: Some(3),
                        rhs: Rhs::Prim {
                            op: Op::Builtin(ValueBuiltinOp::MulDouble),
                            args: vec![Atom::Reg(1), Atom::Reg(2)],
                        },
                    },
                    Stmt::Let {
                        dst: Some(4),
                        rhs: Rhs::Prim {
                            op: Op::Builtin(ValueBuiltinOp::DivDouble),
                            args: vec![Atom::Reg(3), Atom::Reg(1)],
                        },
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            5,
        );
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        let get = |r: usize| {
            world
                .arena
                .get(world.value_regs[r].unwrap())
                .unwrap()
                .clone()
        };
        assert_eq!(reg_double(&world, 2), 5.0, "3 + 2.0");
        assert_eq!(reg_double(&world, 3), 10.0, "2.0 * 5.0");
        assert_eq!(reg_double(&world, 4), 5.0, "10.0 / 2.0");
    }

    #[test]
    fn array_alloc_copy_recounts_bounds_and_elems() {
        // RC round-trip for the `Value::Array` arms: a copied array slot must
        // own an independent claim on its bounds ref AND on every element ref.
        // Dropping that slot must release exactly those claims — the original
        // array's own ownership is untouched.
        let (ir, mut world) = prog_with(vec![], 0, 0);
        let lo = world.arena.alloc(Value::IntHash(0)).unwrap();
        let hi = world.arena.alloc(Value::IntHash(2)).unwrap();
        let bounds = world.arena.alloc(Value::Sum(0, vec![lo, hi])).unwrap();
        let e0 = world.arena.alloc(Value::IntHash(10)).unwrap();
        let e1 = world.arena.alloc(Value::IntHash(20)).unwrap();
        let arr = world
            .arena
            .alloc(Value::Array {
                bounds,
                elems: vec![e0, e1],
            })
            .unwrap();

        // Baseline: each child is owned exactly once, by the array.
        assert_eq!(world.arena.rc(bounds), 1);
        assert_eq!(world.arena.rc(e0), 1);
        assert_eq!(world.arena.rc(e1), 1);

        let value = world.arena.get(arr).unwrap().clone();
        let copy = alloc_copy(&ir, &mut world, &value).unwrap();
        assert_eq!(world.arena.rc(bounds), 2, "the copy claims the bounds ref");
        assert_eq!(world.arena.rc(e0), 2, "the copy claims element 0");
        assert_eq!(world.arena.rc(e1), 2, "the copy claims element 1");

        world.arena.drop_ref(copy);
        assert_eq!(world.arena.rc(bounds), 1, "the bounds claim is released");
        assert_eq!(world.arena.rc(e0), 1, "element 0's claim is released");
        assert_eq!(world.arena.rc(e1), 1, "element 1's claim is released");
    }

    #[test]
    fn st_cell_kind_mismatch_faults_instead_of_silently_dropping() {
        // Defensive paths: typed rill-lang code cannot pass an `STArray` handle
        // to an `STRef` operation (or the reverse) — the static types differ —
        // and a released cell is unreachable too. Both are still reachable from
        // the interpreter (a handle is a plain `Value::Opaque` id), so each must
        // LATCH a fault and keep the refcount balanced rather than quietly drop
        // the operand.
        let (ir, mut world) = prog_with(vec![], 0, 0);
        let bounds = world.arena.alloc(Value::IntHash(0)).unwrap();
        let e0 = world.arena.alloc(Value::IntHash(10)).unwrap();
        let e1 = world.arena.alloc(Value::IntHash(20)).unwrap();
        let e2 = world.arena.alloc(Value::IntHash(30)).unwrap();
        // Each cell owns one claim per ref it holds: the STArray owns `e0`/`e1`,
        // the STRef cell owns `e2`. Every value also keeps the test's own claim,
        // so the baseline rc is 2 throughout.
        _ = world.arena.copy(e0);
        _ = world.arena.copy(e1);
        _ = world.arena.copy(e2);
        world.st_cells.push(Some(StCell::Array {
            bounds,
            elems: vec![e0, e1],
        }));
        world.st_cells.push(Some(StCell::Ref(e2)));
        assert_eq!(world.arena.rc(e0), 2);

        // Hand the store a FRESH claim (`copy`), which is what a lowering-side
        // operand owns: a rejected store must release exactly that claim.
        let operand = world.arena.copy(e0).unwrap();
        st_ref_cell_store(&ir, &mut world, 0, operand);
        assert_eq!(
            format!("{}", world.value_error.as_ref().unwrap()),
            "Processing error: value-track fault: STRef operation on an STArray handle"
        );
        assert_eq!(
            world.arena.rc(e0),
            2,
            "the rejected operand's own claim is released; the cell keeps its own"
        );

        // STArray operations onto an STRef cell: the KIND is named, not reported
        // as a released cell.
        world.value_error = None;
        assert!(st_array_len(&ir, &mut world, 1).is_none());
        assert_eq!(
            format!("{}", world.value_error.as_ref().unwrap()),
            "Processing error: value-track fault: STArray operation on an STRef handle"
        );
        world.value_error = None;
        assert!(st_array_elem(&ir, &mut world, 1, 0).is_none());
        assert_eq!(
            format!("{}", world.value_error.as_ref().unwrap()),
            "Processing error: value-track fault: STArray operation on an STRef handle"
        );
        world.value_error = None;
        let operand = world.arena.copy(e0).unwrap();
        st_array_elem_store(&ir, &mut world, 1, 0, operand);
        assert_eq!(
            format!("{}", world.value_error.as_ref().unwrap()),
            "Processing error: value-track fault: STArray operation on an STRef handle"
        );
        assert_eq!(
            world.arena.rc(e0),
            2,
            "the rejected operand is released once"
        );

        // A live STArray cell with an out-of-range position is its own cause.
        world.value_error = None;
        let operand = world.arena.copy(e0).unwrap();
        st_array_elem_store(&ir, &mut world, 0, 5, operand);
        assert_eq!(
            format!("{}", world.value_error.as_ref().unwrap()),
            "Processing error: value-track fault: STArray element store: offset out of range"
        );

        // A RELEASED cell is reported distinctly, on both families.
        world.value_error = None;
        let operand = world.arena.copy(e0).unwrap();
        st_ref_cell_store(&ir, &mut world, 99, operand);
        assert_eq!(
            format!("{}", world.value_error.as_ref().unwrap()),
            "Processing error: value-track fault: STRef store on a released cell"
        );
        world.value_error = None;
        let operand = world.arena.copy(e0).unwrap();
        st_array_elem_store(&ir, &mut world, 99, 0, operand);
        assert_eq!(
            format!("{}", world.value_error.as_ref().unwrap()),
            "Processing error: value-track fault: STArray element store on a released cell"
        );
        assert_eq!(
            world.arena.rc(e0),
            2,
            "every rejected store dropped its own operand claim"
        );
    }

    #[test]
    fn forced_i64_accepts_int_and_integral_float_only() {
        // `forced_i64` is the flat-size/offset reader. An `Int` slot is the
        // normal case; the documented wart is that a NEGATED literal arrives as
        // a Double on the value track, so an INTEGRAL float is accepted. A
        // fractional float must be REFUSED instead of truncating `1.5` to index
        // 1 — silently addressing the wrong element.
        let (ir, mut world) = prog_with(vec![], 0, 0);
        let int = world.arena.alloc(Value::IntHash(3)).unwrap();
        let integral = world.arena.alloc(Value::DoubleHash(2.0)).unwrap();
        let negative = world.arena.alloc(Value::DoubleHash(-1.0)).unwrap();
        let fractional = world.arena.alloc(Value::DoubleHash(1.5)).unwrap();
        let text = world.arena.alloc(Value::String("nope".into())).unwrap();

        let mut drops = Vec::new();
        assert_eq!(forced_i64(&ir, &mut world, int, &mut drops), Some(3));
        // A `Double` is NOT an integer. Measured on GHC 9.10.3 this is
        // impossible for a well-typed program: `Ix.index :: (a,a) -> a -> Int`
        // and `Ix.rangeSize :: (a,a) -> Int` return `Int`, so an offset is never
        // a `Double` — reaching here is a lowering defect, and the reader says
        // "no value" rather than truncating (`1.5` would address the wrong cell).
        assert_eq!(forced_i64(&ir, &mut world, integral, &mut drops), None);
        assert_eq!(forced_i64(&ir, &mut world, negative, &mut drops), None);
        assert_eq!(
            forced_i64(&ir, &mut world, fractional, &mut drops),
            None,
            "a fractional flat offset must not be truncated"
        );
        assert_eq!(forced_i64(&ir, &mut world, text, &mut drops), None);
    }

    #[test]
    fn value_arith_reassignment_drops_old_occupant() {
        // dst 0 is reused: the previous Int(42) ref must be released (deferred
        // drop), not leaked — the arena holds exactly the two live slots.
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(42.0))),
                    },
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(2.0))),
                    },
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Prim {
                            op: Op::Builtin(ValueBuiltinOp::MulDouble),
                            args: vec![Atom::Reg(0), Atom::Reg(1)],
                        },
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            2,
        );
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        // `data Double = D# Double#`: an arithmetic RESULT is a constructor
        // application, so the number is one projection down.
        let produced = world.arena.get(world.value_regs[0].unwrap()).unwrap();
        assert_eq!(reg_double(&world, 0), 84.0, "got {produced:?}");
        // TWO live values: `2.0 :: Double` is `D# 2.0##` — a payload slot plus
        // the constructor that wraps it (GHC's `D# 2.0##`, measured) — and the
        // reassigned register holds the `84.0` sum with its own payload. The old
        // `I# 42#` was RELEASED: its two slots are gone, which is what this
        // asserts (a leak would leave four).
        assert_eq!(world.arena.live(), 3, "old dst occupant must be dropped");
    }

    #[test]
    fn value_project_reads_a_payload_and_shares_it() {
        // Sum(0, [7]) projected at field 0: the dst reg receives a shared ref to
        // the payload (rc++), so both the sum and the dst reg own it. This is the
        // instruction that replaced the removed payload-extracting match: the
        // construct's tag is not re-tested, only the field is read.
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Int(7))),
                    },
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Con {
                            tag: 0,
                            fields: vec![Atom::Reg(0)],
                        },
                    },
                    Stmt::Let {
                        dst: Some(2),
                        rhs: Rhs::Prim {
                            op: Op::Project(0),
                            args: vec![Atom::Reg(1)],
                        },
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            3,
        );
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        let payload = world.value_regs[2].unwrap();
        assert_eq!(
            world.arena.get(payload).unwrap(),
            &crate::arena::Value::IntHash(7)
        );
        let sum = world.value_regs[1].unwrap();
        assert_eq!(world.arena.rc(sum), 1);
        assert_eq!(
            world.arena.rc(payload),
            3,
            "const reg + sum payload + projection dst each own it"
        );
    }

    #[test]
    fn trampoline_branch_and_move() {
        // A 5-block CFG: block 0 constructs `True` and two floats, moves the
        // then-path value into reg 3, then Branches on the `Bool`. Block 1 (the
        // `then` target) moves the else-path value into the out reg 4 and
        // falls through to Halt; block 2 (the `els` target) would overwrite
        // reg 4 with 999.0 if the branch dispatched wrongly. Block 3 is the
        // Halt block; block 4 is a SENTINEL after it that writes reg 5 —
        // reaching it means Halt was ignored (fall-off past the terminator),
        // so reg 5 must stay `None` after the tick.
        let (ir, mut world) = prog_with(
            vec![
                ValueBlock {
                    instrs: vec![
                        Stmt::Let {
                            dst: Some(0),
                            rhs: Rhs::Con {
                                tag: crate::arena::BOOL_TRUE_TAG,
                                fields: vec![],
                            },
                        },
                        Stmt::Let {
                            dst: Some(1),
                            rhs: Rhs::Atom(Atom::Lit(Lit::Double(1.0))),
                        },
                        Stmt::Let {
                            dst: Some(2),
                            rhs: Rhs::Atom(Atom::Lit(Lit::Double(0.0))),
                        },
                        Stmt::Let {
                            dst: Some(3),
                            rhs: Rhs::Prim {
                                op: Op::Move,
                                args: vec![Atom::Reg(1)],
                            },
                        },
                    ],
                    term: Term::Case {
                        scrut: Atom::Reg(0),
                        alts: vec![
                            Alt {
                                tag: Some(crate::arena::BOOL_TRUE_TAG),
                                target: 1,
                            },
                            Alt {
                                tag: None,
                                target: 2,
                            },
                        ],
                    },
                    ..Default::default()
                },
                ValueBlock {
                    instrs: vec![Stmt::Let {
                        dst: Some(4),
                        rhs: Rhs::Prim {
                            op: Op::Move,
                            args: vec![Atom::Reg(2)],
                        },
                    }],
                    term: Term::Jump(3),
                    ..Default::default()
                },
                ValueBlock {
                    instrs: vec![Stmt::Let {
                        dst: Some(4),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(999.0))),
                    }],
                    term: Term::Jump(3),
                    ..Default::default()
                },
                ValueBlock {
                    instrs: vec![],
                    term: Term::Halt,
                    ..Default::default()
                },
                // Sentinel: must never run.
                ValueBlock {
                    instrs: vec![Stmt::Let {
                        dst: Some(5),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(777.0))),
                    }],
                    term: Term::Halt,
                    ..Default::default()
                },
            ],
            0,
            6,
        );
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        assert_eq!(
            world.value_regs[1], None,
            "ValueMove cleared the source reg"
        );
        assert_eq!(
            world.value_regs[2], None,
            "ValueMove cleared the source reg"
        );
        assert_eq!(
            world.arena.get(world.value_regs[3].unwrap()).unwrap(),
            &crate::arena::Value::DoubleHash(1.0),
            "block 0's move landed the then-path value"
        );
        assert_eq!(
            world.arena.get(world.value_regs[4].unwrap()).unwrap(),
            &crate::arena::Value::DoubleHash(0.0),
            "the Branch selected the then block, not the else (999.0)"
        );
        assert_eq!(
            world.value_regs[5], None,
            "the sentinel block after Halt must never execute"
        );
    }

    #[test]
    fn trampoline_branch_false_takes_els() {
        // A `Branch` with a `False` condition must run the `els` block,
        // not the `then` block: block 0 constructs `False`; block 1 (`then`)
        // would write 999.0 into reg 3, block 2 (`els`) writes 0.0. The sentinel
        // block after Halt must stay `None` (reg 4).
        let (ir, mut world) = prog_with(
            vec![
                ValueBlock {
                    instrs: vec![
                        Stmt::Let {
                            dst: Some(0),
                            rhs: Rhs::Con {
                                tag: crate::arena::BOOL_FALSE_TAG,
                                fields: vec![],
                            },
                        },
                        Stmt::Let {
                            dst: Some(1),
                            rhs: Rhs::Atom(Atom::Lit(Lit::Double(1.0))),
                        },
                        Stmt::Let {
                            dst: Some(2),
                            rhs: Rhs::Atom(Atom::Lit(Lit::Double(0.0))),
                        },
                    ],
                    term: Term::Case {
                        scrut: Atom::Reg(0),
                        alts: vec![
                            Alt {
                                tag: Some(crate::arena::BOOL_TRUE_TAG),
                                target: 1,
                            },
                            Alt {
                                tag: None,
                                target: 2,
                            },
                        ],
                    },
                    ..Default::default()
                },
                ValueBlock {
                    instrs: vec![Stmt::Let {
                        dst: Some(3),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(999.0))),
                    }],
                    term: Term::Jump(3),
                    ..Default::default()
                },
                ValueBlock {
                    instrs: vec![Stmt::Let {
                        dst: Some(3),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(0.0))),
                    }],
                    term: Term::Jump(3),
                    ..Default::default()
                },
                ValueBlock {
                    instrs: vec![],
                    term: Term::Halt,
                    ..Default::default()
                },
                // Sentinel: must never run.
                ValueBlock {
                    instrs: vec![Stmt::Let {
                        dst: Some(4),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(777.0))),
                    }],
                    term: Term::Halt,
                    ..Default::default()
                },
            ],
            0,
            5,
        );
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        assert_eq!(
            world.arena.get(world.value_regs[3].unwrap()).unwrap(),
            &crate::arena::Value::DoubleHash(0.0),
            "the false Branch ran the els block, not the then (999.0)"
        );
        assert_eq!(
            world.value_regs[4], None,
            "the sentinel block after Halt must never execute"
        );
    }
}

#[cfg(test)]
mod value_cmp_tests {
    use super::*;

    #[test]
    fn value_cmp_orders_structural() {
        use crate::arena::{Arena, Value};
        let mut a: Arena<Value<f32>> = Arena::with_capacity(16);
        let r1 = a.alloc(Value::DoubleHash(1.0)).unwrap();
        let r2 = a.alloc(Value::DoubleHash(2.0)).unwrap();
        assert!(value_cmp(&a, r1, r2) < 0);
        assert_eq!(value_cmp(&a, r1, r1), 0);
        assert!(value_cmp(&a, r2, r1) > 0);
        let s1 = a.alloc(Value::String("a".into())).unwrap();
        let s2 = a.alloc(Value::String("b".into())).unwrap();
        assert!(value_cmp(&a, s1, s2) < 0);
        // A boolean is a `Sum`, so it sorts with the constructor values (rank
        // order, not a `Bool`-specific place in the table).
        let b = a.alloc(Value::bool(true)).unwrap();
        assert_eq!(value_cmp(&a, b, b), 0);
        assert!(
            value_cmp(&a, b, r1) > 0,
            "a Sum sorts after a scalar by kind rank"
        );
        let f = a.alloc(Value::bool(false)).unwrap();
        assert!(
            value_cmp(&a, f, b) < 0,
            "False (tag 0) sorts before True (tag 1)"
        );
    }

    fn int_list(a: &mut Arena<Value<f32>>, len: usize) -> ArenaRef {
        // A list is a `Cons` chain ending in `Nil` — the only representation.
        let mut tail = a.alloc(Value::Nil).unwrap();
        for _ in 0..len {
            let head = a.alloc(Value::IntHash(0)).unwrap();
            tail = a.alloc(Value::Cons(head, tail)).unwrap();
        }
        tail
    }

    #[test]
    fn value_cmp_orders_containers() {
        use crate::arena::{Arena, Value};
        let mut a: Arena<Value<f32>> = Arena::with_capacity(32);
        let f1 = a.alloc(Value::DoubleHash(1.0)).unwrap();
        let f2 = a.alloc(Value::DoubleHash(2.0)).unwrap();

        // Sum: constructor index first, then payload.
        let s_1_1 = a.alloc(Value::Sum(0, vec![f1])).unwrap();
        let s_1_2 = a.alloc(Value::Sum(0, vec![f2])).unwrap();
        let s_2_0 = a.alloc(Value::Sum(1, vec![])).unwrap();
        assert!(value_cmp(&a, s_1_1, s_1_2) < 0, "same ctor, payload orders");
        assert!(
            value_cmp(&a, s_1_2, s_2_0) < 0,
            "ctor index dominates payload"
        );

        // Record: field order.
        let r1 = a.alloc(Value::Sum(0, vec![f1])).unwrap();
        let r2 = a.alloc(Value::Sum(0, vec![f2])).unwrap();
        assert!(value_cmp(&a, r1, r2) < 0, "record field order");

        // List: lexicographic, shorter is less when prefixes match.
        let nil = a.alloc(Value::Nil).unwrap();
        let l1 = a.alloc(Value::Cons(f1, nil)).unwrap();
        let l2_tail = a.alloc(Value::Cons(f2, nil)).unwrap();
        let l12 = a.alloc(Value::Cons(f1, l2_tail)).unwrap();
        assert!(
            value_cmp(&a, l1, l12) < 0,
            "list lexicographic, shorter first"
        );

        // Map: key equal, value differs; then key differs.
        let ka = a.alloc(Value::String("a".into())).unwrap();
        let kb = a.alloc(Value::String("b".into())).unwrap();
        let m_a1 = a
            .alloc(Value::Map {
                pairs: vec![(ka, f1)],
            })
            .unwrap();
        let m_a2 = a
            .alloc(Value::Map {
                pairs: vec![(ka, f2)],
            })
            .unwrap();
        let m_b1 = a
            .alloc(Value::Map {
                pairs: vec![(kb, f1)],
            })
            .unwrap();
        assert!(value_cmp(&a, m_a1, m_a2) < 0, "map value differs");
        assert!(value_cmp(&a, m_a1, m_b1) < 0, "map key differs");
    }

    #[test]
    fn value_cmp_length_tiebreak_survives_large_containers() {
        use crate::arena::Arena;
        // 200 identical elements compare equal across two lists; a 201-element
        // list with the same prefix orders after. The length tiebreak must not
        // wrap at i8 (127+ elements would otherwise invert the order).
        // A list is a `Cons` chain now, so each element costs one arena slot
        // (plus one `Nil` per list) instead of one slot for the whole list.
        let mut a: Arena<Value<f32>> = Arena::with_capacity(2048);
        let l200a = int_list(&mut a, 200);
        let l200b = int_list(&mut a, 200);
        let l201 = int_list(&mut a, 201);
        assert_eq!(
            value_cmp(&a, l200a, l200b),
            0,
            "identical prefixes, equal length"
        );
        assert!(
            value_cmp(&a, l200a, l201) < 0,
            "200-elem list sorts before 201-elem"
        );
        assert!(
            value_cmp(&a, l201, l200a) > 0,
            "201-elem list sorts after 200-elem"
        );

        // The wrap that motivated the fix: 127 must not order above 128/200.
        let l127 = int_list(&mut a, 127);
        let l128 = int_list(&mut a, 128);
        assert!(
            value_cmp(&a, l127, l128) < 0,
            "127 < 128 across the i8 wrap"
        );
        assert!(
            value_cmp(&a, l127, l200a) < 0,
            "127 < 200 across the i8 wrap"
        );
    }
}

#[cfg(test)]
mod lazy_track_tests {
    use super::*;

    /// `Ir::module` for a hand-built fixture: no compilation produced it, so the
    /// id only satisfies the field's type.
    const TEST_MODULE: crate::types::ty::ModuleId = 0;
    use crate::arena::{ArenaRef, ThunkState, Value};
    use crate::ir::{
        Atom, FragmentIr, Ir, Lit, Op, Rhs, StateLayout, Stmt, Term, ValueBlock, ValueLayout,
    };
    use crate::program::WorldConfig;
    use std::sync::Arc;

    /// The `Double#` payload of a value register's LIFTED `Double`.
    ///
    /// `data Double = D# Double#`, so a value-track arithmetic result is
    /// `Sum(D#, [Double#])` — the payload is one projection down.
    fn reg_double(world: &WorldState<f32, 256>, reg: usize) -> f64 {
        let v = world.arena.get(world.value_regs[reg].unwrap()).unwrap();
        match v {
            Value::DoubleHash(f) => *f,
            Value::Sum(_, fields) => match world.arena.get(fields[0]).unwrap() {
                Value::DoubleHash(f) => *f,
                other => panic!("expected a Double# payload, got {other:?}"),
            },
            other => panic!("expected a Double, got {other:?}"),
        }
    }

    /// The shared thunk-body fragment: computes `ValueConstInt { value: 7 }`.
    /// A thunk body is a closure with no argument registers — the env IS the
    /// captured frame (no captures, one value out).
    fn const7_fragment() -> Arc<FragmentIr> {
        Arc::new(FragmentIr::blocks_from(
            vec![ValueBlock {
                instrs: vec![Stmt::Let {
                    dst: Some(0),
                    rhs: Rhs::Atom(Atom::Lit(Lit::Int(7))),
                }],
                // The body's result is named on its terminator; a fragment that
                // leaves `None` here yields no value, and its callers fault.
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            FragmentIr::test_ty(),
            1,
            0,
        ))
    }

    fn prog_with(
        value_blocks: Vec<ValueBlock>,
        num_value_regs: usize,
        // Historical `result_reg` argument. A body's result now travels on its
        // `Halt` terminator, so the value is unused; the parameter stays so the
        // tests that passed a register keep reading as "this body yields this
        // register" while the walk gets it from the terminator itself.
        _legacy_result_reg: usize,
        fragments: Vec<Arc<FragmentIr>>,
    ) -> (Ir, WorldState<f32, 256>) {
        let (decls, exports) =
            crate::backend::interp::entry_decl("main", value_blocks, num_value_regs);
        let ir = Ir {
            module: TEST_MODULE,
            names: Default::default(),
            decls,
            exports,
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: Vec::new(),
            num_value_regs,
            fragments,
            array_hole_frag: None,
            max_call_regs: 8,
            value_state: ValueLayout {
                capacity: 64,
                buffer_budget: 64,
            },
            num_buffers: 0,

            dicts: Vec::new(),
            dict_gaps: Vec::new(),
        };
        let mut world = WorldState::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).unwrap();
        (ir, world)
    }

    fn empty_env(_ir: &Ir, world: &mut WorldState<f32, 256>) -> ArenaRef {
        world.arena.alloc(Value::Sum(0, vec![])).unwrap()
    }

    fn alloc_thunk(
        ir: &Ir,
        world: &mut WorldState<f32, 256>,
        state: ThunkState,
    ) -> (ArenaRef, ArenaRef) {
        let env = empty_env(ir, world);
        let cell = world.arena.alloc(Value::ThunkCell(state)).unwrap();
        let t = world
            .arena
            .alloc(Value::Callable {
                fragment: 0,
                env,
                arg: None,
                cell: Some(cell),
            })
            .unwrap();
        (t, cell)
    }

    #[test]
    fn force_unforced_thunk_runs_and_memoizes() {
        // Force an Unforced thunk whose body produces Int(7): the first force
        // runs the body and memoizes the result in the cell; the second force
        // returns the SAME head ref without re-running the body.
        let (ir, mut world) = prog_with(Vec::new(), 2, 0, vec![const7_fragment()]);
        let (t, cell) = alloc_thunk(&ir, &mut world, ThunkState::Unforced);
        let mut drops = Vec::new();
        let r1 = force(&ir, &mut world, t, &mut drops);
        let r2 = force(&ir, &mut world, t, &mut drops);
        assert_eq!(r1, r2, "memoization: both forces return the same head ref");
        assert_eq!(world.arena.get(r1).unwrap(), &Value::IntHash(7));
        assert_eq!(
            world.arena.get(cell).unwrap(),
            &Value::ThunkCell(ThunkState::Forced(r1)),
            "the body ran exactly once and the cell memoized its result"
        );
    }

    #[test]
    fn force_black_hole_is_bottom() {
        // A cell already in `Forcing` (the thunk was re-entered while forcing)
        // is a black hole: forcing yields bottom and the cell memoizes it.
        let (ir, mut world) = prog_with(Vec::new(), 2, 0, vec![const7_fragment()]);
        let (t, cell) = alloc_thunk(&ir, &mut world, ThunkState::Forcing);
        let mut drops = Vec::new();
        let b = force(&ir, &mut world, t, &mut drops);
        assert_eq!(
            world.arena.get(b).unwrap(),
            &Value::Bottom,
            "a black hole yields bottom"
        );
        assert_eq!(
            world.arena.get(cell).unwrap(),
            &Value::ThunkCell(ThunkState::Forced(b)),
            "the black hole is memoized as a bottom result"
        );
    }

    #[test]
    fn force_forced_returns_memo() {
        // Force a thunk, share the thunk VALUE (rc++ on the same slot — the
        // memo cell is shared, not copied), force the copy: the memoized ref
        // is returned and the cell's rc stays 1.
        let (ir, mut world) = prog_with(Vec::new(), 2, 0, vec![const7_fragment()]);
        let (t, cell) = alloc_thunk(&ir, &mut world, ThunkState::Unforced);
        let mut drops = Vec::new();
        let r1 = force(&ir, &mut world, t, &mut drops);
        let t2 = world.arena.copy(t).unwrap();
        assert_eq!(
            world.arena.rc(cell),
            1,
            "sharing the thunk shares the memo cell"
        );
        let r2 = force(&ir, &mut world, t2, &mut drops);
        assert_eq!(r1, r2, "the shared copy sees the same memoized result");
        assert_eq!(
            world.arena.get(cell).unwrap(),
            &Value::ThunkCell(ThunkState::Forced(r1))
        );
    }

    #[test]
    fn bottom_propagates_through_add() {
        // A `Value::Bottom` operand of a strict `ValueAdd` yields bottom.
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Int(3))),
                    },
                    Stmt::Let {
                        dst: Some(2),
                        rhs: Rhs::Prim {
                            op: Op::Builtin(ValueBuiltinOp::AddDouble),
                            args: vec![Atom::Reg(0), Atom::Reg(1)],
                        },
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            3,
            0,
            Vec::new(),
        );
        let bottom = world.arena.alloc(Value::Bottom).unwrap();
        world.value_regs[1] = Some(bottom);
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        let res = world.value_regs[2].unwrap();
        assert_eq!(
            world.arena.get(res).unwrap(),
            &Value::Bottom,
            "strict ops propagate a bottom operand"
        );
    }

    #[test]
    fn strict_add_forces_thunk_operand() {
        // ValueMakeClosure (lazy) suspends the const-7 fragment; the strict Add forces the
        // operand to WHNF before reading it (7 + 1.5 = 8.5).
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(2),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(1.5))),
                    },
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Closure {
                            fragment: 0 as u32,
                            captures: vec![],
                            lazy: true,
                        },
                    },
                    Stmt::Let {
                        dst: Some(3),
                        rhs: Rhs::Prim {
                            op: Op::Builtin(ValueBuiltinOp::AddDouble),
                            args: vec![Atom::Reg(1), Atom::Reg(2)],
                        },
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            4,
            0,
            vec![Arc::new(FragmentIr::blocks_from(
                vec![ValueBlock {
                    instrs: vec![Stmt::Let {
                        dst: Some(0),
                        rhs: Rhs::Atom(Atom::Lit(Lit::Double(7.0))),
                    }],
                    term: Term::Halt,
                    ..Default::default()
                }],
                0,
                FragmentIr::test_ty(),
                1,
                0,
            ))],
        );
        let env = empty_env(&ir, &mut world);
        world.value_regs[0] = Some(env);
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        assert_eq!(reg_double(&world, 3), 8.5, "7 + 1.5");
    }

    #[test]
    fn projecting_bottom_is_bottom() {
        // The removed payload-extracting match wrote Bottom into every arm dst.
        // The instruction is gone, but the property it protected is not: a
        // projection of Bottom must still be Bottom rather than an absent value,
        // or a `case` over a divergent scrutinee would silently produce nothing.
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![Stmt::Let {
                    dst: Some(1),
                    rhs: Rhs::Prim {
                        op: Op::Project(0),
                        args: vec![Atom::Reg(0)],
                    },
                }],
                term: Term::Halt,
                ..Default::default()
            }],
            2,
            0,
            Vec::new(),
        );
        let bottom = world.arena.alloc(Value::Bottom).unwrap();
        world.value_regs[0] = Some(bottom);
        run_entry_blocks_for_tests(&ir, &mut world).unwrap();
        assert_eq!(
            world.arena.get(world.value_regs[1].unwrap()).unwrap(),
            &Value::Bottom
        );
    }

    #[test]
    fn thunk_body_can_create_and_force_nested_thunk() {
        // A thunk whose body itself allocates + forces a nested thunk: forcing
        // the outer runs fragment 0 (with remapped ValueMakeClosure(lazy)/ValueForce over an
        // unbound env → fresh Void fallback), which lazily builds the inner
        // thunk over fragment 1 and forces it to Int(7).
        let frag0 = Arc::new(FragmentIr::blocks_from(
            vec![ValueBlock {
                instrs: vec![
                    Stmt::Let {
                        dst: Some(1),
                        rhs: Rhs::Closure {
                            fragment: 1 as u32,
                            captures: vec![],
                            lazy: true,
                        },
                    },
                    Stmt::Let {
                        dst: Some(2),
                        rhs: Rhs::Prim {
                            op: Op::Demand,
                            args: vec![Atom::Reg(1)],
                        },
                    },
                ],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            FragmentIr::test_ty(),
            3,
            0,
        ));
        let (ir, mut world) = prog_with(Vec::new(), 2, 0, vec![frag0, const7_fragment()]);
        let (t, cell) = alloc_thunk(&ir, &mut world, ThunkState::Unforced);
        let mut drops = Vec::new();
        let r = force(&ir, &mut world, t, &mut drops);
        assert_eq!(
            world.arena.get(r).unwrap(),
            &Value::IntHash(7),
            "the outer thunk's body forced the nested thunk to WHNF"
        );
        assert_eq!(
            world.arena.get(cell).unwrap(),
            &Value::ThunkCell(ThunkState::Forced(r))
        );
    }

    #[test]
    fn result_capture_forces_raw_thunk() {
        // A lazy result register (a raw thunk, never explicitly forced) is
        // forced to WHNF by the run-end result capture.
        let (ir, mut world) = prog_with(
            vec![ValueBlock {
                instrs: vec![Stmt::Let {
                    dst: Some(1),
                    rhs: Rhs::Closure {
                        fragment: 0 as u32,
                        captures: vec![],
                        lazy: true,
                    },
                }],
                term: Term::Halt,
                ..Default::default()
            }],
            2,
            1,
            vec![const7_fragment()],
        );
        let env = empty_env(&ir, &mut world);
        world.value_regs[0] = Some(env);
        exec_entry(&ir, &mut world, "main").unwrap();
        let v = world.result().expect("the run must capture a result");
        assert_eq!(
            world.arena().get(v).unwrap(),
            &Value::IntHash(7),
            "the result capture forces the lazy result to WHNF"
        );
        assert_eq!(world.arena.live(), 1, "only the result survives the run");
    }

    /// The shared self-referential body: reads capture cell 0 (the thunk's own
    /// env field, which is the thunk itself) and returns a COW copy of it.
    /// This is the `a = a` shape — the body produces a fresh slot sharing the
    /// same memo cell.
    fn self_ref_fragment() -> Arc<FragmentIr> {
        Arc::new(FragmentIr::blocks_from(
            vec![ValueBlock {
                instrs: vec![Stmt::Let {
                    dst: Some(0),
                    rhs: Rhs::Prim {
                        op: Op::ReadCell(0),
                        args: vec![],
                    },
                }],
                term: Term::Halt,
                ..Default::default()
            }],
            0,
            FragmentIr::test_ty(),
            1,
            1,
        ))
    }

    #[test]
    fn force_self_cycle_returns_bottom_not_hang() {
        // A thunk whose body returns a COW copy of ITSELF (`a = a`): forcing
        // must yield bottom, not hang. The COW copy shares the memo cell (cell
        // rc > 1), so this also exercises the shared-cell mutation path that
        // used to debug-assert on rc == 1.
        let (ir, mut world) = prog_with(Vec::new(), 2, 0, vec![self_ref_fragment()]);
        let env = world.arena.alloc(Value::Sum(0, vec![])).unwrap();
        let cell = world
            .arena
            .alloc(Value::ThunkCell(ThunkState::Unforced))
            .unwrap();
        let t = world
            .arena
            .alloc(Value::Callable {
                fragment: 0,
                env,
                arg: None,
                cell: Some(cell),
            })
            .unwrap();
        // The env record holds the thunk itself (its field 0 is `t`), so the
        // body's capture read of field 0 produces a self-referential copy.
        if let Value::Sum(_, fields) = world.arena.get_mut(env).unwrap() {
            fields.push(t);
        }
        let mut drops = Vec::new();
        let b = force(&ir, &mut world, t, &mut drops);
        assert_eq!(
            world.arena.get(b).unwrap(),
            &Value::Bottom,
            "a self-cycle is bottom, not a hang"
        );
        assert_eq!(
            world.arena.get(cell).unwrap(),
            &Value::ThunkCell(ThunkState::Forced(b)),
            "the self-cycle is memoized as a bottom result"
        );
        // The COW copy created during forcing was dropped; the cell is back to
        // a single reference (the thunk `t`).
        assert_eq!(world.arena.rc(cell), 1, "shared-cell mutation did not leak");
    }

    #[test]
    fn force_shared_cell_thunk_memoizes_without_panic() {
        // Two thunk VALUES sharing one memo cell (the STG update-frame shape):
        // forcing either must not assert on the cell's rc and both see the
        // memoized result.
        let (ir, mut world) = prog_with(Vec::new(), 2, 0, vec![const7_fragment()]);
        let env = world.arena.alloc(Value::Sum(0, vec![])).unwrap();
        let cell = world
            .arena
            .alloc(Value::ThunkCell(ThunkState::Unforced))
            .unwrap();
        let _t1 = world
            .arena
            .alloc(Value::Callable {
                fragment: 0,
                env,
                arg: None,
                cell: Some(cell),
            })
            .unwrap();
        // Second thunk value sharing env + cell; count its references.
        world.arena.copy(env).unwrap();
        world.arena.copy(cell).unwrap();
        let t2 = world
            .arena
            .alloc(Value::Callable {
                fragment: 0,
                env,
                arg: None,
                cell: Some(cell),
            })
            .unwrap();
        let mut drops = Vec::new();
        let r = force(&ir, &mut world, t2, &mut drops);
        assert_eq!(
            world.arena.get(r).unwrap(),
            &Value::IntHash(7),
            "forcing the shared-cell thunk memoizes Int(7)"
        );
        assert_eq!(
            world.arena.get(cell).unwrap(),
            &Value::ThunkCell(ThunkState::Forced(r))
        );
        // A second force through the OTHER thunk returns the same memo.
        let mut drops2 = Vec::new();
        let r2 = force(&ir, &mut world, t2, &mut drops2);
        assert_eq!(r2, r, "the memo is shared across thunk values");
    }
}
