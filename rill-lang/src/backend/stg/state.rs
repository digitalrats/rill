//! Leaf state/effect builtins over explicit `State#` tokens.
//!
//! Every operation here is a LEAF function over already-evaluated values: it
//! never applies a language closure and never resumes the machine. The public
//! ST/STM/IO/stream operations are ordinary library wrappers (written in the
//! Prelude) that thread the `State#` token through these leaves.

use rill_core::math::Transcendental;

use crate::arena::{ArenaRef, Value};
use crate::backend::registry::ProgramView;
use crate::backend::stg::prim;
use crate::backend::stg::runtime::PrimResult;
use crate::ir::Fault;
use crate::program::{RegionState, StCell, StateKind, StreamHandle, STREAM_HANDLE_TAG};
use crate::vm::Vm;

type Res<T> = Result<T, Fault>;

fn user(msg: impl Into<String>) -> Fault {
    Fault::User {
        message: msg.into(),
    }
}

fn exhausted(what: &'static str) -> Fault {
    Fault::Exhausted { what }
}

fn alloc_val<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    val: Value<T>,
) -> Res<ArenaRef> {
    match vm.heap.arena.alloc(val) {
        Ok(r) => Ok(r),
        Err((_, v)) => {
            prim::drop_children(vm, &v);
            Err(exhausted("value arena capacity"))
        }
    }
}

fn copy_ref<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Res<ArenaRef> {
    prim::copy_owned(vm, r)
}

fn alloc_unit<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>) -> Res<ArenaRef> {
    alloc_val(vm, Value::Sum(0, Vec::new()))
}

fn alloc_unboxed2<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    a: ArenaRef,
    b: ArenaRef,
) -> Res<ArenaRef> {
    let ac = copy_ref(vm, a)?;
    let bc = match copy_ref(vm, b) {
        Ok(r) => r,
        Err(f) => {
            vm.heap.arena.drop_ref(ac);
            return Err(f);
        }
    };
    alloc_val(vm, Value::UnboxedTuple2(ac, bc))
}

fn pair_with<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    state: ArenaRef,
    value: ArenaRef,
) -> Res<ArenaRef> {
    alloc_unboxed2(vm, state, value)
}

fn pair_unit<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    state: ArenaRef,
) -> Res<ArenaRef> {
    let unit = alloc_unit(vm)?;
    let out = pair_with(vm, state, unit);
    vm.heap.arena.drop_ref(unit);
    out
}

fn maybe_just<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    value: ArenaRef,
) -> Res<ArenaRef> {
    let owned = copy_ref(vm, value)?;
    alloc_val(vm, Value::Sum(1, vec![owned]))
}

fn maybe_nothing<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>) -> Res<ArenaRef> {
    alloc_val(vm, Value::Sum(0, Vec::new()))
}

fn read_token<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>, r: ArenaRef) -> Res<u32> {
    match vm.heap.arena.get(r) {
        Some(Value::Opaque(id)) => Ok(*id),
        _ => Err(user("expected a State# token")),
    }
}

fn state_kind<T: Transcendental, const BUF: usize>(
    vm: &Vm<T, BUF>,
    token_ref: ArenaRef,
) -> Res<StateKind> {
    let handle = read_token(vm, token_ref)?;
    match vm.heap.states.get(handle as usize) {
        Some(k) => Ok(*k),
        None => Err(user("state handle does not name a live state")),
    }
}

fn state_region<T: Transcendental, const BUF: usize>(
    vm: &Vm<T, BUF>,
    token_ref: ArenaRef,
) -> Res<u32> {
    match state_kind(vm, token_ref)? {
        StateKind::Region(rid) => {
            if vm.heap.region_ids.contains(&rid) {
                Ok(rid)
            } else {
                Err(user("state token does not name an open region"))
            }
        }
        StateKind::World => Err(user("state handle names a world, not a region")),
        StateKind::Closed => Err(user("state handle has been closed")),
    }
}

fn check_world<T: Transcendental, const BUF: usize>(
    vm: &Vm<T, BUF>,
    token_ref: ArenaRef,
) -> Res<()> {
    match state_kind(vm, token_ref)? {
        StateKind::World => Ok(()),
        StateKind::Region(_) => Err(user("state handle names a region, not a world")),
        StateKind::Closed => Err(user("state handle has been closed")),
    }
}

fn world_root_region<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>) -> Res<u32> {
    vm.heap
        .world_region_stack
        .first()
        .copied()
        .ok_or_else(|| user("no world region is open"))
}

fn world_current_region<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>) -> Res<u32> {
    vm.heap
        .world_region_stack
        .last()
        .copied()
        .ok_or_else(|| user("no world region is open"))
}

fn open_region<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>) -> u32 {
    let id = vm.heap.next_region;
    vm.heap.next_region += 1;
    vm.heap.region_ids.push(id);
    vm.heap.regions.push(RegionState {
        id,
        ..Default::default()
    });
    vm.heap.arena.set_region(id);
    id
}

/// Open a fresh region and allocate a `State#` handle of kind `Region`.
fn open_state_region<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>) -> (u32, u32) {
    let rid = open_region(vm);
    let handle = vm.heap.states.len() as u32;
    vm.heap.states.push(StateKind::Region(rid));
    if let Some(region) = vm.heap.regions.last_mut() {
        region.state_handle = Some(handle);
    }
    (rid, handle)
}

fn escape_to_enclosing<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> ArenaRef {
    let enclosing = vm
        .heap
        .regions
        .iter()
        .rev()
        .nth(1)
        .map(|region| region.id)
        .unwrap_or(rill_core::memory::arena::NO_REGION);
    if let Some(from) = vm.heap.arena.region_of(r) {
        let deeper = enclosing == rill_core::memory::arena::NO_REGION
            || match (
                vm.heap.regions.iter().position(|reg| reg.id == from),
                vm.heap.regions.iter().position(|reg| reg.id == enclosing),
            ) {
                (Some(inner), Some(outer)) => inner > outer,
                _ => false,
            };
        if deeper {
            vm.heap.arena.retag(r, enclosing);
        }
    }
    r
}

