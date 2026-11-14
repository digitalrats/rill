//! `WorldState<T, BUF>` — the runtime realization of a compiled rill-lang
//! program's world.
//!
//! The compiled [`Ir`] is pure code; the world holds every piece of mutable
//! runtime state. A program is executed once to completion: its entry fragment
//! runs and the terminal register is captured into the world's `main`
//! (inspected with [`result`](WorldState::result)). The
//! [`ProgramRunner`](crate::program_runner::ProgramRunner) runs `main : IO ()`
//! through this same path. Nothing allocates after warm-up.

use std::collections::HashMap;

use crate::builtin::{Builtin, BuiltinFactoryKind};
use rill_core::math::Transcendental;
use rill_core::memory::PagePool;
use rill_core::traits::{Algorithm, ParamValue, ProcessError};

use crate::arena::{Arena, BufferPool, Value};
use crate::error::CompileError;
use crate::ir::{BuiltinSpec, Ir, ParamDef, ValueBlock};

/// Upper bound on built-in signal channels routed through one call site.
///
/// Used for stack scratch storage in the interpreter's foreign-block path.
pub(crate) const MAX_BUILTIN_CHANNELS: usize = 8;

/// Tag distinguishing a stream handle from an `ST` region/cell handle in the
/// shared `Value::Opaque(u32)` payload space. Stream handles occupy the high
/// half; region ids and `STRef` cell ids stay below it.
pub(crate) const STREAM_HANDLE_TAG: u32 = 1 << 31;

/// The realized `World` token (`realWorld`, the GHC `State# RealWorld` analog).
/// Only ordering matters: the mutable state it stands for lives in
/// [`WorldState`].
pub(crate) const WORLD_TOKEN: u32 = 0;

/// The realized standard-output handle (`stdout`). Stream-table slot 0.
pub(crate) const STDOUT_HANDLE: u32 = STREAM_HANDLE_TAG;

/// The realized standard-error handle (`stderr`). Stream-table slot 1.
pub(crate) const STDERR_HANDLE: u32 = STREAM_HANDLE_TAG | 1;

/// The realized standard-input handle (`stdin`). Stream-table slot 2.
pub(crate) const STDIN_HANDLE: u32 = STREAM_HANDLE_TAG | 2;

/// One entry of the runtime stream table — what an opaque stream handle
/// resolves to inside the interpreter.
pub(crate) enum StreamHandle {
    /// A memory input stream: element refs (arena-owned), a read cursor, and a
    /// pushback stack (`unread`/`atEnd`).
    Input {
        /// Element arena refs the stream owns.
        elems: Vec<crate::arena::ArenaRef>,
        /// Number of elements already consumed.
        pos: usize,
        /// Pushed-back elements, most recent last: `read` pops from here first.
        pushback: Vec<crate::arena::ArenaRef>,
    },
    /// A program-provided source (`makeInputStream`): the captured
    /// `IO (Maybe a)` action, applied to the `World` token on every `read`.
    /// `eof` latches once the action yields `Nothing`.
    Source {
        /// The captured `IO (Maybe a)` action (arena-owned).
        action: crate::arena::ArenaRef,
        /// True once the action has reported EOF.
        eof: bool,
        /// Pushed-back elements, most recent last (see [`StreamHandle::Input`]).
        pushback: Vec<crate::arena::ArenaRef>,
    },
    /// A program-provided sink (`makeOutputStream`): the captured
    /// `Maybe a -> IO ()` handler, applied to every written element. `closed`
    /// is set by `write Nothing`; later writes are inert.
    Sink {
        /// The captured `Maybe a -> IO ()` handler (arena-owned).
        handler: crate::arena::ArenaRef,
        /// True after the closing `write Nothing`.
        closed: bool,
    },
    /// A stream slot whose REGION has exited.
    ///
    /// Stream indices are embedded in `Value::Opaque` handles that may still be
    /// alive (a handle can escape its region), so the slot cannot be removed —
    /// removing it would renumber the others. A tombstone keeps the index stable
    /// and makes any later use a clean, loud error rather than a wrong answer.
    Closed,
    /// The realized `stdout` sink: line-oriented text captured by the runner.
    ///
    /// `write Nothing` to the console is accepted but inert: the console is the
    /// runner's process-lifetime output handle (the program does not own it),
    /// so it is never closed. Module-owned sinks ([`StreamHandle::Sink`]) do
    /// close on `write Nothing`.
    Stdout,
    /// The realized `stderr` sink: line-oriented text captured by the runner
    /// (close semantics as for [`StreamHandle::Stdout`]).
    Stderr,
    /// The realized `stdin` source: line-oriented console text injected by the
    /// runner, read by a cursor. rill has no `ByteString`, so the element type
    /// is `String` and each line is one element.
    Stdin {
        /// The injected console lines, in order (reset by
        /// [`WorldState::inject_stdin`]).
        lines: Vec<String>,
        /// Number of lines already consumed.
        pos: usize,
        /// Pushed-back elements, most recent last: `read` pops from here first.
        pushback: Vec<crate::arena::ArenaRef>,
    },
}

impl StreamHandle {
    /// The pushback stack, for a stream kind that has one.
    pub(crate) fn pushback_mut(&mut self) -> Option<&mut Vec<crate::arena::ArenaRef>> {
        match self {
            StreamHandle::Input { pushback, .. }
            | StreamHandle::Source { pushback, .. }
            | StreamHandle::Stdin { pushback, .. } => Some(pushback),
            _ => None,
        }
    }

    /// Release the arena refs this handle owns (used when a handle cannot be
    /// registered after allocation).
    pub(crate) fn drop_refs<T: rill_core::math::Transcendental>(
        &self,
        arena: &mut crate::arena::Arena<Value<T>>,
    ) {
        match self {
            StreamHandle::Input {
                elems, pushback, ..
            } => {
                for r in elems.iter().chain(pushback.iter()) {
                    arena.drop_ref(*r);
                }
            }
            StreamHandle::Source {
                action, pushback, ..
            } => {
                arena.drop_ref(*action);
                for r in pushback {
                    arena.drop_ref(*r);
                }
            }
            StreamHandle::Sink { handler, .. } => arena.drop_ref(*handler),
            // A tombstone owns nothing.
            StreamHandle::Closed => {}
            StreamHandle::Stdin { pushback, .. } => {
                for r in pushback {
                    arena.drop_ref(*r);
                }
            }
            StreamHandle::Stdout | StreamHandle::Stderr => {}
        }
    }
}

/// Caller-supplied configuration for a [`WorldState`].
///
/// The config carries **policy and external wiring only — no storage sizes**.
/// Every structural size is read from the compiled [`Ir`] at
/// [`seat`](WorldState::seat) time (the register store from
/// `ir.num_value_regs + ir.max_call_regs`, the arena from
/// `ir.value_state.capacity`), so a world can never be sized by a guess that
/// disagrees with the program it runs. Buffer pages are NOT sized from the IR:
/// a page is taken by the constructor that builds a buffer.
///
/// [`Default`] carries the caller-independent policy: arena growth follows the
/// `growable-arena` crate feature, no FFI registry is attached, and the
/// parameter bag is empty.
pub struct WorldConfig<T: Transcendental> {
    /// Whether the value arena and its payload-buffer pool may append pages
    /// when a run outgrows the IR's build-time bound.
    ///
    /// `false` keeps the bound hard: an overrun latches a `ProcessError`
    /// (RT-safe). `true` is the non-RT interpreter policy: an overrun appends
    /// pages to the arena instead of failing. **Caveat:** the growth path
    /// currently panics for a non-power-of-two IR capacity — a pre-existing
    /// `ChunkedVec` page-door limitation tracked as follow-up FU-1 — so
    /// `growable: true` is not yet safe for arbitrary programs. The default is
    /// `cfg!(feature = "growable-arena")` (`false` in default builds), the
    /// safe bounded-memory path.
    pub growable: bool,
    /// The built-in factory registry as a world-owned value.
    ///
    /// [`WorldState::seat`] resolves every `foreign`-declared built-in against
    /// this registry (an unresolvable name is a [`CompileError`] at seat). The
    /// world owns the registry, so a caller hands it over here rather than
    /// passing it to the executor on every run. `None` means "no foreign
    /// builtins": a program that declares one fails at seat.
    pub ffi: Option<crate::ffi::ForeignRegistry<T>>,
    /// The STM store this world's programs share, if they use STM.
    ///
    /// `Arc` because it is the ONE thing two worlds on two threads must share —
    /// every other piece of runtime state is deliberately thread-local. A world
    /// created without one gets a fresh store containing nothing, so a program
    /// that declares a `TVar` still works; two worlds that are meant to talk must
    /// be given the SAME `Arc` by their host.
    pub stm: Option<std::sync::Arc<crate::stm::StmStore>>,
    /// The world's parameter bag (`sample_rate` + named parameters).
    ///
    /// This is the **initial state** the world is created with: the seat seeds
    /// the program's declared parameter defaults only where the bag carries no
    /// value yet, so a caller-supplied entry survives seating. The sample rate
    /// is pre-seeded on [`Params::sample_rate`](rill_core::Params::sample_rate)
    /// (default `0.0` = "not a signal program"); the seat reads the rate from
    /// this field (there is no `sample_rate` argument).
    pub params: rill_core::Params,
}

