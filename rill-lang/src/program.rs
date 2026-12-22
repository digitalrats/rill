//! `WorldState<T, BUF>` — the runtime realization of a compiled rill-lang
//! program's world.
//!
//! The compiled [`Ir`] is pure code; the world holds every piece of mutable
//! EXTERNAL-WORLD state (streams, console, built-in instances, parameters, STM,
//! forks). Memory and value-machine state live on [`Vm`](crate::vm::Vm), which
//! owns the world by value and derefs to it. The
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

/// Tag distinguishing a stream handle from an `ST` region/cell handle in the
/// shared `Value::Opaque(u32)` payload space. Stream handles occupy the high
/// half; region ids and `STRef` cell ids stay below it.
pub(crate) const STREAM_HANDLE_TAG: u32 = 1 << 31;

/// The moniker of the root/current world in the state-handle table. A world
/// value is identified by this moniker; region ids live in their own namespace.
pub(crate) const WORLD_TOKEN: u32 = 0;

/// What a `State#` handle names. World monikers and region ids are distinct
/// kinds: a handle is an index into `Heap::states`, never a raw region id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateKind {
    /// The world value's moniker (root/current world).
    World,
    /// A scoped region state, carrying its arena region id.
    Region(u32),
    /// A handle whose region/world has already been destroyed.
    Closed,
}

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
    /// pushback stack (`unRead`/`atEOF`).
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
/// The default ceiling on a world's paged memory, in bytes.
///
/// Sized to hold a FINITE lazy computation comfortably while still refusing a
/// divergent one. The arena's build-time bound is already generous (MEASURED:
/// `show 1.5` allocates 79 728 slots, `show [1.0,2.0,3.0]` 157 544), and this
/// ceiling is several times the largest bound measured, so a program that merely
/// needs more room than its build-time estimate gets it, while `loop x = loop x`
/// reaches the ceiling and latches the `ProcessError` the language promises
/// instead of exhausting the machine.
///
/// A `Slot<Value>` is 56 bytes and the arena pages at 256 slots, so this is
/// 64 MiB of slots plus room for payload and sample pages.
pub const DEFAULT_PAGE_LIMIT_BYTES: usize = 512 * 1024 * 1024;