fn release_cell<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, cell: StCell) {
    match cell {
        StCell::Ref(r) => vm.heap.arena.drop_ref(r),
        StCell::Array { bounds, elems } => {
            vm.heap.arena.drop_ref(bounds);
            for e in &elems {
                vm.heap.arena.drop_ref(*e);
            }
            vm.heap.arena.put_buf(elems);
        }
    }
}

fn close_region_by_id<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    rid: u32,
) -> Res<()> {
    let Some(region) = vm.heap.regions.pop() else {
        return Err(user("no open region to close"));
    };
    if region.id != rid {
        // Put it back before reporting: the region stack must stay intact.
        vm.heap.regions.push(region);
        return Err(user("region closed out of order"));
    }
    vm.heap.region_ids.pop();
    if let Some(handle) = region.state_handle {
        if let Some(slot) = vm.heap.states.get_mut(handle as usize) {
            *slot = StateKind::Closed;
        }
    }
    vm.forget_region_refs(region.id);
    let _ = vm.heap.arena.release_region(region.id);
    let enclosing = vm
        .heap
        .regions
        .last()
        .map(|r| r.id)
        .unwrap_or(rill_core::memory::arena::NO_REGION);
    vm.heap.arena.set_region(enclosing);
    for id in region.cells {
        if let Some(slot) = vm.heap.st_cells.get_mut(id as usize) {
            if let Some(cell) = slot.take() {
                release_cell(vm, cell);
            }
        }
    }
    for (idx, val) in region.pushed_back {
        if let Some(slot) = vm.world.streams.get_mut(idx as usize) {
            if let Some(stack) = slot.pushback_mut() {
                if let Some(at) = stack.iter().rposition(|r| *r == val) {
                    stack.remove(at);
                }
            }
        }
        vm.heap.arena.drop_ref(val);
    }
    for slot in region.streams {
        if let Some(h) = vm.world.streams.get_mut(slot as usize) {
            h.drop_refs(&mut vm.heap.arena);
            *h = StreamHandle::Closed;
        }
    }
    for id in region.builtins {
        let Some(slot) = vm.world.builtins.get_mut(id as usize) else {
            continue;
        };
        let free = slot.as_ref().map(|i| i.refs.handles() == 0).unwrap_or(true);
        if free {
            *slot = None;
        }
    }
    Ok(())
}

/// Promote a value owned by a child action region into the world's root region
/// so world-owned tables (streams, fork queue) outlive the child action.
fn promote_to_region<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
    target: u32,
) {
    vm.heap.arena.retag(r, target);
}

fn copy_to_root<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Res<ArenaRef> {
    let root = world_root_region(vm)?;
    let owned = copy_ref(vm, r)?;
    promote_to_region(vm, owned, root);
    Ok(owned)
}

fn cell_id_of<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, r: ArenaRef) -> Res<u32> {
    match vm.heap.arena.get(r) {
        Some(Value::Opaque(id)) => Ok(*id),
        _ => Err(user("expected a state handle")),
    }
}

fn cell_owned_by<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    region_id: u32,
    cell_id: u32,
) -> bool {
    vm.heap
        .region_mut(region_id)
        .map(|r| r.cells.contains(&cell_id))
        .unwrap_or(false)
}

fn check_cell_token<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    token_ref: ArenaRef,
    cell_ref: ArenaRef,
) -> Res<(u32, usize)> {
    let token = state_region(vm, token_ref)?;
    let cell_id = cell_id_of(vm, cell_ref)?;
    if !cell_owned_by(vm, token, cell_id) {
        return Err(user("state handle does not belong to this region"));
    }
    Ok((token, cell_id as usize))
}

fn unbox_pair<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Res<(ArenaRef, ArenaRef)> {
    match vm.heap.arena.get(r) {
        Some(Value::UnboxedTuple2(a, b)) => Ok((*a, *b)),
        _ => Err(user("expected an unboxed 2-tuple")),
    }
}

fn sample_of<T: Transcendental, const BUF: usize>(vm: &mut Vm<T, BUF>, r: ArenaRef) -> Res<f64> {
    if let Some(v) = prim::un_double(&vm.heap.arena, r) {
        return Ok(v);
    }
    if let Some(i) = prim::un_int(&vm.heap.arena, r) {
        return Ok(i as f64);
    }
    Err(user("value is not a sample"))
}

fn shared_of<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Res<crate::shared_value::SharedValue> {
    let arena = &vm.heap.arena;
    let v = arena.get(r).ok_or_else(|| user("invalid value"))?;
    crate::shared_value::to_shared(v, &|x| arena.get(x))
        .map_err(|why| user(why.reason().to_string()))
}

fn rebuild_shared<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    v: &crate::shared_value::SharedValue,
) -> Res<ArenaRef> {
    let mut built: Vec<ArenaRef> = Vec::new();
    let out = crate::shared_value::from_shared::<T>(v, &mut |val| {
        let r = vm.heap.arena.alloc(val).ok();
        if let Some(r) = r {
            built.push(r);
        }
        r
    });
    match out {
        Some(r) => Ok(r),
        None => {
            for r in built {
                vm.heap.arena.drop_ref(r);
            }
            Err(user("STM: could not rebuild the value in this arena"))
        }
    }
}

fn stream_index<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Res<usize> {
    match vm.heap.arena.get(r) {
        Some(Value::Opaque(payload)) if *payload >= STREAM_HANDLE_TAG => {
            Ok((payload & !STREAM_HANDLE_TAG) as usize)
        }
        _ => Err(user("expected a stream handle")),
    }
}

fn alloc_stream<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    owner_region: u32,
    handle: StreamHandle,
) -> Res<usize> {
    let idx = vm.world.streams.len();
    if idx > (STREAM_HANDLE_TAG - 1) as usize {
        handle.drop_refs(&mut vm.heap.arena);
        return Err(exhausted("stream table"));
    }
    vm.world.streams.push(handle);
    if let Some(region) = vm.heap.region_mut(owner_region) {
        region.streams.push(idx as u32);
    }
    Ok(idx)
}