impl<T: Transcendental> Default for WorldConfig<T> {
    fn default() -> Self {
        Self {
            growable: cfg!(feature = "growable-arena"),
            ffi: None,
            stm: None,
            params: rill_core::Params::default(),
        }
    }
}

/// The runtime realization of `realWorld`: **all** mutable runtime state.
///
/// `main : IO ()` threads the opaque `World` token for ordering only; the state
/// the effects actually mutate lives here. The world owns the memory-stream
/// table and the captured stdio console, the signal runtime (delay lines, the
/// buffer table, built-in instances), the foreign factory
/// registry, the parameter store and its metadata, and the whole value track
/// (arena, registers, capture cells, deferred drops, ST regions). The compiled
/// [`Ir`] is pure code and lives outside the world; every executor function
/// takes `(&Ir, &mut WorldState)`. The runner captures the console
/// (`stdout`/`stderr`) so tests and drivers can assert on it, and injects the
/// console input (`stdin`).
pub struct WorldState<T: Transcendental, const BUF: usize> {
    /// The caller-supplied configuration this world was created with.
    pub(crate) config: WorldConfig<T>,
    /// The memory-stream table. A stream handle's payload indexes this table
    /// (offset by [`STREAM_HANDLE_TAG`]); slots 0, 1 and 2 are
    /// `stdout`/`stderr`/`stdin`.
    pub(crate) streams: Vec<StreamHandle>,
    /// Lines written to `stdout`, in program order.
    pub stdout: Vec<String>,
    /// Lines written to `stderr`, in program order.
    pub stderr: Vec<String>,
    /// Delay lines: region-backed ring buffers, one per `@` site.
    /// Module-level buffer table: one
    /// `RegionHandle<T>` per `Value::Buffer` index, each carved at length
    /// `BUF` from a [`BufferAllocator`] at build. `Value::Buffer(i)` resolves
    /// against `buffers[i]`; mutation is in-place via `with_data_mut`.
    pub(crate) page_pool: rill_core::memory::PagePool<T>,
    /// Current tick's processing length (the external output slice length),
    /// stored so whole-buffer value ops operate on exactly `n` samples.
    pub(crate) block_len: usize,
    /// Live built-in instances, GROWING as the program executes.
    ///
    /// A `Value::Builtin { instance }` handle indexes this table. Nothing is
    /// built at seat: an algorithm comes into existence where the program
    /// needs it, so an unreached call site constructs nothing.
    pub(crate) builtins: Vec<Option<BuiltinInst<T>>>,
    /// The world's parameter store: `sample_rate` (the field owns `?sample_rate`)
    /// plus the named parameter map. Addressed **by name** only —
    /// [`set_param`](Self::set_param) writes here, [`param`](Self::param) reads
    /// here, and the value track resolves its IR parameter declarations to
    /// these names at run time.
    pub params: rill_core::Params,
    /// Dirty flags: true when a parameter was changed since the last push to
    /// the bound built-in. Parallel to [`Ir::params`](crate::ir::Ir::params).
    pub(crate) params_dirty: Vec<bool>,
    /// Parameter declarations (name, default, range), sourced from the IR at
    /// seat.
    pub(crate) params_meta: Vec<ParamDef>,
    /// Name → index into [`Self::params_meta`] / [`Self::params_dirty`], built
    /// at seat. The runtime store is the name-keyed [`Self::params`]; this only
    /// maps a declared name back to its IR declaration (for the range clamp and
    /// the built-in push dirt).
    pub(crate) param_names: HashMap<String, usize>,
    /// The world's ONE byte source. Every paged consumer carves from it: the
    /// value arena's slot pages now, the sample buffers and the payload pool as
    /// they are converted. A world that carves nothing owns an empty source.
    pub(crate) pages: std::rc::Rc<std::cell::UnsafeCell<rill_core::memory::PageSource>>,
    /// Value arena (fixed capacity from IR), carved from [`Self::pages`].
    pub(crate) arena: Arena<Value<T>>,
    /// Per-tick value registers. The store is pre-sized to
    /// `ir.num_value_regs + ir.max_call_regs`: the leading `num_value_regs`
    /// slots are the program's own registers, the tail is the pre-allocated
    /// function-call scratch that [`run_call`](crate::backend::interp::run_call)
    /// borrows per dispatch (see [`Self::value_regs_top`]). No reallocation on
    /// the RT path.
    pub(crate) value_regs: Vec<Option<crate::arena::ArenaRef>>,
    /// Watermark for the pre-allocated call scratch: the index one past the
    /// last occupied value register. Equals `ir.num_value_regs` outside a
    /// fragment dispatch and grows into the pre-allocated tail for the
    /// duration of each (possibly nested) call.
    pub(crate) value_regs_top: usize,
    /// Current runtime cell-stack frames (bindings).
    pub(crate) cell_stack: Vec<Vec<(u32, crate::arena::ArenaRef)>>,
    /// Shared capture-cell store for function fragments (see
    /// [`run_call`](crate::backend::interp::run_call)). Each dispatch
    /// appends its env-field capture cells at the current top; the fragment's
    /// `ValueReadCell { cell: i }` capture reads resolve to
    /// `frag_cells[frag_cells_base + i]` while a frame is active. Pre-sized at
    /// construction to the build-time cell bound so the RT path never
    /// reallocates.
    pub(crate) frag_cells: Vec<crate::arena::ArenaRef>,
    /// Base index of the currently-executing fragment's capture cells in
    /// [`Self::frag_cells`]; equals `frag_cells.len()` outside a dispatch.
    pub(crate) frag_cells_base: usize,
    /// Shared deferred-drop scratch: arena refs queued by value instructions
    /// and released at a well-defined point (end of the value track, end of a
    /// fragment dispatch). Pre-sized at construction; used as a stack (nested
    /// dispatches append above the caller's mark and drain on return).
    pub(crate) drops_scratch: Vec<crate::arena::ArenaRef>,
    /// The run's terminal register: the result of executing the program's
    /// entry fragment once. Set at run end by
    /// [`exec_entry`](crate::backend::interp::exec_entry) (see
    /// [`result`](Self::result)); released at the start of the next run and by
    /// [`reset`](Self::reset).
    pub(crate) main: Option<crate::arena::ArenaRef>,
    /// The `IO` action's PAYLOAD, owned past the run (Haskell 2010 §5.1
    /// discards it; an embedded host may want it). Taken while the payload was
    /// alive inside the IO region, so it is a real owner and not a recycled
    /// slot.
    pub(crate) io_result: Option<crate::arena::ArenaRef>,
    /// Runtime value-track error (capacity overflow), set by a collection op
    /// and consumed at the end of the value phase. Cleared each tick.
    pub(crate) value_error: Option<ProcessError>,
    /// A `retry` was reached inside the transaction currently running.
    ///
    /// `retry` cannot return normally: GHC makes it a PRIMITIVE that never
    /// returns to its continuation (`retry#`), so `retry >> m` never runs `m`.
    /// An interpreter has no such primitive, so the flag is the equivalent: the
    /// producing instruction raises it, and the block walker stops at the end of
    /// that instruction, which is exactly "the continuation is not run".
    pub(crate) retry_pending: bool,
    /// The transaction attempt in progress, if any.
    ///
    /// `atomically` installs a log before running the body and takes it back on
    /// exit; `writeTVar` appends to it, `readTVar` records the version it saw.
    /// A `retry` simply drops it, which is why an abandoned attempt leaves no
    /// trace.
    pub(crate) tx: Option<crate::stm::TxLog>,
    /// Actions forked by `forkIO` that have not run yet.
    ///
    /// A fork is a REGION that runs later, not a world: the forked action is a
    /// first-class value, and running it enters its own region in THIS world. The
    /// queue holds its OWN claim on the action's arena ref, so the region that
    /// forked cannot release it when it exits — the fork outlives its parent.
    pub(crate) forked: Vec<crate::arena::ArenaRef>,
    /// Runtime ST regions, one per `runST` currently executing. `runST` pushes
    /// a region on entry and pops it on exit (regions nest LIFO); the region
    /// token threaded through the region's `ST` computation is
    /// `Value::Opaque(region id)`.
    pub(crate) regions: Vec<RegionState>,
    /// The id of each open region, parallel to [`Self::regions`].
    pub(crate) region_ids: Vec<u32>,
    /// The ONE `World` token this world owns, allocated on first use.
    ///
    /// `World` is the ARENA ITSELF — GHC measures `State# RealWorld ::
    /// ZeroBitType` (zero bits, and nothing at the value level accepts one) —
    /// so a token must not be a per-action heap node. Every `IO` application
    /// nevertheless threads a value through the erased newtype body, so the
    /// world keeps exactly ONE slot and every action borrows it. Measured
    /// before: one `Opaque` slot per run; after: one per world.
    pub(crate) world_token: Option<crate::arena::ArenaRef>,
    /// The next region id to hand out. Only grows, so a released region's id is
    /// never reused and a stale token cannot alias a later region.
    pub(crate) next_region: u32,
    /// The ST cell table. An `STRef`/`STArray` handle is a `Value::Opaque`
    /// whose payload is an index into this table; a region owns the ids it
    /// allocated and releases them on exit, so the table is truncated back
    /// after each region and never grows across ticks.
    pub(crate) st_cells: Vec<Option<StCell>>,
    /// The program's runtime dictionaries, one arena slot per
    /// [`DictDesc`](crate::ir::DictDesc) in [`Ir::dicts`] order — the vtable of
    /// a `(class, type)` pair, built once at [`seat`](Self::seat).
    ///
    /// Each value owns its superclass refs (they are RC children, see
    /// [`Value::Dictionary`](crate::arena::Value::Dictionary)); the table owns
    /// one ref per entry. Nothing reads this table yet: it exists so later
    /// stages can pass and project dictionaries, and so
    /// [`dicts_len`](Self::dicts_len) can prove it matches the IR.
    pub(crate) dicts: Vec<crate::arena::ArenaRef>,
    /// A copy of the IR's dictionary descriptors, parallel to [`Self::dicts`].
    /// Kept so the debug accessors can check a built value against the plan it
    /// came from without the IR being in scope (a world outlives its IR).
    pub(crate) dict_descs: Vec<crate::ir::DictDesc>,
}