/// The config carries **policy and external wiring only — no storage sizes**.
/// Every structural size is read from the compiled [`Ir`] at
/// [`seat`](WorldState::seat) time (the register store from
/// `ir.num_value_regs + ir.max_call_regs`, the arena from
/// `ir.value_state.capacity`), so a world can never be sized by a guess that
/// disagrees with the program it runs. Buffer pages are NOT sized from the IR:
/// a page is taken by the constructor that builds a buffer.
///
/// [`Default`] carries the caller-independent policy: no ceiling override beyond
/// [`DEFAULT_PAGE_LIMIT_BYTES`], no FFI registry is attached, and the parameter
/// bag is empty. Whether the arena may GROW is read from the program at seat
/// time, not fixed here — a lazy program's bound cannot be predicted and a
/// strict program's should stay hard.
pub struct WorldConfig<T: Transcendental> {
    /// Whether the value arena and its payload-buffer pool may append pages
    /// when a run outgrows the IR's build-time bound.
    ///
    /// `false` keeps the bound hard: an overrun latches a `ProcessError`
    /// (RT-safe). `true` appends pages instead of failing, up to
    /// [`page_limit_bytes`](Self::page_limit_bytes).
    ///
    /// **The default follows the PROGRAM, not the build.** A program lowered
    /// under the lazy model ([`Ir::suspends_calls`](crate::ir::Ir::suspends_calls))
    /// keeps every thunk's memo cell and forced result live for the thunk's
    /// lifetime, so a build-time bound cannot predict its peak. MEASURED on
    /// `countdown 2000.0` in complete mode, which succeeds under GHC but latched
    /// "resource exhausted" here. A strict program has no such state, so its
    /// bound is exact and growth buys nothing while hiding an overrun that
    /// should be reported. A caller can override either way.
    ///
    /// **A ceiling is still required.** Growth with no limit turns divergence
    /// into an OOM instead of the latched `ProcessError` the language promises:
    /// MEASURED with `growable-arena` and no ceiling, two tests that exhaust a
    /// bounded arena on purpose (`bool_data_type::od_25_short_circuit_comes_from_
    /// laziness`, `io_runner::bounded_memory_overflow_is_a_clean_error`)
    /// allocated past 100 GiB and the process was killed.
    ///
    /// **Growth is safe on the RT path and needs no heap allocation.** A page
    /// comes from the world's [`PageSource`](rill_core::memory::PageSource), the
    /// one byte allocator every paged consumer shares, and pages are carved from
    /// fixed-size, address-stable blocks — appending one neither moves an
    /// existing page nor copies the slots already in the arena. The earlier
    /// caveat that growth panics for a non-power-of-two capacity (FU-1) is
    /// RESOLVED and MEASURED: `Arena::alloc_slots` derives the page size with
    /// `capacity.next_power_of_two().min(256)`, so `chunk_cap` is always a power
    /// of two, and a grown arena at capacity 300 (`2` pages, the last holding
    /// 44) keeps every pre-growth value readable and returns the new slot.
    pub growable: bool,
    /// Ceiling, in BYTES, on every page the world's one
    /// [`PageSource`](rill_core::memory::PageSource) creates.
    ///
    /// The arena's slots, payload buffers and sample buffers all carve their
    /// pages from that source, so this is a ceiling on the world's paged memory
    /// as a whole. [`DEFAULT_PAGE_LIMIT_BYTES`] is the default.
    ///
    /// It exists because [`growable`](Self::growable) alone turns a divergent
    /// program into an OOM instead of the latched `ProcessError` the language
    /// promises: MEASURED on `bool_data_type::od_25_short_circuit_comes_from_
    /// laziness` and `io_runner::bounded_memory_overflow_is_a_clean_error`,
    /// which exhaust a bounded arena on purpose — with unbounded growth those
    /// two allocated past 100 GiB and the process died. A ceiling keeps growth
    /// useful for a FINITE program (a deep recursion that needs more room) while
    /// leaving divergence an error.
    ///
    /// The limit is charged on page CREATION, never on reuse, so a program that
    /// recycles pages is never refused for having been large once.
    pub page_limit_bytes: usize,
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
            // A lazy program's bound cannot be predicted at build time, so it
            // grows; a strict program's can, so growth would only hide an
            // overrun that must be reported. `seat` overrides this from the IR —
            // see `WorldConfig::growable` — because the program is what decides.
            growable: cfg!(feature = "growable-arena"),
            page_limit_bytes: DEFAULT_PAGE_LIMIT_BYTES,
            ffi: None,
            stm: None,
            params: rill_core::Params::default(),
        }
    }
}