fn stream_owned<T: Transcendental, const BUF: usize>(vm: &Vm<T, BUF>, idx: usize) -> bool {
    if idx < 3 {
        return true;
    }
    match vm.heap.world_region_stack.first().copied() {
        Some(root) => vm
            .heap
            .regions
            .iter()
            .find(|r| r.id == root)
            .map(|r| r.streams.contains(&(idx as u32)))
            .unwrap_or(false),
        None => false,
    }
}

fn stream_handle_value<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    idx: usize,
) -> Res<ArenaRef> {
    let h = alloc_val(vm, Value::Opaque(STREAM_HANDLE_TAG | idx as u32))?;
    let root = world_root_region(vm)?;
    promote_to_region(vm, h, root);
    Ok(h)
}

fn check_stream<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Res<usize> {
    let idx = stream_index(vm, r)?;
    if !stream_owned(vm, idx) {
        return Err(user("stream handle does not belong to this region"));
    }
    Ok(idx)
}

fn maybe_payload<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Res<Option<ArenaRef>> {
    match vm.heap.arena.get(r) {
        Some(Value::Sum(1, fields)) => Ok(fields.first().copied()),
        Some(Value::Sum(0, _)) => Ok(None),
        _ => Err(user("`write` expects a Maybe")),
    }
}

fn text_of_value<T: Transcendental, const BUF: usize>(
    prog: ProgramView<'_>,
    vm: &mut Vm<T, BUF>,
    r: ArenaRef,
) -> Option<String> {
    match prog {
        ProgramView::Core(core) => prim::text_of_forcing(core, vm, r),
        ProgramView::Legacy(ir) => {
            let mut drops = std::mem::take(&mut vm.machine.drops_scratch);
            let out = crate::backend::interp::chain_to_text(ir, vm, r, &mut drops);
            for d in drops.drain(..) {
                vm.heap.arena.drop_ref(d);
            }
            vm.machine.drops_scratch = drops;
            out
        }
    }
}

fn push_back<T: Transcendental, const BUF: usize>(
    vm: &mut Vm<T, BUF>,
    idx: usize,
    value: ArenaRef,
) -> Res<()> {
    let owned = copy_to_root(vm, value)?;
    let current_region = vm.heap.regions.last().map(|r| r.id);
    let owned_by_region = stream_owned(vm, idx);
    let mut record_pushback = false;
    match vm.world.streams.get_mut(idx) {
        Some(StreamHandle::Input { pushback, .. })
        | Some(StreamHandle::Source { pushback, .. })
        | Some(StreamHandle::Stdin { pushback, .. }) => {
            pushback.push(owned);
            record_pushback = !owned_by_region;
        }
        Some(_) => {
            vm.heap.arena.drop_ref(owned);
            return Err(user("`unread` applied to a non-input stream"));
        }
        None => {
            vm.heap.arena.drop_ref(owned);
            return Err(user("invalid stream handle"));
        }
    }
    if record_pushback {
        if let (Some(rid), Some(region)) = (current_region, vm.heap.regions.last_mut()) {
            if region.id == rid {
                region.pushed_back.push((idx as u32, owned));
            }
        }
    }
    Ok(())
}