impl<T: Transcendental, const BUF: usize> WorldState<T, BUF> {
    /// A fresh world: an empty memory-stream table, the two stdio sinks, an
    /// empty console input, and empty (zero-sized) runtime state.
    ///
    /// The table order fixes the stdio handle slots: 0 = `stdout`
    /// (`STDOUT_HANDLE`), 1 = `stderr` (`STDERR_HANDLE`), 2 = `stdin`
    /// (`STDIN_HANDLE`). The IR-derived state (delays, buffers, registers,
    /// parameter store, arena) is filled in by [`seat`](Self::seat); a world
    /// built here alone is the degenerate zero-program world.
    pub fn new(config: WorldConfig<T>) -> Self {
        // The config's parameter bag is the world's initial state; the seat
        // seeds declared defaults only where it carries no value.
        let params = config.params.clone();
        Self {
            config,
            streams: vec![
                StreamHandle::Stdout,
                StreamHandle::Stderr,
                StreamHandle::Stdin {
                    lines: Vec::new(),
                    pos: 0,
                    pushback: Vec::new(),
                },
            ],
            stdout: Vec::new(),
            stderr: Vec::new(),
            // Rebuilt by `seat` at the IR's buffer count; this zero-length
            // pool only serves the degenerate zero-program world.
            page_pool: rill_core::memory::PagePool::new(
                std::rc::Rc::new(std::cell::UnsafeCell::new(
                    rill_core::memory::PageSource::new(),
                )),
                0,
            ),
            block_len: 0,
            builtins: Vec::new(),
            params,
            params_dirty: Vec::new(),
            params_meta: Vec::new(),
            param_names: HashMap::new(),
            pages: std::rc::Rc::new(std::cell::UnsafeCell::new(
                rill_core::memory::PageSource::new(),
            )),
            arena: Arena::with_capacity(0),
            value_regs: Vec::new(),
            value_regs_top: 0,
            cell_stack: Vec::new(),
            frag_cells: Vec::new(),
            frag_cells_base: 0,
            drops_scratch: Vec::new(),
            main: None,
            io_result: None,
            value_error: None,
            retry_pending: false,
            tx: None,
            forked: Vec::new(),
            regions: Vec::new(),
            region_ids: Vec::new(),
            world_token: None,
            next_region: 0,
            st_cells: Vec::new(),
            dicts: Vec::new(),
            dict_descs: Vec::new(),
        }
    }

    /// The configuration this world was created with.
    pub fn config(&self) -> &WorldConfig<T> {
        &self.config
    }

    /// Number of pre-allocated value registers: the program's own registers
    /// (`ir.num_value_regs`) plus the function-call scratch
    /// (`ir.max_call_regs`). Exposed for layout inspection (tests, tooling).
    pub fn value_regs_len(&self) -> usize {
        self.value_regs.len()
    }

    /// Number of program-level signal buffers (`ir.num_buffers`).
    pub fn buffer_pages(&self) -> usize {
        self.page_pool.capacity()
    }

    /// Seat this world for `ir`: assemble every structural table the program
    /// needs, resolving built-ins against the world's own
    /// [`ffi`](WorldConfig::ffi) registry.
    ///
    /// The seat is the code-meets-memory boundary. It reads **only** the IR's
    /// layout (register store, arena capacity, parameter declarations) and
    /// applies the world's
    /// [`growable`](WorldConfig::growable) memory policy; no storage size comes
    /// from configuration. An unresolvable built-in name is a [`CompileError`]
    /// here — before any run can reach an effect.
    ///
    /// The foreign factory registry comes from [`WorldConfig::ffi`] (the world
    /// owns it); a world without one resolves no foreign built-in, so a program
    /// that declares one fails here. The sample rate comes from
    /// [`params.sample_rate`](rill_core::Params::sample_rate), which a caller
    /// pre-seeds; a non-signal world keeps the `0.0` default.
    ///
    /// Re-seating is supported: the structural tables (and the arena) are
    /// re-sized to the new IR, the value-track bookkeeping is cleared, and the
    /// console/stdout/stderr state is left untouched. Seating the same IR twice
    /// yields the same layout, but a re-seat invalidates value refs from an
    /// earlier run (`result()` returns `None` afterwards). Each seat builds a
    /// fresh arena, buffer table and delay lines, so a re-seat restarts the
    /// built-in instances and the signal state from the compiled layout
    /// (repeated runs are independent). Declared parameter **defaults** are
    /// seeded only where the world's bag has no value yet, so a pre-seeded
    /// parameter survives — `sample_rate` included, because it is an ordinary
    /// parameter and `Params::new` seeds its map entry.
    pub fn seat(&mut self, ir: &Ir) -> Result<(), CompileError> {
        // The world's parameter store owns the rate: a caller pre-seeds
        // `params.sample_rate` before seating (there is no rate argument). The
        // rate matters at CREATION time now, not here.
        // The buffer pool is a view over the world's page source, and it starts
        // EMPTY: a page is taken by the constructor that builds a buffer. It is
        // installed before the factories run because a factory may want a page
        // of its own; a failed seat then leaves an empty pool, not a broken one.
        self.page_pool = self.alloc_page_budget(ir);
        // Built-in instances are NOT built here: an instance is created by
        // execution (`ValueCreateBuiltin`), where the program needs it. A re-seat
        // starts from an EMPTY table so the coming run builds its own.
        self.builtins.clear();
        self.fill_layout(ir)?;
        Ok(())
    }