/// The memory manager of one world: arena, page source, sample buffer pool,
/// ST regions and their cell tables.
///
/// Kept SEPARATE from [`WorldState`]: allocation is an ambient side effect of
/// execution (like a heap), not part of the external-world state threaded by
/// `IO`. [`Vm`](crate::vm::Vm) owns one as `heap`.
pub(crate) struct Heap<T: Transcendental, const BUF: usize> {
    /// The world's ONE byte source. Every paged consumer carves from it: the
    /// value arena's slot pages now, the sample buffers and the payload pool as
    /// they are converted. A world that carves nothing owns an empty source.
    pub(crate) pages: std::rc::Rc<std::cell::UnsafeCell<rill_core::memory::PageSource>>,
    /// Value arena (fixed capacity from IR), carved from [`Self::pages`].
    pub(crate) arena: Arena<Value<T>>,
    /// One `RegionHandle<T>` per buffer value, each carved at length `BUF` from
    /// the page pool. Mutation is in-place via `with_data_mut`.
    pub(crate) page_pool: rill_core::memory::PagePool<T>,
    /// Current tick's processing length (the external output slice length),
    /// stored so whole-buffer value ops operate on exactly `n` samples.
    pub(crate) block_len: usize,
    /// Runtime ST regions, one per `runST` currently executing.
    pub(crate) regions: Vec<RegionState>,
    /// The id of each open region, parallel to [`Self::regions`].
    pub(crate) region_ids: Vec<u32>,
    /// The next region id to hand out. Only grows.
    pub(crate) next_region: u32,
    /// The ST cell table.
    pub(crate) st_cells: Vec<Option<StCell>>,
    /// State-handle table: `State#` payloads index this table, which records
    /// whether a handle names a world or a region. `WORLD_TOKEN` is the root
    /// world's moniker at index 0.
    pub(crate) states: Vec<StateKind>,
    /// The current world's region stack: index 0 is the world's root region,
    /// later entries are child regions opened on demand by nested IO actions.
    pub(crate) world_region_stack: Vec<u32>,
}

impl<T: Transcendental, const BUF: usize> Heap<T, BUF> {
    pub(crate) fn new(page_limit_bytes: usize) -> Self {
        Self {
            pages: std::rc::Rc::new(std::cell::UnsafeCell::new(
                rill_core::memory::PageSource::with_limit(page_limit_bytes),
            )),
            arena: Arena::with_capacity(0),
            page_pool: rill_core::memory::PagePool::new(
                std::rc::Rc::new(std::cell::UnsafeCell::new(
                    rill_core::memory::PageSource::new(),
                )),
                0,
            ),
            block_len: 0,
            regions: Vec::new(),
            region_ids: Vec::new(),
            next_region: 0,
            st_cells: Vec::new(),
            states: vec![StateKind::World],
            world_region_stack: Vec::new(),
        }
    }

    /// Access to the value arena, for inspecting output values.
    pub fn arena(&self) -> &Arena<Value<T>> {
        &self.arena
    }

    /// Mutable access to the value arena.
    pub fn arena_mut(&mut self) -> &mut Arena<Value<T>> {
        &mut self.arena
    }

    /// `(next_region, open_regions)` — diagnostics for per-region tests.
    pub fn region_counters(&self) -> (u32, usize) {
        (self.next_region, self.regions.len())
    }

    /// The region with this id, if it is still open.
    pub(crate) fn region_mut(&mut self, id: u32) -> Option<&mut RegionState> {
        self.region_ids
            .iter()
            .position(|&r| r == id)
            .and_then(|i| self.regions.get_mut(i))
    }

    /// Copy the samples of a whole-buffer value into `dst`.
    pub fn copy_buffer(&self, r: crate::arena::ArenaRef, dst: &mut [T]) -> bool {
        let Some(Value::Buffer(handle)) = self.arena.get(r) else {
            return false;
        };
        let n = dst.len().min(self.block_len);
        handle.with_data(|b| dst[..n].copy_from_slice(&b[..n]));
        true
    }

    /// Release one arena claim.
    pub fn drop_ref(&mut self, r: crate::arena::ArenaRef) {
        self.arena.drop_ref(r);
    }
}