/// Dispatch one state/effect leaf symbol. Returns `None` when `symbol` is not
/// one of this module's entries.
pub(crate) fn run_symbol<T: Transcendental, const BUF: usize>(
    symbol: &str,
    prog: ProgramView<'_>,
    vm: &mut Vm<T, BUF>,
    args: &[ArenaRef],
) -> Option<PrimResult> {
    let out: Res<ArenaRef> = match symbol {
        "__io_enter" => (|| {
            let world = *args
                .first()
                .ok_or_else(|| user("__io_enter needs a world state"))?;
            check_world(vm, world)?;
            let rid = open_region(vm);
            vm.heap.world_region_stack.push(rid);
            copy_ref(vm, world)
        })(),
        "__io_exit" => (|| {
            let world = *args
                .first()
                .ok_or_else(|| user("__io_exit needs a world state"))?;
            let payload = *args
                .get(1)
                .ok_or_else(|| user("__io_exit needs a payload"))?;
            check_world(vm, world)?;
            if vm.heap.world_region_stack.len() < 2 {
                return Err(user("cannot close the world root region"));
            }
            let child = *vm.heap.world_region_stack.last().unwrap();
            if vm.heap.regions.last().map(|r| r.id) != Some(child) {
                return Err(user("region closed out of order"));
            }
            let out = copy_ref(vm, payload)?;
            let out = escape_to_enclosing(vm, out);
            vm.heap.world_region_stack.pop();
            close_region_by_id(vm, child)?;
            let pair = pair_with(vm, world, out);
            vm.heap.arena.drop_ref(out);
            pair
        })(),
        "__new_state" => (|| {
            let _unit = *args
                .first()
                .ok_or_else(|| user("__new_state needs an argument"))?;
            let (_rid, handle) = open_state_region(vm);
            alloc_val(vm, Value::Opaque(handle))
        })(),
        "__close_state" => (|| {
            let state = *args
                .first()
                .ok_or_else(|| user("__close_state needs a state"))?;
            let payload = *args
                .get(1)
                .ok_or_else(|| user("__close_state needs a payload"))?;
            let token = state_region(vm, state)?;
            let out = copy_ref(vm, payload)?;
            let out = escape_to_enclosing(vm, out);
            close_region_by_id(vm, token)?;
            Ok(out)
        })(),
        "__new_st_ref" => (|| {
            let init = *args
                .first()
                .ok_or_else(|| user("__new_st_ref needs an init"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__new_st_ref needs a state"))?;
            let token = state_region(vm, state)?;
            let stored = copy_ref(vm, init)?;
            let id = vm.heap.st_cells.len() as u32;
            vm.heap.st_cells.push(Some(StCell::Ref(stored)));
            let region = vm
                .heap
                .region_mut(token)
                .ok_or_else(|| user("state token does not name an open region"))?;
            region.cells.push(id);
            let handle = alloc_val(vm, Value::Opaque(id))?;
            let pair = pair_with(vm, state, handle);
            vm.heap.arena.drop_ref(handle);
            pair
        })(),
        "__read_st_ref" => (|| {
            let handle_ref = *args
                .first()
                .ok_or_else(|| user("__read_st_ref needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__read_st_ref needs a state"))?;
            let (_token, cell_id) = check_cell_token(vm, state, handle_ref)?;
            let value = match vm.heap.st_cells.get(cell_id).and_then(|s| s.as_ref()) {
                Some(StCell::Ref(r)) => *r,
                Some(StCell::Array { .. }) => {
                    return Err(user("STRef operation on an STArray handle"))
                }
                None => return Err(user("STRef read on a released cell")),
            };
            let out = copy_ref(vm, value)?;
            let pair = pair_with(vm, state, out);
            vm.heap.arena.drop_ref(out);
            pair
        })(),
        "__write_st_ref" => (|| {
            let handle_ref = *args
                .first()
                .ok_or_else(|| user("__write_st_ref needs a handle"))?;
            let value = *args
                .get(1)
                .ok_or_else(|| user("__write_st_ref needs a value"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__write_st_ref needs a state"))?;
            let (_token, cell_id) = check_cell_token(vm, state, handle_ref)?;
            let stored = copy_ref(vm, value)?;
            match vm.heap.st_cells.get_mut(cell_id) {
                Some(Some(StCell::Ref(slot))) => {
                    let old = std::mem::replace(slot, stored);
                    vm.heap.arena.drop_ref(old);
                }
                Some(Some(StCell::Array { .. })) => {
                    vm.heap.arena.drop_ref(stored);
                    return Err(user("STRef operation on an STArray handle"));
                }
                _ => {
                    vm.heap.arena.drop_ref(stored);
                    return Err(user("STRef store on a released cell"));
                }
            }
            pair_unit(vm, state)
        })(),
        "__new_array" => (|| {
            let n_ref = *args
                .first()
                .ok_or_else(|| user("__new_array needs a size"))?;
            let init = *args
                .get(1)
                .ok_or_else(|| user("__new_array needs an init"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__new_array needs a state"))?;
            let region = state_region(vm, state)?;
            let n = prim::un_int(&vm.heap.arena, n_ref)
                .ok_or_else(|| user("__new_array: size is not an Int"))?;
            if n < 0 {
                return Err(user("__new_array: negative size"));
            }
            let n = n as usize;
            let mut elems = vm
                .heap
                .arena
                .take_buf(n)
                .map_err(|_| exhausted("value buffer pool"))?;
            for _ in 0..n {
                match copy_ref(vm, init) {
                    Ok(c) => elems.push(c),
                    Err(f) => {
                        for e in &elems {
                            vm.heap.arena.drop_ref(*e);
                        }
                        vm.heap.arena.put_buf(elems);
                        return Err(f);
                    }
                }
            }
            let arr = match vm
                .heap
                .arena
                .alloc(Value::MutableArrayHash { elems, region })
            {
                Ok(r) => r,
                Err((_, v)) => {
                    prim::drop_children(vm, &v);
                    return Err(exhausted("value arena capacity"));
                }
            };
            let pair = pair_with(vm, state, arr);
            vm.heap.arena.drop_ref(arr);
            pair
        })(),
        "__read_array" => (|| {
            let arr_ref = *args
                .first()
                .ok_or_else(|| user("__read_array needs an array"))?;
            let idx_ref = *args
                .get(1)
                .ok_or_else(|| user("__read_array needs an index"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__read_array needs a state"))?;
            let region = state_region(vm, state)?;
            let idx = prim::un_int(&vm.heap.arena, idx_ref)
                .ok_or_else(|| user("__read_array: index is not an Int"))?;
            let (len, elem) = match vm.heap.arena.get(arr_ref) {
                Some(Value::MutableArrayHash { elems, region: r }) => {
                    if *r != region {
                        return Err(user("__read_array: array does not belong to this region"));
                    }
                    (elems.len(), elems.get(idx.max(0) as usize).copied())
                }
                Some(Value::ArrayHash { .. }) => {
                    return Err(user("__read_array: expected a mutable array"))
                }
                _ => return Err(user("__read_array: operand is not a mutable array")),
            };
            if idx < 0 || idx as usize >= len {
                return Err(user(format!("__read_array: index {idx} out of range")));
            }
            let out = copy_ref(vm, elem.unwrap())?;
            let pair = pair_with(vm, state, out);
            vm.heap.arena.drop_ref(out);
            pair
        })(),
        "__write_array" => (|| {
            let arr_ref = *args
                .first()
                .ok_or_else(|| user("__write_array needs an array"))?;
            let idx_ref = *args
                .get(1)
                .ok_or_else(|| user("__write_array needs an index"))?;
            let value = *args
                .get(2)
                .ok_or_else(|| user("__write_array needs a value"))?;
            let state = *args
                .get(3)
                .ok_or_else(|| user("__write_array needs a state"))?;
            let region = state_region(vm, state)?;
            let idx = prim::un_int(&vm.heap.arena, idx_ref)
                .ok_or_else(|| user("__write_array: index is not an Int"))?;
            let len = match vm.heap.arena.get(arr_ref) {
                Some(Value::MutableArrayHash { elems, region: r }) => {
                    if *r != region {
                        return Err(user("__write_array: array does not belong to this region"));
                    }
                    elems.len()
                }
                Some(Value::ArrayHash { .. }) => {
                    return Err(user("__write_array: expected a mutable array"))
                }
                _ => return Err(user("__write_array: operand is not a mutable array")),
            };
            if idx < 0 || idx as usize >= len {
                return Err(user(format!("__write_array: index {idx} out of range")));
            }
            let stored = copy_ref(vm, value)?;
            let mut old = None;
            let _ = vm.heap.arena.mutate_slot(arr_ref, |v| {
                if let Value::MutableArrayHash { elems, .. } = v {
                    old = Some(std::mem::replace(&mut elems[idx as usize], stored));
                }
            });
            if let Some(old) = old {
                vm.heap.arena.drop_ref(old);
            }
            copy_ref(vm, state)
        })(),
        "__index_array" => (|| {
            let arr_ref = *args
                .first()
                .ok_or_else(|| user("__index_array needs an array"))?;
            let idx_ref = *args
                .get(1)
                .ok_or_else(|| user("__index_array needs an index"))?;
            let idx = prim::un_int(&vm.heap.arena, idx_ref)
                .ok_or_else(|| user("__index_array: index is not an Int"))?;
            let (len, elem) = match vm.heap.arena.get(arr_ref) {
                Some(Value::ArrayHash { elems }) => {
                    (elems.len(), elems.get(idx.max(0) as usize).copied())
                }
                Some(Value::MutableArrayHash { .. }) => {
                    return Err(user("__index_array: expected an immutable array"))
                }
                _ => return Err(user("__index_array: operand is not an array")),
            };
            if idx < 0 || idx as usize >= len {
                return Err(user(format!("__index_array: index {idx} out of range")));
            }
            let owned = copy_ref(vm, elem.unwrap())?;
            alloc_val(vm, Value::UnboxedTuple1(owned))
        })(),
        "__unsafe_freeze_array" => (|| {
            let arr_ref = *args
                .first()
                .ok_or_else(|| user("__unsafe_freeze_array needs an array"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__unsafe_freeze_array needs a state"))?;
            let region = state_region(vm, state)?;
            let src = match vm.heap.arena.get(arr_ref) {
                Some(Value::MutableArrayHash { elems, region: r }) => {
                    if *r != region {
                        return Err(user(
                            "__unsafe_freeze_array: array does not belong to this region",
                        ));
                    }
                    elems.clone()
                }
                _ => {
                    return Err(user(
                        "__unsafe_freeze_array: operand is not a mutable array",
                    ))
                }
            };
            let mut elems = Vec::with_capacity(src.len());
            for e in src {
                match copy_ref(vm, e) {
                    Ok(c) => elems.push(c),
                    Err(f) => {
                        for c in elems {
                            vm.heap.arena.drop_ref(c);
                        }
                        return Err(f);
                    }
                }
            }
            let arr = alloc_val(vm, Value::ArrayHash { elems })?;
            // `unsafeFreeze` consumes the mutable array: transfer its element
            // claims to the frozen hash by clearing the mutable payload, so
            // the mutable array no longer retains the elements (nor keeps
            // them alive after the region closes).
            let mut old_elems = Vec::new();
            let _ = vm.heap.arena.mutate_slot(arr_ref, |v| {
                if let Value::MutableArrayHash { elems, .. } = v {
                    old_elems = std::mem::take(elems);
                }
            });
            for e in old_elems {
                vm.heap.arena.drop_ref(e);
            }
            let pair = pair_with(vm, state, arr);
            vm.heap.arena.drop_ref(arr);
            pair
        })(),
        "__unsafe_thaw_array" => (|| {
            let arr_ref = *args
                .first()
                .ok_or_else(|| user("__unsafe_thaw_array needs an array"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__unsafe_thaw_array needs a state"))?;
            let region = state_region(vm, state)?;
            let src = match vm.heap.arena.get(arr_ref) {
                Some(Value::ArrayHash { elems }) => elems.clone(),
                _ => return Err(user("__unsafe_thaw_array: operand is not an array")),
            };
            let mut elems = Vec::with_capacity(src.len());
            for e in src {
                match copy_ref(vm, e) {
                    Ok(c) => elems.push(c),
                    Err(f) => {
                        for c in elems {
                            vm.heap.arena.drop_ref(c);
                        }
                        return Err(f);
                    }
                }
            }
            let arr = alloc_val(vm, Value::MutableArrayHash { elems, region })?;
            let pair = pair_with(vm, state, arr);
            vm.heap.arena.drop_ref(arr);
            pair
        })(),
        "__sizeof_array" => (|| {
            let arr_ref = *args
                .first()
                .ok_or_else(|| user("__sizeof_array needs an array"))?;
            let n = match vm.heap.arena.get(arr_ref) {
                Some(Value::ArrayHash { elems }) => elems.len(),
                _ => return Err(user("__sizeof_array: operand is not an array")),
            };
            prim::alloc_int(vm, n as i64)
        })(),
        "__sizeof_mutable_array" => (|| {
            let arr_ref = *args
                .first()
                .ok_or_else(|| user("__sizeof_mutable_array needs an array"))?;
            let n = match vm.heap.arena.get(arr_ref) {
                Some(Value::MutableArrayHash { elems, .. }) => elems.len(),
                _ => {
                    return Err(user(
                        "__sizeof_mutable_array: operand is not a mutable array",
                    ))
                }
            };
            prim::alloc_int(vm, n as i64)
        })(),
        "__new_st_buffer" => (|| {
            let n_ref = *args
                .first()
                .ok_or_else(|| user("__new_st_buffer needs a size"))?;
            let init = *args
                .get(1)
                .ok_or_else(|| user("__new_st_buffer needs an init"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__new_st_buffer needs a state"))?;
            let token = state_region(vm, state)?;
            let n = prim::un_int(&vm.heap.arena, n_ref)
                .ok_or_else(|| user("newBuffer: negative sample count"))?;
            if n < 0 {
                return Err(user("newBuffer: negative sample count"));
            }
            let sample = sample_of(vm, init)?;
            let value = T::from_f64(sample);
            let page = vm
                .heap
                .page_pool
                .take()
                .ok_or_else(|| user("buffer page pool exhausted"))?;
            let len = vm.heap.block_len;
            page.with_data_mut(|d| d[..len].fill(value));
            let buf = alloc_val(vm, Value::Buffer(page))?;
            let pair = pair_with(vm, state, buf);
            vm.heap.arena.drop_ref(buf);
            pair
        })(),
        "__buffer_fill_in_place" => (|| {
            let v_ref = *args
                .first()
                .ok_or_else(|| user("__buffer_fill_in_place needs a value"))?;
            let b_ref = *args
                .get(1)
                .ok_or_else(|| user("__buffer_fill_in_place needs a buffer"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__buffer_fill_in_place needs a state"))?;
            let _ = state_region(vm, state)?;
            let sample = sample_of(vm, v_ref)?;
            let page = match vm.heap.arena.get(b_ref) {
                Some(Value::Buffer(h)) => h.clone(),
                _ => return Err(user("bufferFillInPlace: value is not a buffer")),
            };
            let len = vm.heap.block_len;
            let value = T::from_f64(sample);
            page.with_data_mut(|d| d[..len].fill(value));
            pair_with(vm, state, b_ref)
        })(),
        "__new_tvar" => (|| {
            let init_ref = *args
                .first()
                .ok_or_else(|| user("__new_tvar needs an init"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__new_tvar needs a state"))?;
            let _ = state_region(vm, state)?;
            let init = shared_of(vm, init_ref)?;
            let store = vm.stm_store();
            let id = store.new_var(Some(init));
            let handle = alloc_val(vm, Value::Opaque(id))?;
            let pair = pair_with(vm, state, handle);
            vm.heap.arena.drop_ref(handle);
            pair
        })(),
        "__read_tvar" => (|| {
            let handle_ref = *args
                .first()
                .ok_or_else(|| user("__read_tvar needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__read_tvar needs a state"))?;
            let _ = state_region(vm, state)?;
            let t = cell_id_of(vm, handle_ref)?;
            let pending: Option<crate::shared_value::SharedValue> = vm
                .tx
                .as_ref()
                .and_then(|tx| tx.pending(t))
                .map(|a| (**a).clone());
            let store = vm.stm_store();
            let tv = store
                .get(t)
                .ok_or_else(|| user("readTVar: invalid TVar handle"))?;
            let (val, ver) = tv.read();
            if let Some(tx) = vm.world.tx.as_mut() {
                tx.note_read(t, ver);
            }
            let shared = pending.or_else(|| val.map(|a| (*a).clone()));
            let value = match shared {
                Some(s) => rebuild_shared(vm, &s)?,
                None => alloc_unit(vm)?,
            };
            let pair = pair_with(vm, state, value);
            vm.heap.arena.drop_ref(value);
            pair
        })(),
        "__write_tvar" => (|| {
            let handle_ref = *args
                .first()
                .ok_or_else(|| user("__write_tvar needs a handle"))?;
            let value_ref = *args
                .get(1)
                .ok_or_else(|| user("__write_tvar needs a value"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__write_tvar needs a state"))?;
            let _ = state_region(vm, state)?;
            let t = cell_id_of(vm, handle_ref)?;
            let shared = shared_of(vm, value_ref)?;
            match vm.world.tx.as_mut() {
                Some(tx) => tx.write(t, std::sync::Arc::new(shared)),
                None => return Err(user("`writeTVar` outside a transaction")),
            }
            pair_unit(vm, state)
        })(),
        "__stm_retry" => (|| {
            let state = *args
                .first()
                .ok_or_else(|| user("__stm_retry needs a state"))?;
            let _ = state_region(vm, state)?;
            vm.machine.retry_pending = true;
            let unit = alloc_unit(vm)?;
            let pair = pair_with(vm, state, unit);
            vm.heap.arena.drop_ref(unit);
            pair
        })(),
        "__stm_retry_flag" => (|| {
            let state = *args
                .first()
                .ok_or_else(|| user("__stm_retry_flag needs a state"))?;
            let _ = state_region(vm, state)?;
            let r = alloc_val(vm, Value::bool(vm.machine.retry_pending));
            r
        })(),
        "__stm_write_mark" => (|| {
            let state = *args
                .first()
                .ok_or_else(|| user("__stm_write_mark needs a state"))?;
            let _ = state_region(vm, state)?;
            let mark = vm.tx.as_ref().map(|t| t.write_mark()).unwrap_or(0);
            prim::alloc_int(vm, mark as i64)
        })(),
        "__stm_clear_retry" => (|| {
            let mark_ref = *args
                .first()
                .ok_or_else(|| user("__stm_clear_retry needs a mark"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stm_clear_retry needs a state"))?;
            let _ = state_region(vm, state)?;
            let mark = prim::un_int(&vm.heap.arena, mark_ref)
                .ok_or_else(|| user("__stm_clear_retry: mark is not an Int"))?;
            if let Some(tx) = vm.world.tx.as_mut() {
                tx.truncate_writes(mark.max(0) as usize);
            }
            vm.machine.retry_pending = false;
            copy_ref(vm, state)
        })(),
        "__stm_begin_attempt" => (|| {
            let world_state = *args
                .first()
                .ok_or_else(|| user("__stm_begin_attempt needs a state"))?;
            check_world(vm, world_state)?;
            vm.machine.retry_pending = false;
            vm.world.tx = Some(crate::stm::TxLog::default());
            let (_rid, handle) = open_state_region(vm);
            alloc_val(vm, Value::Opaque(handle))
        })(),
        "__stm_end_attempt" => (|| {
            let state = *args
                .first()
                .ok_or_else(|| user("__stm_end_attempt needs a state"))?;
            let payload = *args
                .get(1)
                .ok_or_else(|| user("__stm_end_attempt needs a payload"))?;
            let token = state_region(vm, state)?;
            if vm.machine.retry_pending {
                vm.machine.retry_pending = false;
                vm.world.tx = None;
                close_region_by_id(vm, token)?;
                return maybe_nothing(vm);
            }
            let log = vm.world.tx.take().unwrap_or_default();
            let store = vm.stm_store();
            if !log.try_commit(&store) {
                close_region_by_id(vm, token)?;
                return maybe_nothing(vm);
            }
            let out = copy_ref(vm, payload)?;
            let out = escape_to_enclosing(vm, out);
            close_region_by_id(vm, token)?;
            let just = maybe_just(vm, out);
            vm.heap.arena.drop_ref(out);
            just
        })(),
        "__fork_io" => (|| {
            let action = *args
                .first()
                .ok_or_else(|| user("__fork_io needs an action"))?;
            let state = *args.get(1).ok_or_else(|| user("__fork_io needs a state"))?;
            check_world(vm, state)?;
            let job = crate::fork::ForkJob::capture_typed(vm, action)?;
            match prog {
                ProgramView::Legacy(ir) => {
                    crate::backend::interp::run_child_world(ir, vm, job)?;
                }
                ProgramView::Core(_) => {
                    return Err(user("forkIO is not executable on the core backend yet"))
                }
            }
            pair_unit(vm, state)
        })(),
        "__stream_new_input" => (|| {
            let state = *args
                .first()
                .ok_or_else(|| user("__stream_new_input needs a state"))?;
            check_world(vm, state)?;
            let root = world_root_region(vm)?;
            let idx = alloc_stream(
                vm,
                root,
                StreamHandle::Input {
                    elems: Vec::new(),
                    pos: 0,
                    pushback: Vec::new(),
                },
            )?;
            let h = stream_handle_value(vm, idx)?;
            let pair = pair_with(vm, state, h);
            vm.heap.arena.drop_ref(h);
            pair
        })(),
        "__stream_append" => (|| {
            let value = *args
                .first()
                .ok_or_else(|| user("__stream_append needs a value"))?;
            let handle = *args
                .get(1)
                .ok_or_else(|| user("__stream_append needs a handle"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__stream_append needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let owned = copy_to_root(vm, value)?;
            match vm.world.streams.get_mut(idx) {
                Some(StreamHandle::Input { elems, .. }) => elems.push(owned),
                _ => {
                    vm.heap.arena.drop_ref(owned);
                    return Err(user("fromList: expected an input stream"));
                }
            }
            pair_unit(vm, state)
        })(),
        "__stream_is_source" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_is_source needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_is_source needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let yes = matches!(vm.world.streams.get(idx), Some(StreamHandle::Source { .. }));
            alloc_val(vm, Value::bool(yes))
        })(),
        "__stream_is_sink" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_is_sink needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_is_sink needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let yes = matches!(vm.world.streams.get(idx), Some(StreamHandle::Sink { .. }));
            alloc_val(vm, Value::bool(yes))
        })(),
        "__stream_has_pushback" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_has_pushback needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_has_pushback needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let yes = vm
                .world
                .streams
                .get_mut(idx)
                .and_then(|s| s.pushback_mut())
                .map(|p| !p.is_empty())
                .unwrap_or(false);
            alloc_val(vm, Value::bool(yes))
        })(),
        "__stream_source_eof" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_source_eof needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_source_eof needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let yes = matches!(
                vm.world.streams.get(idx),
                Some(StreamHandle::Source { eof: true, .. })
            );
            alloc_val(vm, Value::bool(yes))
        })(),
        "__stream_source_action" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_source_action needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_source_action needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let action = match vm.world.streams.get(idx) {
                Some(StreamHandle::Source { action, .. }) => *action,
                _ => return Err(user("read: expected a source stream")),
            };
            let owned = copy_to_root(vm, action)?;
            let pair = pair_with(vm, state, owned);
            vm.heap.arena.drop_ref(owned);
            pair
        })(),
        "__stream_source_result" => (|| {
            let mb = *args
                .first()
                .ok_or_else(|| user("__stream_source_result needs a result"))?;
            let handle = *args
                .get(1)
                .ok_or_else(|| user("__stream_source_result needs a handle"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__stream_source_result needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            if matches!(vm.heap.arena.get(mb), Some(Value::Sum(0, _))) {
                if let Some(StreamHandle::Source { eof, .. }) = vm.world.streams.get_mut(idx) {
                    *eof = true;
                }
            }
            let out = copy_ref(vm, mb)?;
            let pair = pair_with(vm, state, out);
            vm.heap.arena.drop_ref(out);
            pair
        })(),
        "__stream_pop_pushback" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_pop_pushback needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_pop_pushback needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let elem = match vm.world.streams.get_mut(idx) {
                Some(StreamHandle::Input { pushback, .. })
                | Some(StreamHandle::Source { pushback, .. })
                | Some(StreamHandle::Stdin { pushback, .. }) => pushback
                    .pop()
                    .ok_or_else(|| user("read: pushback is empty"))?,
                _ => return Err(user("read: expected an input stream")),
            };
            let pair = pair_with(vm, state, elem);
            vm.heap.arena.drop_ref(elem);
            pair
        })(),
        "__stream_read_direct" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_read_direct needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_read_direct needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            enum Step {
                Owned(ArenaRef),
                Borrowed(ArenaRef),
                Line(String),
                Eof,
                Fault,
            }
            let step = match vm.world.streams.get_mut(idx) {
                Some(StreamHandle::Input {
                    elems,
                    pos,
                    pushback,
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
                Some(StreamHandle::Source { .. }) => Step::Fault,
                _ => Step::Fault,
            };
            let mb = match step {
                Step::Owned(r) => maybe_just(vm, r)?,
                Step::Borrowed(r) => maybe_just(vm, r)?,
                Step::Line(line) => {
                    let chain = prim::alloc_text_chain(vm, &line)?;
                    let m = maybe_just(vm, chain)?;
                    vm.heap.arena.drop_ref(chain);
                    m
                }
                Step::Eof => maybe_nothing(vm)?,
                Step::Fault => return Err(user("`read` applied to a non-input stream")),
            };
            let pair = pair_with(vm, state, mb);
            vm.heap.arena.drop_ref(mb);
            pair
        })(),
        "__stream_at_end_direct" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_at_end_direct needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_at_end_direct needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let at_end = match vm.world.streams.get(idx) {
                Some(StreamHandle::Input {
                    elems,
                    pos,
                    pushback,
                }) => !pushback.is_empty() || *pos >= elems.len(),
                Some(StreamHandle::Stdin {
                    lines,
                    pos,
                    pushback,
                }) => !pushback.is_empty() || *pos >= lines.len(),
                _ => return Err(user("`atEnd` applied to a non-input stream")),
            };
            let b = alloc_val(vm, Value::bool(at_end))?;
            let pair = pair_with(vm, state, b);
            vm.heap.arena.drop_ref(b);
            pair
        })(),
        "__stream_unread" => (|| {
            let value = *args
                .first()
                .ok_or_else(|| user("__stream_unread needs a value"))?;
            let handle = *args
                .get(1)
                .ok_or_else(|| user("__stream_unread needs a handle"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__stream_unread needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            push_back(vm, idx, value)?;
            pair_unit(vm, state)
        })(),
        "__stream_write_direct" => (|| {
            let mb_ref = *args
                .first()
                .ok_or_else(|| user("__stream_write_direct needs a Maybe"))?;
            let handle = *args
                .get(1)
                .ok_or_else(|| user("__stream_write_direct needs a handle"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__stream_write_direct needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let payload = maybe_payload(vm, mb_ref)?;
            match vm.world.streams.get(idx) {
                Some(StreamHandle::Stdout) | Some(StreamHandle::Stderr) => {
                    if let Some(p) = payload {
                        let Some(text) = text_of_value(prog, vm, p) else {
                            return Err(user("stdio stream expects a String element"));
                        };
                        if matches!(vm.world.streams.get(idx), Some(StreamHandle::Stderr)) {
                            vm.world.stderr.push(text);
                        } else {
                            vm.world.stdout.push(text);
                        }
                    }
                }
                Some(StreamHandle::Input { .. })
                | Some(StreamHandle::Source { .. })
                | Some(StreamHandle::Stdin { .. }) => {
                    return Err(user("`write` applied to an input stream"))
                }
                _ => return Err(user("invalid stream handle")),
            }
            pair_unit(vm, state)
        })(),
        "__stream_make_input" => (|| {
            let action = *args
                .first()
                .ok_or_else(|| user("__stream_make_input needs an action"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_make_input needs a state"))?;
            check_world(vm, state)?;
            let root = world_root_region(vm)?;
            let owned = copy_to_root(vm, action)?;
            let idx = alloc_stream(
                vm,
                root,
                StreamHandle::Source {
                    action: owned,
                    eof: false,
                    pushback: Vec::new(),
                },
            )?;
            let h = stream_handle_value(vm, idx)?;
            let pair = pair_with(vm, state, h);
            vm.heap.arena.drop_ref(h);
            pair
        })(),
        "__stream_make_output" => (|| {
            let handler = *args
                .first()
                .ok_or_else(|| user("__stream_make_output needs a handler"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_make_output needs a state"))?;
            check_world(vm, state)?;
            let root = world_root_region(vm)?;
            let owned = copy_to_root(vm, handler)?;
            let idx = alloc_stream(
                vm,
                root,
                StreamHandle::Sink {
                    handler: owned,
                    closed: false,
                },
            )?;
            let h = stream_handle_value(vm, idx)?;
            let pair = pair_with(vm, state, h);
            vm.heap.arena.drop_ref(h);
            pair
        })(),
        "__stream_sink_handler" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_sink_handler needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_sink_handler needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let handler = match vm.world.streams.get(idx) {
                Some(StreamHandle::Sink { handler, .. }) => *handler,
                _ => return Err(user("write: expected a sink stream")),
            };
            let owned = copy_ref(vm, handler)?;
            let pair = pair_with(vm, state, owned);
            vm.heap.arena.drop_ref(owned);
            pair
        })(),
        "__stream_sink_closed" => (|| {
            let handle = *args
                .first()
                .ok_or_else(|| user("__stream_sink_closed needs a handle"))?;
            let state = *args
                .get(1)
                .ok_or_else(|| user("__stream_sink_closed needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            let closed = matches!(
                vm.world.streams.get(idx),
                Some(StreamHandle::Sink { closed: true, .. })
            );
            alloc_val(vm, Value::bool(closed))
        })(),
        "__stream_sink_mark" => (|| {
            let mb_ref = *args
                .first()
                .ok_or_else(|| user("__stream_sink_mark needs a Maybe"))?;
            let handle = *args
                .get(1)
                .ok_or_else(|| user("__stream_sink_mark needs a handle"))?;
            let state = *args
                .get(2)
                .ok_or_else(|| user("__stream_sink_mark needs a state"))?;
            check_world(vm, state)?;
            let idx = check_stream(vm, handle)?;
            if matches!(vm.heap.arena.get(mb_ref), Some(Value::Sum(0, _))) {
                if let Some(StreamHandle::Sink { closed, .. }) = vm.world.streams.get_mut(idx) {
                    *closed = true;
                }
            }
            pair_unit(vm, state)
        })(),
        _ => return None,
    };
    Some(match out {
        Ok(v) => PrimResult::Value(v),
        Err(f) => PrimResult::Fault(f),
    })
}

/// The argument demand mask for a leaf state builtin: `true` means the machine
/// forces the argument to WHNF before calling the leaf.
pub(crate) fn demand_mask(symbol: &str, arity: usize) -> Option<Vec<bool>> {
    let lazy: &[usize] = match symbol {
        "__new_st_ref" => &[0],
        "__write_st_ref" => &[1],
        "__new_array" => &[1],
        "__write_array" => &[2],
        "__stm_end_attempt" => &[1],
        "__io_exit" => &[1],
        "__stream_append" => &[0],
        "__stream_unread" => &[0],
        "__buffer_fill_in_place" => &[0],
        _ => return None,
    };
    let mut mask = vec![true; arity];
    for &i in lazy {
        if i < arity {
            mask[i] = false;
        }
    }
    Some(mask)
}