    /// Size the IR-derived structural tables: the register store, the arena,
    /// the parameter metadata and the dictionary table.
    fn fill_layout(&mut self, ir: &Ir) -> Result<(), CompileError> {
        // A seat (re)defines the whole value track. Refs from an earlier
        // seat/run belong to the arena replaced below, so the bookkeeping is
        // cleared wholesale instead of ref-by-ref.
        self.main = None;
        self.value_error = None;
        self.value_regs = vec![None; ir.num_value_regs + ir.max_call_regs];
        self.value_regs_top = ir.num_value_regs;
        self.cell_stack.clear();
        self.frag_cells = Vec::with_capacity(max_frag_cells(ir));
        self.frag_cells_base = 0;
        self.drops_scratch = Vec::with_capacity(max_drops(ir));
        self.regions.clear();
        self.region_ids.clear();
        // The ONE world token is this world's, not a run's: it survives a
        // re-seat. Dropping it here would re-allocate (and leak) on the next
        // run; the run-end cleanup already frees everything it allocated.
        self.next_region = 0;
        self.st_cells.clear();
        self.block_len = 0;
        // Parameter declarations come from the IR; the VALUES live in the
        // world's name-addressed bag and are seeded **absent-only**, so a
        // caller's pre-seed (world creation or `set_param` before seat) is the
        // world's initial state and survives seating.
        self.params_meta = ir.params.clone();
        self.param_names = ir
            .params
            .iter()
            .enumerate()
            .map(|(idx, def)| (def.name.clone(), idx))
            .collect();
        self.params_dirty = vec![false; ir.params.len()];
        // Every parameter seated here is an ordinary declaration: the caller
        // pre-seeds it (the world's initial state) or it takes its declared
        // default.
        //
        // NOTE: `?sample_rate` does NOT read `Params::sample_rate` today. The
        // field is the `Algorithm::init` channel a host writes; the name is a
        // map entry, and joining the two is the `?`/actors work, not this one.
        for (idx, def) in ir.params.iter().enumerate() {
            match self.params.parameters.entry(def.name.clone()) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(ParamValue::Float(def.default as f32));
                }
                // A pre-supplied value outranks the declared default: it is an
                // explicit initial state, so it must also reach a built-in
                // bound to this parameter at the first run. The declaration is
                // only known now, so this is where the range clamp applies to a
                // value written before the seat; in-range values are unchanged.
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    let current = slot.get().clone();
                    *slot.get_mut() = clamp_param_value(def, current);
                    if let Some(dirty) = self.params_dirty.get_mut(idx) {
                        *dirty = true;
                    }
                }
            }
        }
        // The arena is sized EXACTLY from the IR's build-time capacity bound
        // (computed during lowering); the page door appends pages only when a
        // run outgrows it and the world's `growable` policy allows it.
        //
        // Its slot pages come from the world's page source, so the arena and
        // every later paged consumer share one allocator. The arena never
        // returns a page (logical slot indices map to pages by shift); an `ST`
        // region's `drop_ref` recycles SLOTS, which is unaffected.
        let mut arena =
            Arena::with_source(ir.value_state.capacity, std::rc::Rc::clone(&self.pages));
        arena.pool = BufferPool::new(ir.value_state.buffer_budget, self.config.growable);
        self.arena = arena;
        self.build_dicts(ir)?;
        Ok(())
    }

    /// Materialise the program's dictionaries: one
    /// [`Value::Dictionary`](crate::arena::Value::Dictionary) per
    /// [`DictDesc`](crate::ir::DictDesc), in [`Ir::dicts`] order.
    ///
    /// The IR orders descriptors topologically (a superclass precedes its
    /// referrer), so this is a single forward pass: a `supers` index always
    /// names a slot this loop has already built. Each built dictionary takes
    /// its own reference on those supers — a dictionary OWNS its superclass
    /// refs, which is what the RC walkers already account for.
    ///
    /// A `DictSlot::Fragment` index is checked against [`Ir::fragments`] and a
    /// `supers` index against the descriptors' own count, so a malformed table
    /// fails at seat rather than producing a dictionary with a dangling slot.
    fn build_dicts(&mut self, ir: &Ir) -> Result<(), CompileError> {
        self.dicts.clear();
        self.dict_descs.clear();
        let mut built: Vec<crate::arena::ArenaRef> = Vec::with_capacity(ir.dicts.len());
        for (idx, desc) in ir.dicts.iter().enumerate() {
            let mut supers = Vec::with_capacity(desc.supers.len());
            for &sup in &desc.supers {
                let Some(&r) = built.get(sup) else {
                    return Err(CompileError::Unsupported(format!(
                        "dictionary {idx} (`{} {}`) references superclass {sup}, \
                         which is not built yet — the IR's dictionaries must be in \
                         topological order",
                        desc.class, desc.ty_key
                    )));
                };
                // The new dictionary is a separate owner of its super.
                self.arena
                    .copy(r)
                    .map_err(|e| seat_arena_error("dictionary superclass", e))?;
                supers.push(r);
            }
            for slot in &desc.methods {
                if let crate::arena::DictSlot::Fragment { fragment } = slot {
                    if (*fragment as usize) >= ir.fragments.len() {
                        return Err(CompileError::Unsupported(format!(
                            "dictionary {idx} (`{} {}`) names fragment {fragment}, but \
                             the program has only {} fragments",
                            desc.class,
                            desc.ty_key,
                            ir.fragments.len()
                        )));
                    }
                }
            }
            // APPLY the dictionary to its instance context. This is GHC's
            // `$dShow_aFP = $fShowTuple2 $fShowInt $fShowInt`: the context is
            // consumed HERE, and what the world stores is a dictionary whose
            // every slot is already concrete.
            //
            // A slot that the instance FORWARDS (`DictSlot::Param`) is replaced
            // by the parameter dictionary's own slot. The parameters precede
            // this descriptor, so each is already built AND already specialised
            // — one lookup, no chain, and no context field in the runtime value
            // (a third `Vec` there grew `Value` past its 48-byte ceiling).
            let params: Vec<crate::arena::ArenaRef> = desc
                .params
                .iter()
                .map(|&p| {
                    built.get(p).copied().ok_or_else(|| {
                        CompileError::Unsupported(format!(
                            "dictionary {idx} (`{} {}`) references context parameter {p}, \
                             which is not built yet — the IR must plan an instance's context \
                             before the instance",
                            desc.class, desc.ty_key
                        ))
                    })
                })
                .collect::<Result<_, _>>()?;
            let mut methods = Vec::with_capacity(desc.methods.len());
            for slot in &desc.methods {
                let specialised = match slot {
                    crate::arena::DictSlot::Param { param, slot } => {
                        let Some(&dict_ref) = params.get(*param) else {
                            return Err(CompileError::Unsupported(format!(
                                "dictionary {idx} (`{} {}`) forwards to context parameter \
                                 {param}, but the descriptor names {} parameter(s)",
                                desc.class,
                                desc.ty_key,
                                params.len()
                            )));
                        };
                        let found = match self.arena.get(dict_ref) {
                            Some(crate::arena::Value::Dictionary { methods, .. }) => {
                                methods.get(*slot).copied()
                            }
                            _ => None,
                        };
                        found.ok_or_else(|| {
                            CompileError::Unsupported(format!(
                                "dictionary {idx} (`{} {}`) forwards to slot {slot} of its \
                                 context parameter {param}, which that dictionary does not have",
                                desc.class, desc.ty_key
                            ))
                        })?
                    }
                    other => *other,
                };
                methods.push(specialised);
            }
            let value = crate::arena::Value::Dictionary { supers, methods };
            let r = self
                .arena
                .alloc(value)
                .map_err(|(e, _)| seat_arena_error("dictionary", e))?;
            built.push(r);
        }
        self.dicts = built;
        self.dict_descs = ir.dicts.clone();
        Ok(())
    }

    /// Number of dictionaries the world holds (one per
    /// [`Ir::dicts`](crate::ir::Ir::dicts) entry).
    pub fn dicts_len(&self) -> usize {
        self.dicts.len()
    }

    /// The descriptor the dictionary at `index` was built from, if any.
    pub fn dict_desc(&self, index: usize) -> Option<&crate::ir::DictDesc> {
        self.dict_descs.get(index)
    }

    /// The arena ref of the dictionary at `index`, if any.
    pub fn dict_ref(&self, index: usize) -> Option<crate::arena::ArenaRef> {
        self.dicts.get(index).copied()
    }

    /// Check that the built table matches its descriptors one-to-one: every
    /// descriptor has exactly one [`Value::Dictionary`](crate::arena::Value::Dictionary)
    /// slot, with the planned method slots and superclass refs.
    ///
    /// Returns the defects found (empty when the table is consistent), as a
    /// machine-readable list rather than a log line or a panic: a test — and a
    /// tool — can assert the table is exactly what the descriptors say. This is
    /// the stage-2 consistency accessor; it is not on the RT path.
    pub fn dict_consistency(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.dicts.len() != self.dict_descs.len() {
            problems.push(format!(
                "table has {} entries but {} descriptors",
                self.dicts.len(),
                self.dict_descs.len()
            ));
        }
        for (idx, (&r, desc)) in self.dicts.iter().zip(self.dict_descs.iter()).enumerate() {
            let Some(value) = self.arena.get(r) else {
                problems.push(format!("dictionary {idx} is a dangling ref"));
                continue;
            };
            let crate::arena::Value::Dictionary { supers, methods } = value else {
                problems.push(format!(
                    "slot {idx} holds {:?}, not a Dictionary",
                    value.kind()
                ));
                continue;
            };
            if methods.len() != desc.methods.len() {
                problems.push(format!(
                    "dictionary {idx} (`{} {}`) has {} method slots, descriptor says {}",
                    desc.class,
                    desc.ty_key,
                    methods.len(),
                    desc.methods.len()
                ));
            }
            // A `Param` slot is consumed at seat (it becomes the parameter
            // dictionary's own slot), so it cannot be compared against the
            // built table. Every other slot must match exactly.
            let expected_slots: Vec<crate::arena::DictSlot> = desc
                .methods
                .iter()
                .filter(|s| !matches!(s, crate::arena::DictSlot::Param { .. }))
                .cloned()
                .collect();
            let held_slots: Vec<crate::arena::DictSlot> = methods
                .iter()
                .zip(desc.methods.iter())
                .filter(|(_, d)| !matches!(d, crate::arena::DictSlot::Param { .. }))
                .map(|(h, _)| *h)
                .collect();
            if held_slots != expected_slots {
                problems.push(format!(
                    "dictionary {idx} (`{} {}`) method slots differ from the descriptor",
                    desc.class, desc.ty_key
                ));
            }
            if supers.len() != desc.supers.len() {
                problems.push(format!(
                    "dictionary {idx} (`{} {}`) has {} superclass refs, descriptor says {}",
                    desc.class,
                    desc.ty_key,
                    supers.len(),
                    desc.supers.len()
                ));
            }
            for (&held, &expected) in supers.iter().zip(desc.supers.iter()) {
                if self.dicts.get(expected) != Some(&held) {
                    problems.push(format!(
                        "dictionary {idx} (`{} {}`)'s superclass ref is not the \
                         dictionary built at descriptor index {expected}",
                        desc.class, desc.ty_key
                    ));
                }
            }
        }
        problems
    }

    /// Every `(class, type, method)` in the table whose slot names a kernel with
    /// no IR instruction, in table order.
    ///
    /// Empty for every program today: design §3.9's six kernels all execute, so
    /// there is no hole to report. The report is kept because a *future* kernel
    /// may again be partial — stage 4 (slot projection) must never return such a
    /// slot as if it worked.
    pub fn missing_kernels(&self) -> Vec<crate::kernels::MissingKernel> {
        crate::kernels::missing_kernels_in(&self.dict_descs)
    }

    /// The buffer pool for this seat: a view over the world's page source.
    ///
    /// Deliberately EMPTY. A page is taken by the constructor that builds a
    /// buffer, so `Ir::num_buffers` sizes nothing here — it is only the
    /// build-time page BUDGET the design records.
    fn alloc_page_budget(&self, _ir: &Ir) -> PagePool<T> {
        // A buffer page is taken by the CONSTRUCTOR that builds the buffer, so
        // seating pre-carves nothing. The pool shares the world's ONE page
        // source, which is also what the arena carves from.
        PagePool::new(std::rc::Rc::clone(&self.pages), BUF)
    }
}

