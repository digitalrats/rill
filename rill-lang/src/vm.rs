//! Execution state (`Vm`) around the external-world state ([`WorldState`]).
//!
//! [`WorldState`] holds ONLY the external-world effect state threaded by `IO`:
//! the stream table, captured console, built-in instances, parameter store, STM
//! store/log and the fork queue. The memory manager ([`Heap`]) and the value
//! machine state ([`Machine`]) are execution state, not world state, so they
//! live here instead.
//!
//! A [`Vm`] owns the external world by value and derefs to it, so callers that
//! touch external state (`params`, `stdout`, `stm_store`, …) keep the same
//! field/method syntax while the executor receives one `&mut Vm`.

use rill_core::math::Transcendental;
use rill_core::memory::PagePool;
use rill_core::traits::{Algorithm, ParamValue};

use crate::arena::{Arena, ArenaRef, BufferPool, Value};
use crate::error::CompileError;
use crate::ir::{BuiltinSpec, Ir};
use crate::program::{build_builtin, BuiltinInst, Heap, Machine, WorldConfig, WorldState};

/// The execution state: memory manager, value machine, and the external world.
pub(crate) struct Vm<T: Transcendental, const BUF: usize> {
    /// The memory manager: arena, page source, buffer pool, ST regions.
    pub(crate) heap: Heap<T, BUF>,
    /// The execution state of the value-track machine.
    pub(crate) machine: Machine,
    /// External-world state: streams, console, builtins, params, STM, forks.
    pub(crate) world: WorldState<T, BUF>,
    /// Legacy old-path terminal register (the evaluated entry binding).
    pub(crate) main: Option<ArenaRef>,
    /// Legacy old-path IO payload retained past the run.
    pub(crate) io_result: Option<ArenaRef>,
}

impl<T: Transcendental, const BUF: usize> std::ops::Deref for Vm<T, BUF> {
    type Target = WorldState<T, BUF>;

    fn deref(&self) -> &Self::Target {
        &self.world
    }
}

impl<T: Transcendental, const BUF: usize> std::ops::DerefMut for Vm<T, BUF> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.world
    }
}

impl<T: Transcendental, const BUF: usize> Vm<T, BUF> {
    /// A fresh execution context around a fresh external world.
    pub(crate) fn new(config: WorldConfig<T>) -> Self {
        let page_limit_bytes = config.page_limit_bytes;
        Self {
            heap: Heap::new(page_limit_bytes),
            machine: Machine::default(),
            world: WorldState::new(config),
            main: None,
            io_result: None,
        }
    }

    /// Wrap an existing external world in a fresh execution context.
    pub(crate) fn from_world(world: WorldState<T, BUF>) -> Self {
        let page_limit_bytes = world.config.page_limit_bytes;
        Self {
            heap: Heap::new(page_limit_bytes),
            machine: Machine::default(),
            world,
            main: None,
            io_result: None,
        }
    }

    /// Number of pre-allocated value registers: the program's own registers
    /// (`ir.num_value_regs`) plus the function-call scratch
    /// (`ir.max_call_regs`). Exposed for layout inspection (tests, tooling).
    pub(crate) fn value_regs_len(&self) -> usize {
        self.machine.value_regs.len()
    }

    /// Number of program-level signal buffers (`ir.num_buffers`).
    pub(crate) fn buffer_pages(&self) -> usize {
        self.heap.page_pool.capacity()
    }

    /// Seat this context for `ir`: assemble every structural table the program
    /// needs, resolving built-ins against the world's own
    /// [`ffi`](WorldConfig::ffi) registry.
    pub(crate) fn seat(&mut self, ir: &Ir) -> Result<(), CompileError> {
        self.heap.page_pool = self.alloc_page_budget(ir);
        self.world.builtins.clear();
        self.fill_layout(ir)?;
        Ok(())
    }