/// The execution state of the value-track machine: registers, capture cells,
/// deferred drops, the latched fault, and the explicit frame stack.
///
/// This is NOT part of [`WorldState`]'s external-world state — it belongs to a
/// single evaluation of `main` as a value. It is kept as a separate struct so
/// the machine can be driven without touching the world's I/O state.
#[derive(Default)]
pub(crate) struct Machine {
    /// Per-run value registers: the program's own registers followed by the
    /// pre-allocated call scratch (see [`Self::value_regs_top`]).
    pub(crate) value_regs: Vec<Option<crate::arena::ArenaRef>>,
    /// Watermark for the pre-allocated call scratch.
    pub(crate) value_regs_top: usize,
    /// Shared capture-cell store for function fragments.
    pub(crate) frag_cells: Vec<Option<crate::arena::ArenaRef>>,
    /// Base index of the currently-executing fragment's capture cells.
    pub(crate) frag_cells_base: usize,
    /// Shared deferred-drop scratch.
    pub(crate) drops_scratch: Vec<crate::arena::ArenaRef>,
    /// Runtime value-track error (capacity overflow / latched fault).
    pub(crate) value_error: Option<ProcessError>,
    /// A `retry` was reached inside the transaction currently running.
    pub(crate) retry_pending: bool,
    /// Explicit STG machine continuation stack (new-backend state).
    pub(crate) frames: Vec<crate::backend::stg::machine::Frame>,
    /// The value currently held by the new-backend machine.
    pub(crate) held: Option<crate::arena::ArenaRef>,
    /// Cells memoized during the current forcing chase (cycle detection).
    pub(crate) forcing_seen: Vec<crate::arena::ArenaRef>,
}

impl Machine {
    pub(crate) fn layout(&mut self, ir: &Ir) {
        self.value_regs = vec![None; ir.num_value_regs + ir.max_call_regs];
        self.value_regs_top = 0;
        self.frag_cells = Vec::with_capacity(max_frag_cells(ir));
        self.frag_cells_base = 0;
        self.drops_scratch = Vec::with_capacity(max_drops(ir));
        self.value_error = None;
        self.frames.clear();
        self.held = None;
        self.forcing_seen.clear();
    }
}