/// Upper bound on the shared fragment capture-cell store: the worst-case call
/// stack holds one frame per fragment (recursion is rejected), and each frame
/// needs at most its fragment's capture cells, so the sum over all fragments
/// bounds the deepest nesting.
fn max_frag_cells(ir: &Ir) -> usize {
    ir.fragments
        .iter()
        .map(|f| f.num_capture_cells)
        .sum::<usize>()
}

/// Clamp a parameter value against its declared range.
///
/// `Double` is clamped directly. `Int` is clamped in `f64` and truncated back to
/// an integer, then nudged one step inside the range when a fractional bound
/// would leave it outside — so an integer value always ends up in `[min, max]`.
/// Every other variant carries no numeric range and passes through unchanged.
///
/// This is the single clamp used by both `set_param` (after the seat supplied
/// the declaration) and the seat itself (a pre-seat `set_param` could not know
/// the range, so `fill_layout` clamps the caller's initial state). An in-range
/// value is returned unchanged, so clamping never rewrites a legitimate value.
fn clamp_param_value(def: &ParamDef, value: ParamValue) -> ParamValue {
    match value {
        ParamValue::Float(v) => ParamValue::Float((v as f64).clamp(def.min, def.max) as f32),
        ParamValue::Int(v) => {
            let clamped = (v as f64).clamp(def.min, def.max);
            let mut i = clamped as i32;
            if (i as f64) < def.min {
                i = i.saturating_add(1);
            } else if (i as f64) > def.max {
                i = i.saturating_sub(1);
            }
            ParamValue::Int(i)
        }
        other => other,
    }
}

/// Upper bound on the shared deferred-drop scratch: the deepest call stack
/// queues at most one drop per value instruction of each frame, so the sum over
/// the main track and every fragment's instructions is a strict bound.
fn max_drops(ir: &Ir) -> usize {
    let instrs = |b: &ValueBlock| b.instrs.len();
    ir.value_blocks.iter().map(instrs).sum::<usize>()
        + ir.fragments
            .iter()
            .map(|f| f.value_blocks.iter().map(instrs).sum::<usize>())
            .sum::<usize>()
}

/// A seat-time arena failure, named so the diagnostic says which table ran out.
fn seat_arena_error(what: &str, e: crate::arena::ArenaError) -> CompileError {
    CompileError::Unsupported(format!("{what} allocation failed at seat: {e:?}"))
}

impl<T: Transcendental, const BUF: usize> Default for WorldState<T, BUF> {
    fn default() -> Self {
        Self::new(WorldConfig::default())
    }
}

/// A runtime built-in instance: the algorithm plus its shared handle count.
///
/// The count is the number of live `Value::Builtin` handles over this instance,
/// exactly like a buffer's page `Rc`. When the last handle dies the table slot
/// becomes `None` and the algorithm is dropped — so an instance lives as long as
/// anything still refers to it, which is what makes handing one out of a `runST`
/// region safe.
pub(crate) struct BuiltinInst<T: Transcendental> {
    /// The algorithm itself.
    pub(crate) algo: Box<dyn Builtin<T>>,
    /// Live handle count, shared with every `Value::Builtin` over this slot.
    pub(crate) refs: crate::arena::BuiltinRefCount,
}

/// One running `runST` region: everything it allocated.
///
/// The region OWNS what it created, by id. Release therefore visits exactly
/// those ids instead of truncating a shared table to a mark — so a region does
/// not have to be the innermost one for its state to be freed. That is what lets
/// two regions be live at once (the shape a thread per region needs); with a
/// base-mark truncation, release was LIFO by construction.
#[derive(Debug, Default)]
pub(crate) struct RegionState {
    /// Ids of the `STRef`/`STArray` cells this region allocated.
    pub(crate) cells: Vec<u32>,
    /// Stream-table slots this region created (`fromList`, `makeInputStream`,
    /// `makeOutputStream`).
    ///
    /// A PROGRAM-owned stream holds arena refs — an element list, a captured
    /// action, a captured handler — so it belongs to the region that made it and
    /// dies with it. The realized CONSOLE (`stdout`/`stderr`/`stdin`) is not
    /// here: it holds no arena refs and is the world's, shared by every region.
    pub(crate) streams: Vec<u32>,
    /// Elements this region pushed back onto a stream it does NOT own.
    ///
    /// `stdin` is the world's (it is created at seat and outlives every run), so
    /// a region cannot own it. But `unread` puts an ARENA REF into that stream's
    /// pushback, and an arena ref belongs to the region that allocated it. Without
    /// this list the ref outlives its region: measured, `pushback` grew 1,2,3,4,5
    /// across five runs of one world, and the arena's live count grew with it.
    pub(crate) pushed_back: Vec<(u32, crate::arena::ArenaRef)>,
    /// Ids of the built-in instances this region created.
    ///
    /// An instance whose handle ESCAPED the region stays alive: the entry is
    /// promoted (left in the table) because its handle count is non-zero. Only
    /// unreferenced instances are freed, so promotion needs no special case.
    pub(crate) builtins: Vec<u32>,
}