    /// Size the IR-derived structural tables: the register store, the arena,
    /// the parameter metadata and the dictionary table.
    fn fill_layout(&mut self, ir: &Ir) -> Result<(), CompileError> {
        self.main = None;
        self.machine.layout(ir);
        self.heap.regions.clear();
        self.heap.region_ids.clear();
        self.heap.next_region = 0;
        self.heap.st_cells.clear();
        self.heap.block_len = 0;
        self.world.params_meta = ir.params.clone();
        self.world.param_names = ir
            .params
            .iter()
            .enumerate()
            .map(|(idx, def)| (def.name.clone(), idx))
            .collect();
        self.world.params_dirty = vec![false; ir.params.len()];
        for (idx, def) in ir.params.iter().enumerate() {
            match self.world.params.parameters.entry(def.name.clone()) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(ParamValue::Float(def.default as f32));
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    let current = slot.get().clone();
                    *slot.get_mut() = crate::program::clamp_param_value(def, current);
                    if let Some(dirty) = self.world.params_dirty.get_mut(idx) {
                        *dirty = true;
                    }
                }
            }
        }
        let growable = self.world.config.growable || ir.suspends_calls();
        let mut arena = Arena::with_source(
            ir.value_state.capacity,
            std::rc::Rc::clone(&self.heap.pages),
        );
        arena.pool = BufferPool::new(ir.value_state.buffer_budget, growable);
        self.heap.arena = arena;
        Ok(())
    }

    /// The buffer pool for this seat: a view over the world's page source.
    fn alloc_page_budget(&self, _ir: &Ir) -> PagePool<T> {
        PagePool::new(std::rc::Rc::clone(&self.heap.pages), BUF)
    }

    /// Create the built-in described by `recipe` and return its table index.
    pub(crate) fn create_builtin(&mut self, recipe: &BuiltinSpec) -> Result<u32, CompileError> {
        let sample_rate = self.world.params.sample_rate;
        let Self { heap, world, .. } = self;
        let algo = build_builtin(
            recipe,
            world.config.ffi.as_ref(),
            sample_rate,
            Some(&mut heap.page_pool),
        )?;
        let id = world.builtins.len() as u32;
        world.builtins.push(Some(BuiltinInst {
            algo,
            refs: crate::arena::BuiltinRefCount::fresh(),
        }));
        if let Some(region) = heap.regions.last_mut() {
            region.builtins.push(id);
        }
        Ok(id)
    }

    /// Free every instance no value refers to any more.
    pub(crate) fn reap_builtins(&mut self) {
        for slot in &mut self.world.builtins {
            if let Some(inst) = slot {
                if inst.refs.handles() == 0 {
                    *slot = None;
                }
            }
        }
    }

    /// Retained hook called after run-end register cleanup.
    pub(crate) fn recycle_pages(&mut self) {}

    /// Release the FRAME a run walked, `0..num_value_regs`.
    pub(crate) fn clear_value_regs(&mut self, num_value_regs: usize) {
        debug_assert!(
            self.machine.value_regs_top == num_value_regs,
            "call scratch watermark not unwound at run end"
        );
        for r in self.machine.value_regs.iter_mut().take(num_value_regs) {
            if let Some(r) = r.take() {
                self.heap.arena.drop_ref(r);
            }
        }
        self.recycle_pages();
    }

    /// The result of the program's most recent run (legacy old-path terminal).
    pub(crate) fn result(&self) -> Option<ArenaRef> {
        self.main
    }

    /// The last run's `IO` result (legacy old-path payload).
    pub(crate) fn io_result(&self) -> Option<ArenaRef> {
        self.io_result
    }

    /// Replace the console input (`stdin`) lines and rewind the stream cursor.
    pub(crate) fn inject_stdin(&mut self, lines: &[String]) {
        let mut stale = Vec::new();
        let slot = (crate::program::STDIN_HANDLE & !crate::program::STREAM_HANDLE_TAG) as usize;
        if let Some(crate::program::StreamHandle::Stdin {
            lines: injected,
            pos,
            pushback,
        }) = self.world.streams.get_mut(slot)
        {
            injected.clear();
            injected.extend(lines.iter().cloned());
            *pos = 0;
            stale.append(pushback);
        }
        for r in stale {
            self.heap.arena.drop_ref(r);
        }
    }

    /// A `String` value rendered as HOST TEXT.
    pub(crate) fn text_of(&self, r: ArenaRef) -> Option<String> {
        let arena = self.arena();
        match arena.get(r)? {
            Value::Nil => Some(String::new()),
            Value::Cons(_, _) => {
                let mut out = String::new();
                let mut cur = Some(r);
                while let Some(c) = cur {
                    match arena.get(c)? {
                        Value::Nil => break,
                        Value::Cons(head, tail) => {
                            match arena.get(*head)? {
                                Value::Sum(0, fields) if !fields.is_empty() => {
                                    match arena.get(fields[0])? {
                                        Value::IntHash(cp) => out.push(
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

    /// Access to the value arena, for inspecting output values.
    pub(crate) fn arena(&self) -> &Arena<Value<T>> {
        self.heap.arena()
    }

    /// Access to the value arena for writing.
    pub(crate) fn arena_mut(&mut self) -> &mut Arena<Value<T>> {
        self.heap.arena_mut()
    }

    /// Release one arena claim.
    pub(crate) fn drop_arena_ref(&mut self, r: ArenaRef) {
        self.heap.arena.drop_ref(r);
    }

    /// `(next_region, open_regions)` — diagnostics for the per-region tests.
    pub(crate) fn region_counters(&self) -> (u32, usize) {
        self.heap.region_counters()
    }

    /// Copy the samples of a whole-buffer value into `dst`.
    pub(crate) fn copy_buffer(&self, r: ArenaRef, dst: &mut [T]) -> bool {
        self.heap.copy_buffer(r, dst)
    }

    /// Forward initialisation to all block built-in instances.
    pub(crate) fn init(&mut self) {
        let sample_rate = self.world.params.sample_rate;
        for b in self.world.builtins.iter_mut().flatten() {
            Algorithm::init(b.algo.as_mut(), sample_rate);
        }
    }

    /// Reset the execution context to its initial state.
    pub(crate) fn reset(&mut self, num_value_regs: usize) {
        for b in self.world.builtins.iter_mut().flatten() {
            Algorithm::reset(b.algo.as_mut());
        }
        for r in &mut self.machine.value_regs {
            if let Some(r) = r {
                self.heap.arena.drop_ref(*r);
            }
            *r = None;
        }
        if let Some(r) = self.main.take() {
            self.heap.arena.drop_ref(r);
        }
        if let Some(r) = self.io_result.take() {
            self.heap.arena.drop_ref(r);
        }
        self.machine.value_regs_top = num_value_regs;
        for c in self.machine.frag_cells.drain(..) {
            self.heap.arena.drop_ref(c);
        }
        self.machine.frag_cells_base = 0;
        for r in self.machine.drops_scratch.drain(..) {
            self.heap.arena.drop_ref(r);
        }
    }
}

/// Helper for the diagnostics: built-in instance counts.
impl<T: Transcendental, const BUF: usize> Vm<T, BUF> {
    /// How many built-in instances exist right now.
    pub(crate) fn builtin_instance_count(&self) -> usize {
        self.world.builtins.len()
    }

    /// The handle count of every live instance.
    pub(crate) fn builtin_ref_counts(&self) -> Vec<u32> {
        self.world
            .builtins
            .iter()
            .flatten()
            .map(|i| i.refs.handles())
            .collect()
    }

    /// How many instances are still reachable from a value.
    pub(crate) fn live_builtin_count(&self) -> usize {
        self.world.builtins.iter().filter(|s| s.is_some()).count()
    }
}

impl<T: Transcendental, const BUF: usize> Default for Vm<T, BUF> {
    fn default() -> Self {
        Self::new(WorldConfig::default())
    }
}