/// The runtime realization of `realWorld`: the EXTERNAL-WORLD effect state.
///
/// `main : IO ()` threads the opaque `World` token for ordering only; the state
/// the effects actually mutate lives here. The world owns the memory-stream
/// table and the captured stdio console, the signal runtime (built-in
/// instances), the foreign factory registry, the parameter store and its
/// metadata, the STM store/log and the fork queue. Memory management (`Heap`)
/// and the value machine (`Machine`) are execution state and live on
/// [`Vm`](crate::vm::Vm), which embeds a `WorldState`. The compiled [`Ir`] is
/// pure code and lives outside both; every executor function takes
/// `(&Ir, &mut Vm)`. The runner captures the console (`stdout`/`stderr`) so
/// tests and drivers can assert on it, and injects the console input
/// (`stdin`).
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
    /// Live built-in instances, GROWING as the program executes.
    pub(crate) builtins: Vec<Option<BuiltinInst<T>>>,
    /// The world's parameter store: `sample_rate` plus the named parameter map.
    pub params: rill_core::Params,
    /// Dirty flags: true when a parameter was changed since the last push to
    /// the bound built-in. Parallel to [`Ir::params`](crate::ir::Ir::params).
    pub(crate) params_dirty: Vec<bool>,
    /// Parameter declarations (name, default, range), sourced from the IR at
    /// seat.
    pub(crate) params_meta: Vec<ParamDef>,
    /// Name → index into [`Self::params_meta`] / [`Self::params_dirty`], built
    /// at seat.
    pub(crate) param_names: HashMap<String, usize>,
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
            builtins: Vec::new(),
            params,
            params_dirty: Vec::new(),
            params_meta: Vec::new(),
            param_names: HashMap::new(),
            tx: None,
            forked: Vec::new(),
        }
    }

    /// The configuration this world was created with.
    pub fn config(&self) -> &WorldConfig<T> {
        &self.config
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
pub(crate) fn clamp_param_value(def: &ParamDef, value: ParamValue) -> ParamValue {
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
    // Every declaration's own track, not a flat entry track: a module may
    // export several, and each contributes instructions to drop.
    ir.decls
        .iter()
        .filter_map(|d| d.fragment.as_ref())
        .flat_map(|t| t.blocks_ref().iter())
        .map(instrs)
        .sum::<usize>()
        + ir.fragments
            .iter()
            .map(|f| f.blocks_ref().iter().map(instrs).sum::<usize>())
            .sum::<usize>()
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
    /// This region's ARENA TAG: every slot allocated while it was open carries
    /// it, and closing the region destroys them all regardless of refcount.
    ///
    /// This is the region's reason to exist. The lists below are NOT ownership:
    /// they only keep the tables that live OUTSIDE the arena (`st_cells`,
    /// `streams`, `builtins`) consistent with it, and they shrink to nothing as
    /// those tables learn to store materialized Rust values instead of arena
    /// refs.
    pub(crate) id: u32,
    /// The `State#` handle allocated for this region, if it is a region state
    /// (ST/STM). Root IO regions are owned by a world moniker instead.
    pub(crate) state_handle: Option<u32>,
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
    /// a region cannot own it. But `unRead` puts an ARENA REF into that stream's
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
    /// An `STArray s i e` cell: the stored bounds (a `Tuple2 i i` value) and the
    /// flat elements in `lo..=hi` order. `runSTArray` freezes the pair into an
    /// immutable `Array` by transferring these claims.
    Array {
        /// Stored bounds as an ordinary value (`Tuple2 i i`).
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
pub(crate) fn build_builtin<T: Transcendental>(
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
}

#[cfg(test)]
mod program_value_tests {
    use super::*;
    use crate::ir::{StateLayout, ValueLayout};
    use crate::vm::Vm;

    #[test]
    fn new_program_seats_the_arena_layout() {
        let ir = Ir {
            module: 0,
            names: Default::default(),
            decls: Vec::new(),
            exports: Vec::new(),
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: Vec::new(),
            num_value_regs: 0,
            fragments: Vec::new(),
            dicts: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dict_gaps: Vec::new(),
        };
        let mut world = Vm::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).expect("seat");
        assert_eq!(world.arena().capacity(), 4);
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
            module: 0,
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
            num_value_regs: 0,
            fragments: Vec::new(),
            dicts: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dict_gaps: Vec::new(),
        };
        let mut preseeded = Vm::<f32, 256>::new(WorldConfig {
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

        let mut defaulted = Vm::<f32, 256>::new(WorldConfig {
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
            module: 0,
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
            num_value_regs: 0,
            fragments: Vec::new(),
            dicts: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dict_gaps: Vec::new(),
        };
        let mut world = Vm::<f32, 256>::new(WorldConfig::default());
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
            module: 0,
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
            num_value_regs: 0,
            fragments: Vec::new(),
            dicts: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dict_gaps: Vec::new(),
        };
        let mut out_of_range = Vm::<f32, 256>::new(WorldConfig::default());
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

        let mut in_range = Vm::<f32, 256>::new(WorldConfig::default());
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
            module: 0,
            names: Default::default(),
            decls: Vec::new(),
            exports: Vec::new(),
            state: StateLayout::default(),
            builtins: Vec::new(),
            params: Vec::new(),
            num_value_regs: 0,
            fragments: Vec::new(),
            dicts: Vec::new(),
            array_hole_frag: None,
            max_call_regs: 0,
            value_state: ValueLayout {
                capacity: 4,
                buffer_budget: 0,
            },
            num_buffers: 0,
            dict_gaps: Vec::new(),
        };
        let mut world = Vm::<f32, 256>::new(WorldConfig::default());
        world.seat(&ir).expect("seat");
        // ONE counted ref, held by a value register. (There is no second
        // store: per-tick value-state slots are gone with the legacy tick
        // model, and the cell-stack frames went with `ValuePushScope`.)
        let r = world
            .heap
            .arena
            .alloc(crate::arena::Value::IntHash(1))
            .unwrap();
        world.machine.value_regs.push(Some(r));
        world.reset(ir.num_value_regs);
        assert_eq!(world.machine.value_regs[0], None);
        assert_eq!(world.heap.arena.rc(r), 0, "all refs dropped, slot freed");
    }
}