/// One ST cell: the mutable state behind an opaque region handle.
///
/// Both variants own exactly ONE arena claim per ref they hold. A cell is
/// released by `release_st_cell` when its region exits (or when a `writeSTRef`
/// overwrites it).
pub(crate) enum StCell {
    /// An `STRef s a` cell: the current value.
    Ref(crate::arena::ArenaRef),
    /// An `STArray s i e` cell: the stored bounds (a `Pair i i` value) and the
    /// flat elements in `lo..=hi` order. `runSTArray` freezes the pair into an
    /// immutable `Array` by transferring these claims.
    Array {
        /// Stored bounds as an ordinary value (`Pair i i`).
        bounds: crate::arena::ArenaRef,
        /// Flat elements, one claim each.
        elems: Vec<crate::arena::ArenaRef>,
    },
}

/// Build a single runtime built-in instance for `bi`, resolving the factory
/// from the world's FFI [`ForeignRegistry`](crate::ffi::ForeignRegistry).
///
/// The runtime `BuiltinInst` variant is selected by the registered FACTORY KIND,
/// not by the signal arity: a `Block` factory builds the `Block` variant even
/// for a multi-channel arity — the interpreter's interleaved `Block` path serves
/// those channels. Selecting by arity instead routed a multi-channel `Block`
/// factory into `build_multichannel_block`, which has no matching variant and
/// `.expect` panics.
fn build_builtin<T: Transcendental>(
    bi: &BuiltinSpec,
    foreign: Option<&crate::ffi::ForeignRegistry<T>>,
    sample_rate: f32,
    pool: Option<&mut PagePool<T>>,
) -> Result<Box<dyn Builtin<T>>, CompileError> {
    let kind = foreign.and_then(|f| f.kind(&bi.name));
    match kind {
        // No registered factory produces a multichannel instance (measured:
        // nothing in the workspace calls `register_multichannel_block`), and a
        // foreign call returns ONE value, so the multi-channel shape has no
        // representation to dispatch to. It is reported rather than silently
        // built as a SISO block.
        Some(BuiltinFactoryKind::Block) | None => {
            let mut b: Box<dyn Builtin<T>> = if let Some(ffi) = foreign {
                ffi.build_block(&bi.name, &bi.params, sample_rate, pool)
                    .ok_or_else(|| {
                        CompileError::Unsupported(format!(
                            "foreign built-in '{}' is not registered",
                            bi.name
                        ))
                    })?
            } else {
                return Err(CompileError::Unsupported(format!(
                    "unknown built-in '{}'",
                    bi.name
                )));
            };
            Algorithm::init(b.as_mut(), sample_rate);
            Ok(b)
        }
    }
}

impl<T: Transcendental, const BUF: usize> WorldState<T, BUF> {
    /// `(next_region, open_regions)` — diagnostics for the per-region tests.
    ///
    /// `next_region` only grows, so a released region's id is never handed out
    /// again; `open_regions` must be 0 after a run.
    pub fn region_counters(&self) -> (u32, usize) {
        (self.next_region, self.regions.len())
    }

    /// The region with this id, if it is still open.
    ///
    /// Lookup is by ID, not by stack depth: two regions may be live at once, so
    /// "the innermost" is not the answer to "the region holding this token".
    pub(crate) fn region_mut(&mut self, id: u32) -> Option<&mut RegionState> {
        // Regions are few and shallow; a linear scan keeps the order readable
        // and avoids a second index to keep in step.
        self.region_ids
            .iter()
            .position(|&r| r == id)
            .and_then(|i| self.regions.get_mut(i))
    }

    /// Create the built-in described by `recipe` and return its table index.
    ///
    /// This is the ONE place an algorithm comes into existence. It runs when
    /// the program reaches the creation instruction, so a site the program never
    /// executes builds nothing. A re-seat clears the table, so repeated runs
    /// start from fresh instances (that is what keeps runs independent).
    /// Create the built-in and record it in the OPEN REGION that created it.
    ///
    /// A region owns what it created by id, so its exit frees exactly that — no
    /// base mark, no truncation, so a region need not be the innermost one. An
    /// instance created outside any region is owned by the world and lives until
    /// its last handle dies.
    pub(crate) fn create_builtin(&mut self, recipe: &BuiltinSpec) -> Result<u32, CompileError> {
        let sample_rate = self.params.sample_rate;
        let algo = build_builtin(
            recipe,
            self.config.ffi.as_ref(),
            sample_rate,
            Some(&mut self.page_pool),
        )?;
        let id = self.builtins.len() as u32;
        self.builtins.push(Some(BuiltinInst {
            algo,
            refs: crate::arena::BuiltinRefCount::fresh(),
        }));
        if let Some(region) = self.regions.last_mut() {
            region.builtins.push(id);
        }
        Ok(id)
    }

    /// Free every instance no value refers to any more.
    ///
    /// A `Value::Builtin` clone acquires and its `Drop` releases, so a count of
    /// zero means nothing can reach that slot. Called after value registers are
    /// released, so it is the point where a run's dead instances are collected.
    pub(crate) fn reap_builtins(&mut self) {
        for slot in &mut self.builtins {
            if let Some(inst) = slot {
                if inst.refs.handles() == 0 {
                    *slot = None;
                }
            }
        }
    }

    /// How many built-in instances exist right now.
    ///
    /// Zero after a seat: instances are created by execution, so this counts
    /// what the program has actually built.
    pub fn builtin_instance_count(&self) -> usize {
        self.builtins.len()
    }

    /// How many built-in instances are ALIVE (their handle count is non-zero).
    ///
    /// The table keeps freed slots (`None`) so an index stays meaningful for the
    /// life of the world; this counts only the live ones.
    /// The handle count of every live instance (diagnostics).
    pub fn builtin_ref_counts(&self) -> Vec<u32> {
        self.builtins
            .iter()
            .flatten()
            .map(|i| i.refs.handles())
            .collect()
    }

    /// How many instances are still reachable from a value.
    pub fn live_builtin_count(&self) -> usize {
        self.builtins.iter().filter(|s| s.is_some()).count()
    }

    /// Release this run's per-run value registers.
    ///
    /// Value registers are per-run scratch: every occupied register holds a
    /// counted arena ref that must be released before the next run (otherwise
    /// a repeated-run value program leaks one slot per register per run and
    /// exhausts the fixed arena). Called at the very end of a run, after the
    /// result has been captured into `main`. Only the program's own registers
    /// (`0..num_value_regs`) are cleared — the pre-allocated call scratch is
    /// drained by `run_call` on every dispatch return, so its slots are
    /// already `None`.
    /// Return every page a dropped value released to the buffer pool.
    ///
    /// A value's page is released by the ARENA when the slot's count reaches
    /// zero (the arena owns no page pool — it is generic over the payload), so
    /// the world drains that list here. Called wherever values are dropped, so a
    /// page returns as soon as the last value naming it dies.
    pub(crate) fn recycle_pages(&mut self) {
        // A buffer owns its page through the handle's `Rc`, so a dropped value
        // already released it. Nothing to drain: the pool's slots stay reusable
        // because `PagePool::release` was called where the value died.
    }

    pub(crate) fn clear_value_regs(&mut self, num_value_regs: usize) {
        debug_assert!(
            self.value_regs_top == num_value_regs,
            "call scratch watermark not unwound at run end"
        );
        for r in self.value_regs.iter_mut().take(num_value_regs) {
            if let Some(r) = r.take() {
                self.arena.drop_ref(r);
            }
        }
        self.recycle_pages();
    }

    /// Set a parameter by name. RT-safe for a declared name: an in-place map
    /// write plus a dirty flag.
    ///
    /// The value is clamped against the parameter's seated declaration range
    /// (`Double` and `Int` alike); an undeclared name is stored as-is.
    ///
    /// **Allocation:** the only allocating case is an *undeclared* name, whose
    /// key is not in the map yet (it needs a fresh `String` and may grow the
    /// map). Every declared name was pre-seeded by the seat, so the live
    /// parameter path — which only ever addresses declared names — rewrites the
    /// existing entry in place.
    pub fn set_param(&mut self, name: &str, value: ParamValue) {
        let clamped = match self
            .param_names
            .get(name)
            .and_then(|&i| self.params_meta.get(i))
        {
            Some(def) => clamp_param_value(def, value),
            None => value,
        };
        match self.params.parameters.get_mut(name) {
            Some(slot) => *slot = clamped,
            // Every declared name is seeded by `fill_layout`, so a miss is
            // necessarily an undeclared name: insert it (the allocating case).
            None => {
                self.params.parameters.insert(name.to_string(), clamped);
            }
        }
        if let Some(&idx) = self.param_names.get(name) {
            if let Some(dirty) = self.params_dirty.get_mut(idx) {
                *dirty = true;
            }
        }
    }

    /// Current value of a parameter by name, from the world's named map.
    ///
    /// `sample_rate` is an ORDINARY parameter here: it is the rarest kind of
    /// name — one the map holds like any other. An undeclared name is `None`.
    pub fn param(&self, name: &str) -> Option<ParamValue> {
        self.params.parameters.get(name).cloned()
    }

    /// The runtime value of a parameter declared in the IR, resolved **by name**
    /// from the named map (an absent entry reads as `Double(0.0)`).
    pub(crate) fn param_value(&self, name: &str) -> ParamValue {
        self.params
            .parameters
            .get(name)
            .cloned()
            .unwrap_or(ParamValue::Float(0.0))
    }

    /// Metadata for all parameters (name, default, range).
    pub fn params_meta(&self) -> &[ParamDef] {
        &self.params_meta
    }

    /// Replace the console input (`stdin`) lines and rewind the stream cursor.
    ///
    /// The runner's captured console realizes the program's stdio, so the
    /// caller supplies the finite, line-oriented input that `read stdin`
    /// yields; after the lines are drained the stream reports EOF. Pushback
    /// entries left over from an earlier run are released (the stream keeps its
    /// `unread` stack across runs otherwise).
    pub fn inject_stdin(&mut self, lines: &[String]) {
        let mut stale = Vec::new();
        let slot = (STDIN_HANDLE & !STREAM_HANDLE_TAG) as usize;
        if let Some(StreamHandle::Stdin {
            lines: injected,
            pos,
            pushback,
        }) = self.streams.get_mut(slot)
        {
            injected.clear();
            injected.extend(lines.iter().cloned());
            *pos = 0;
            stale.append(pushback);
        }
        for r in stale {
            self.arena.drop_ref(r);
        }
    }

    /// How many elements the program has pushed back onto `stdin` (diagnostics).
    ///
    /// Pushback holds arena refs, so a growing count is a leak of them.
    pub fn stdin_pushback_len(&self) -> usize {
        let slot = (STDIN_HANDLE & !STREAM_HANDLE_TAG) as usize;
        match self.streams.get(slot) {
            Some(StreamHandle::Stdin { pushback, .. }) => pushback.len(),
            _ => 0,
        }
    }

    /// The result of the program's most recent run: the terminal arena ref
    /// captured by [`exec_entry`](crate::backend::interp::exec_entry) into
    /// `main`.
    ///
    /// Each run replaces the previous run's terminal, so this is the latest
    /// value-level result — the whole-buffer (`Value::Buffer`) forms are
    /// inspected with [`copy_buffer`](Self::copy_buffer). Returns `None`
    /// before the first run, after a re-seat, or when the run produced no
    /// output register.
    pub fn result(&self) -> Option<crate::arena::ArenaRef> {
        self.main
    }

    /// The last run's `IO` result: what `main :: IO t` returned.
    ///
    /// `IO` is `ST RealWorld`, and a region's rule is that **nothing crosses its
    /// boundary except the explicitly returned result** — `runST :: (forall s.
    /// ST s a) -> a` returns `a`, so `main :: IO t` returns `t`. That value is
    /// what this holds, and it is the ONLY thing a run leaves behind: everything
    /// else the IO region allocated is released when the region closes.
    ///
    /// It differs from [`result`](Self::result), which is the ENTRY's value — the
    /// `IO t` ACTION itself, captured before it is applied. A host that wants
    /// what the program computed reads this; a host that only wants to know the
    /// run finished reads `result`.
    ///
    /// `None` when the run produced no payload, or the payload could not be
    /// retained (arena exhaustion, already latched as the run's error).
    pub fn io_result(&self) -> Option<crate::arena::ArenaRef> {
        self.io_result
    }

    /// The STM store this world talks to, creating an empty one if the host
    /// supplied none.
    ///
    /// A world that never touches STM pays nothing: the field stays `None` until
    /// the first `newTVar`/`readTVar`/`writeTVar`/`atomically`.
    pub fn stm_store(&mut self) -> std::sync::Arc<crate::stm::StmStore> {
        match &self.config.stm {
            Some(s) => std::sync::Arc::clone(s),
            None => {
                let s = std::sync::Arc::new(crate::stm::StmStore::new());
                self.config.stm = Some(std::sync::Arc::clone(&s));
                s
            }
        }
    }

    /// Access to the value arena, for inspecting output values (tests, tooling).
    pub fn arena(&self) -> &Arena<Value<T>> {
        &self.arena
    }

    /// Access to the value arena for WRITING, for a host that rebuilds a value
    /// that arrived from another thread (an STM/TVar read, an actor message).
    ///
    /// The caller owns the ref count discipline: every value it allocates here
    /// is its own claim and must be released with [`Self::drop_arena_ref`].
    pub fn arena_mut(&mut self) -> &mut Arena<Value<T>> {
        &mut self.arena
    }

    /// Release one arena claim (the counterpart of [`Self::arena_mut`]).
    pub fn drop_arena_ref(&mut self, r: crate::arena::ArenaRef) {
        self.arena.drop_ref(r);
    }

    /// Forward initialisation to all single-channel block built-in instances
    /// at the world's current
    /// [`params.sample_rate`](rill_core::Params::sample_rate).
    ///
    /// The seat already initialises every block built-in, so this is only
    /// needed to re-initialise after the host changed the rate.
    pub fn init(&mut self) {
        let sample_rate = self.params.sample_rate;
        for b in self.builtins.iter_mut().flatten() {
            Algorithm::init(b.algo.as_mut(), sample_rate);
        }
    }

    /// Copy the samples of a whole-buffer run result into `dst`.
    ///
    /// Returns `true` when `dst` was filled (up to `dst.len()` or the run
    /// length, whichever is smaller); `false` when `r` is not a buffer value
    /// (a scalar/list/record value) or its buffer is gone. Intended for tests
    /// and tooling that inspect the retained buffer path.
    pub fn copy_buffer(&self, r: crate::arena::ArenaRef, dst: &mut [T]) -> bool {
        let Some(Value::Buffer(handle)) = self.arena.get(r) else {
            return false;
        };
        let n = dst.len().min(self.block_len);
        handle.with_data(|b| dst[..n].copy_from_slice(&b[..n]));
        true
    }

    /// Reset the world to its initial state.
    ///
    /// Clears the signal state (delay lines), re-initialises every built-in
    /// instance, and releases the value-track state (per-tick registers,
    /// outputs, capture cells, deferred drops) so a mid-lifetime reset cannot
    /// exhaust the fixed arena.
    ///
    /// `num_value_regs` is [`Ir::num_value_regs`]: it is the watermark the
    /// per-tick register store returns to after the value-track state is
    /// released.
    ///
    /// Kept `pub` rather than crate-private because it is the world's reset
    /// capability (its only in-workspace caller is the world's own test
    /// suite); a host-facing reset would more naturally take `&Ir` and read the
    /// register count itself.
    pub fn reset(&mut self, num_value_regs: usize) {
        for b in self.builtins.iter_mut().flatten() {
            Algorithm::reset(b.algo.as_mut());
        }
        // Release value-track state. Each occupied slot holds a counted arena
        // ref; dropping it (rather than just clearing the `Option`) keeps the
        // arena's fixed capacity consistent across mid-lifetime resets, so a
        // reset cannot exhaust the arena on a later tick.
        for r in &mut self.value_regs {
            if let Some(r) = r {
                self.arena.drop_ref(*r);
            }
            *r = None;
        }
        if let Some(r) = self.main.take() {
            self.arena.drop_ref(r);
        }
        if let Some(r) = self.io_result.take() {
            self.arena.drop_ref(r);
        }
        for frame in &mut self.cell_stack {
            for (_, r) in frame {
                self.arena.drop_ref(*r);
            }
        }
        self.cell_stack.clear();
        self.value_regs_top = num_value_regs;
        // The shared fragment-capture cells and deferred-drop scratch are
        // drained by every dispatch, but reset must still empty them (a reset
        // mid-dispatch is impossible — a single dispatcher runs the track — yet
        // a defensive clear keeps the RC accounting sound if a future
        // control-path dispatch ever appears).
        for c in self.frag_cells.drain(..) {
            self.arena.drop_ref(c);
        }
        self.frag_cells_base = 0;
        for r in self.drops_scratch.drain(..) {
            self.arena.drop_ref(r);
        }
    }
}

#[cfg(test)]
mod program_value_tests {
    use super::*;
    use crate::ir::{StateLayout, ValueLayout};

    #[test]
    fn new_program_seats_the_arena_layout() {
        let ir = Ir {
            names: Default::default(),
            decls: Vec::new(),
            exports: Vec::new(),
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: Vec::new(),
            value_blocks: Vec::new(),
            value_entry: 0,
            num_value_regs: 0,
            result_reg: 0,
            value_funcs: Vec::new(),
            fragments: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dicts: Vec::new(),
            dict_gaps: Vec::new(),
        };
        let mut world = WorldState::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).expect("seat");
        assert_eq!(world.arena.capacity(), 4);
    }

    #[test]
    fn seat_marks_a_preseeded_param_pending_for_the_builtin_push() {
        // A value supplied BEFORE the seat must reach a built-in bound to that
        // parameter: the built-in is constructed from the IR defaults, so the
        // seat marks every pre-supplied parameter dirty and the next run pushes
        // it (`push_builtin_params`). Without this, a pre-seeded world would
        // read the new value through `?name` but the bound built-in would keep
        // its constructed default.
        let ir = Ir {
            names: Default::default(),
            decls: Vec::new(),
            exports: Vec::new(),
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: vec![ParamDef {
                name: "level".to_string(),
                default: 0.0,
                min: f64::NEG_INFINITY,
                max: f64::INFINITY,
            }],
            value_blocks: Vec::new(),
            value_entry: 0,
            num_value_regs: 0,
            result_reg: 0,
            value_funcs: Vec::new(),
            fragments: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dicts: Vec::new(),
            dict_gaps: Vec::new(),
        };
        let mut preseeded = WorldState::<f32, 256>::new(WorldConfig {
            params: rill_core::Params::new(44_100.0),
            ..WorldConfig::default()
        });
        preseeded.set_param("level", ParamValue::Float(0.5));
        preseeded.seat(&ir).expect("seat");
        assert_eq!(preseeded.param("level"), Some(ParamValue::Float(0.5)));
        assert!(
            preseeded.params_dirty[0],
            "a pre-supplied value is an initial state and must be pushed"
        );

        let mut defaulted = WorldState::<f32, 256>::new(WorldConfig {
            params: rill_core::Params::new(44_100.0),
            ..WorldConfig::default()
        });
        defaulted.seat(&ir).expect("seat");
        assert_eq!(defaulted.param("level"), Some(ParamValue::Float(0.0)));
        assert!(
            !defaulted.params_dirty[0],
            "a seeded default already matches the built-in's construction"
        );
        assert_eq!(
            defaulted.params.sample_rate, 44_100.0,
            "the world's pre-seeded rate survives the seat"
        );
    }

    #[test]
    fn set_param_clamps_to_the_declared_range() {
        let ir = Ir {
            names: Default::default(),
            decls: Vec::new(),
            exports: Vec::new(),
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: vec![ParamDef {
                name: "cutoff".to_string(),
                default: 1.0,
                min: 0.0,
                max: 2.0,
            }],
            value_blocks: Vec::new(),
            value_entry: 0,
            num_value_regs: 0,
            result_reg: 0,
            value_funcs: Vec::new(),
            fragments: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dicts: Vec::new(),
            dict_gaps: Vec::new(),
        };
        let mut world = WorldState::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).expect("seat");

        world.set_param("cutoff", ParamValue::Float(9.0));
        assert_eq!(world.param("cutoff"), Some(ParamValue::Float(2.0)));
        world.set_param("cutoff", ParamValue::Float(-9.0));
        assert_eq!(world.param("cutoff"), Some(ParamValue::Float(0.0)));
        // Integers are clamped too: an out-of-range `Int` must not slip past
        // the range, while an in-range one keeps its variant and value.
        world.set_param("cutoff", ParamValue::Int(9));
        assert_eq!(world.param("cutoff"), Some(ParamValue::Int(2)));
        world.set_param("cutoff", ParamValue::Int(-9));
        assert_eq!(world.param("cutoff"), Some(ParamValue::Int(0)));
        world.set_param("cutoff", ParamValue::Int(1));
        assert_eq!(world.param("cutoff"), Some(ParamValue::Int(1)));
        // An undeclared name is stored as-is (no declaration to clamp against).
        world.set_param("other", ParamValue::Float(9.0));
        assert_eq!(world.param("other"), Some(ParamValue::Float(9.0)));
    }

    #[test]
    fn seat_clamps_a_preseeded_param_to_the_declared_range() {
        // A value supplied before the seat cannot be clamped — the declaration
        // is not known yet — so `fill_layout` applies the clamp when it meets
        // the caller's entry. An in-range pre-seed is the identity and stays
        // untouched; an out-of-range one is pulled into the declared range.
        let ir = Ir {
            names: Default::default(),
            decls: Vec::new(),
            exports: Vec::new(),
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: vec![ParamDef {
                name: "level".to_string(),
                default: 1.0,
                min: 0.0,
                max: 2.0,
            }],
            value_blocks: Vec::new(),
            value_entry: 0,
            num_value_regs: 0,
            result_reg: 0,
            value_funcs: Vec::new(),
            fragments: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dicts: Vec::new(),
            dict_gaps: Vec::new(),
        };
        let mut out_of_range = WorldState::<f32, 256>::new(WorldConfig::default());
        out_of_range.set_param("level", ParamValue::Float(9.0));
        out_of_range.seat(&ir).expect("seat");
        assert_eq!(
            out_of_range.param("level"),
            Some(ParamValue::Float(2.0)),
            "the seated declaration range applies to a pre-seat value"
        );
        assert!(
            out_of_range.params_dirty[0],
            "a clamped pre-supplied value is still an initial state and must be pushed"
        );

        let mut in_range = WorldState::<f32, 256>::new(WorldConfig::default());
        in_range.set_param("level", ParamValue::Float(0.25));
        in_range.seat(&ir).expect("seat");
        assert_eq!(
            in_range.param("level"),
            Some(ParamValue::Float(0.25)),
            "clamping an in-range pre-seed is the identity"
        );
    }

    #[test]
    fn reset_drops_value_track_refs() {
        let ir = Ir {
            names: Default::default(),
            decls: Vec::new(),
            exports: Vec::new(),
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: Vec::new(),
            value_blocks: Vec::new(),
            value_entry: 0,
            num_value_regs: 0,
            result_reg: 0,
            value_funcs: Vec::new(),
            fragments: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dicts: Vec::new(),
            dict_gaps: Vec::new(),
        };
        let mut world = WorldState::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).expect("seat");
        // Two counted refs to the same value: one per value register and
        // cell-stack frame. (There is no third store: per-tick value-state
        // slots are gone with the legacy tick model.)
        let r = world.arena.alloc(crate::arena::Value::Int(1)).unwrap();
        world.value_regs.push(Some(r));
        let r2 = world.arena.copy(r).unwrap();
        world.cell_stack.push(vec![(0, r2)]);
        world.reset(ir.num_value_regs);
        assert_eq!(world.value_regs[0], None);
        assert_eq!(world.cell_stack.len(), 0);
        assert_eq!(world.arena.rc(r), 0, "all refs dropped, slot freed");
    }
}
