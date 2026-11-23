# A binding is a name, not a cell: the scope model

## Problem

`rill-lang` describes "where a value lives" in **three** ways at once, and the
three disagree:

| model | where it appears | what it says |
|---|---|---|
| numbered registers | `value_regs: Vec<Option<ArenaRef>>`, `FragmentIr::num_value_regs` | a value lives at slot `n` |
| cell indices | `FragmentIr::num_capture_cells`, `ValueReadCell { cell }` | a captured value lives at index `i` |
| frame offsets | `run_call`'s `base = value_regs_top`, 103 `[.. + base]` sites | slot `n` really means `n + base` |

Every defect found on this branch while removing `ValueMatch` traces to that
disagreement, not to any one instruction:

- `ValueProject` read only `Value::Sum`, not the `Value::Cons`/`Nil` shape that
  lists use, so projecting out of `(x : xs)` returned nothing.
- `ValueMatch` re-tested a tag its `BranchCtor` had already routed on (67 of 72).
- `out` and the join block copy a value into the register it should have been
  written to.
- `compute_stack_depths` asserts an operand stack that the interpreter does not
  have.

This spec proposes ONE description per STAGE — a name at compile time, a position
in computation order at run time — and measures that the three above are pointless
in both. Six measurements, and each one is what made the previous draft wrong.

## Measurements

All on the tree at `ceb2641`. Each measurement names its own sample.

### Measurement 1: nothing is ever reassigned

**Sample: 7 programs** (ST, 3-arm `case`, record pattern, `fold`/`map`,
recursive `len`, a closure, an `if`). 225 fragments, 1343 instructions.

| quantity | value |
|---|---|
| registers written | 1178 |
| written EXACTLY ONCE | **1167** |
| reassigned | **11** |
| reassignments that are not `ValueMove` | **0** |

All 11 are `ValueMove ×2` or `×3` into one register — the arms of a `case`
writing a shared `out`. They are an artifact of the join, not language
semantics: remove `out` and the count is **zero**.

### Measurement 2: the language has no mutation outside `ST`

**Same sample.**

| operation | count |
|---|---|
| `ValueUpdateField` (record mutation) | **0** |
| `ValueDrop` | **0** |
| `ValueWriteCell` | 9 |

The 9 cell writes are `writeSTRef`. A cell is `STRef`, not a binding — it is the
one genuinely mutable thing, and it lives in `frag_cells`, orthogonal to
`value_regs`.

So outside `ST`, a value is created once and never changes. A binding is not a
slot to fill; it is a NAME GIVEN TO A VALUE THAT ALREADY EXISTS.

### Measurement 3: a frame carries at most a handful of values

**Sample: 8 programs** (scalar, `if`, 3-arm `case`, `fold`/`map`, `len`, ST,
closure, record pattern). 255 fragments.

| quantity | value | what it is |
|---|---|---|
| `num_value_regs` (summed) | 1571 | what the frame is SIZED to |
| distinct bindings (summed) | 1325 | how many names appear at all |
| **peak simultaneously-live** (summed) | **330** | the smallest possible working set |
| registers ÷ live | **4.76x** | |
| bindings ÷ live | 4.02x | |
| worst fragment | 34 registers, 34 bindings, **5 live** | |

330 live values across 255 fragments is fewer than two per fragment. A
1571-slot array is not a store for that; it is a pre-size derived from
INSTRUCTION COUNT.

Note what this measurement does NOT argue: replacing registers with a scope is
not a memory saving. A scope grows one entry per binding, so the worst fragment
holds 34 entries rather than 5. 34 entries is nothing. **The argument for the
scope is correctness and one model instead of three, not bytes.**

### Measurement 4: `base` exists only because there is one shared array

`run_call` does:

```rust
let base = world.value_regs_top;                    // interp.rs:7932
let top  = base + frag.num_value_regs;
```

and then every register access in the interpreter is `reg + base` — 103 sites.
The callee's registers are numbered from 0 per fragment; `base` shifts them so
two frames cannot overlap. `max_call_regs` is how many frames fit.

This is a call stack, spelled as an offset into one flat array. It is not a store
of values: it is bookkeeping that exists BECAUSE the array is shared. Remove the
shared array and `base`, `value_regs_top` and `max_call_regs` go with it.

### Measurement 5: the stack model is an isolated dead island

| question | measured |
|---|---|
| does the interpreter read `depth_in`/`depth_out`/`stack_effect`? | **0 references** |
| does `program.rs` or `graph_engine.rs`? | **0 references** |
| who consumes `stack_effect`? | `compute_stack_depths`, only |
| who consumes `for_each_operand`? | `stack_effect`, only |
| who consumes `result_count`? | `stack_effect`, only |
| who consumes `for_each_result`? | **nobody in this crate** |
| who consumes `depth_in`/`depth_out`? | `stack_shape.rs` (a measurement module), only |
| who consumes `stack_shape`? | two test files |

The chain closes on itself:

```text
for_each_operand ─┐
                  ├─→ stack_effect ─→ compute_stack_depths ─→ depth_in/out ─→ stack_shape ─→ 2 test files
result_count ─────┘
for_each_result ──→ (no caller in this crate)
```

Nothing in execution touches it. `lower.rs` calls `compute_stack_depths()` and
`debug_assert!`s that it reports no problems — which is how a draft of a future
refactor became a contract on the present IR. Four attempts to remove `out`
failed for this reason and no other: each removed the `ValueMove` that the depth
model's "one depth per edge" invariant depends on.

## Two stages, two needs

An earlier version of this document proposed one structure — `name -> ArenaRef`
per call — for both compiling and running. A liveness measurement says that is
more than execution needs, and that the two stages want different things:

| stage | what it needs | why |
|---|---|---|
| **compiling** | `name -> Local` (`Reg` / `Proj` / `Thunk`) | to bind a `Ref` to its definition. **Already built in Tasks 1-4.** |
| **running** | values in the order they are computed, depth <= 6 | measured below |
| **calling** | a frame only when depth > 0 | recursion must not overlap |

### Measurement 6: execution has almost nothing to keep

**Sample: 9 programs.** 285 fragments, 1486 values.

| quantity | value |
|---|---|
| **fragments that need NO storage at all** | **188 of 285 (66%)** |
| values with exactly ONE consumer | 1165 of 1486 |
| values with two consumers | 25 |
| values with three | 1 |
| values with NO operand consumer (read through the scope) | 295 |
| peak simultaneously live | 0 in 111 fragments, 1 in 78, 2 in 31, 3 in 43, 4 in 11, 5 in 10, **6 in 1** |
| worst fragment | **6** live values in a frame sized for 32 registers |

Two thirds of fragments keep NOTHING: every value is consumed by the instruction
right after it. The median fragment holds ONE value. Across 285 fragments the
maximum is SIX.

So execution does not need a store, nor a scope, nor a register file. It needs
the result of the previous instruction — and, in a third of fragments, a handful
of earlier ones. The SCOPE is a compiler structure: names exist to resolve `Ref`,
and they are gone once the IR names a definition instead.

This is why Tasks 1-4 were the right foundation and are still the right shape:
they built the COMPILER's scope. What was missing is that the EXECUTOR never
needed a second one.

### The model

**Compilation** binds names to descriptions (Tasks 1-4, unchanged):

```text
Local = Reg(fragment-local slot) | Proj { base, field } | Thunk { fragment, captures }
```

**Execution** evaluates a body as a sequence, keeping the values that are still
needed:

```text
eval(body, arg):
    hold = [arg]                     // values still needed, in computation order
    for instr in body:
        let operands = take(hold, instr.operands)   // by ORDER, not by number
        let v = kernel(operands)
        hold.push(v)                 // kept only while later instructions read it
    return hold[body.result]
```

No name is resolved at run time and no slot is numbered. `instr.operands` is a
position in the computation order, which the compiler already knows: the IR says
which instruction produced each operand.

`for_each_operand`/`for_each_result` are the closest thing to that already, but
they are NOT it — they enumerate REGISTER NUMBERS, and they enumerate them in
pop order (`f(*b); f(*a)`), not computation order. They are also skipped for the
frame references a projection or a capture read (`ValueProject { slot }`,
`ValueReadCell { cell }`). So they cannot be reused as-is; see "Found on the way"
for what they are actually needed for, and why they cannot go yet.

A call creates a frame only because recursion must not overlap: with a depth of
at most 6, that frame is six values, not a 32-slot slice of a shared array.

### Why this is not a new idea in this crate

The SCOPE is already in production, for captures. `fragment_captures` in
lowering, `FragmentIr::num_capture_cells` in the IR and `ValueReadCell { cell }`
in the interpreter are `name -> ArenaRef` — a per-fragment scope, read by index.

**Sample: 3 closure/`let` programs.** Of 49 fragments with captures, **48** hold
`num_capture_cells` 1-2 and exactly that many `ValueReadCell`s (1-1, 2-2, 1-1,
2-2, …). One fragment captures a variable its body never reads — the ordinary
"unused capture" case, not a second mechanism.

The change is not "invent a scope". It is: keep the compiler's scope, delete the
register file, and let execution carry values in order.

### Immutability is what makes it cheap

Because nothing is ever reassigned (Measurement 1) and nothing outside `ST` is
mutated (Measurement 2), holding a value is not "filling a cell" — it is keeping
a reference that will not change:

- shadowing is a NEW entry, never an overwrite;
- no `ValueMove` is needed to put a value in place, because a value is never
  moved: `dst` names one that already exists in the arena;
- the only mutable thing is `STRef` (`ValueWriteCell`), which is orthogonal.

## Goals

- ONE description of "where a value lives" per stage: a name at compile time
  (Tasks 1-4), a position in computation order at run time.
- Delete the operand-stack model (it describes a machine that does not exist).
- Delete `value_regs`, `num_value_regs`, `base`, `value_regs_top`,
  `max_call_regs`, `out`, the join block, and `ValueMove`.
- Keep every behavioural test green. The observable surface must not move.

## Non-goals

- Changing the arena. Values stay arena refs; ownership and region discipline are
  unchanged.
- Changing the region model. `STRef` cells stay as they are: a cell is not a
  binding.
- Changing `ValueProject`'s semantics: an applied selector IS a projection.
- Performance work. This is not an optimisation: Measurement 3 says a scope is
  not cheaper in entries, and Measurement 6 says execution keeps at most six
  values anyway. The proposal is the removal of two redundant models, not speed.
- Keeping a name/scope structure at RUN time. Names are the compiler's, and
  Measurement 6 shows the executor has almost nothing to bind.
- Haskell 2010 conformance fixes unrelated to this model.

## Constraints

- GHC 9.10.3 with `-XHaskell2010` is the standard; a divergence is a defect.
- Regressions are judged by the SET of failing test names:
  `comm -13 /tmp/opencode/baseline.txt <failing-now>` must be empty.
- Baseline: `a_builtin_sig_is_a_curried_value`,
  `bang_lambda_param_forces_argument`,
  `nested_region_cannot_use_an_outer_region_cell`.
- Gate: under `ulimit -v 12582912`,
  `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`.
- Probe files are `zz_*.rs` and MUST be deleted before a commit.
- A method must stay indistinguishable from a free function at every stage.
- A call is UNARY (one argument, one result). This spec does not change that; it
  removes the numbering that made it look otherwise.
- `ValueSpill`, `ValueReload`, `ValuePushScope`, `ValuePopScope` are gone
  (`abbbe2e`); do not reintroduce them.

## Found on the way: n-ary calls, and the cost of `OrElse`

A call is unary by rule (Constraints). Two instructions still express an n-ary
application, and one of them cannot simply be curried.

**Measurements** (6 programs: ST refs, ST arrays, STM, streams, `write`,
`orElse`). 12 distinct `ValueEffectOp`s are emitted; **6 of them carry
`args.len() > 1`**:

| op | args | `operand_arity` |
|---|---|---|
| `NewArrayFlat` | 3 | 3 |
| `WriteArrayFlat` | 3 | 3 |
| `ReadArrayFlat` | 2 | 2 |
| `WriteStRef` | 2 | 2 |
| `StreamWrite` | 2 | 2 |
| `OrElse` | 2 | 2 |

`ValueCallBuiltin { args: Vec }` is the same shape but is NOT emitted anywhere
(0 sites in `lower.rs`); its curried replacement `ValueCreateBuiltinCallable`
already exists and its own doc says why — the n-ary version "made an n-ary
application expressible". So the pattern is established; effects have not
followed it.

### Five of the six are curryable, and the model already says so

`IO` and `ST`/`STM` are ALREADY Kleisli arrows in the Prelude:

```text
newtype IO    a = IO    (World    -> Tuple2 World    a);
newtype ST  s a = ST    (STState  -> Tuple2 STState  a);
newtype STM   a = STM   (STState  -> Tuple2 STState  a);
data    Kleisli m a b = Kleisli { unKleisli: a -> m b };
```

In that model every one of them is a chain of unary applications:
`writeSTRef :: STRef s a -> a -> ST s ()` is `STRef s a -> (a -> ST s ())`.
So `args: [r, v]` is two applications packed into one instruction, and the
region token — which `operand_arity`'s doc calls "supplied by the call site, not
by a source argument" — is just the LAST application (`ST s ()` applied to the
token). Currying effects means applying them one at a time until
`operand_arity` is reached, then applying the token, exactly as
`ValueCreateBuiltinCallable` does for builtins.

### `OrElse`: not a constructor, but curryable at ZERO cost

`orElse :: STM a -> STM a -> STM a`, and `STM` is a NEWTYPE over a function:

- it has exactly one constructor, and that constructor has no runtime
  representation (GHC: a cast, a `jmp`);
- its field is `STState -> Tuple2 STState a`, so two `STM` values cannot be
  compared and there is no tag to match on;
- therefore `OrElse` cannot be a `case` over its ARGUMENTS the way a data
  constructor can, and it is NOT a constructor.

It could be a `case` over the OUTCOME of running one —

```text
orElse a b = STM (\s -> case runSTM a s of { Retried -> runSTM b s; Done p -> p })
```

— but only if `retry` were a VALUE. Today it is not: `retry` sets
`world.retry_pending`, which `run_blocks` checks after every instruction and
abandons the walk on. That is a non-local exit with no value, so no `case` can
see it.

**That does not block currying, because a captured `BuiltinCallable` is not a
`Value::Callable` closure.** The mechanism needed already exists and is already
used by `fold`/`map`: `BuiltinCallable { op, env }` holds the arguments received
so far, each `ValueApply` appends one, and the operation runs when
`env.len() == op.arity()`. Nothing runs before that. Measured:

| program | compiles |
|---|---|
| `let f = fold g 0.0` and never use `f` | **yes** — nothing runs |
| `let g = map dbl` (partial, never saturated) | **yes** |
| `let f = orElse (return 1.0)` then `f (return 2.0)` | **yes** — already today, through `lower_under_applied` |

So `OrElse` becomes an ordinary curried effect with `arity() == 2`:

```text
let f = orElse a     ->  BuiltinCallable { op: Effect(OrElse), env: [a] }   (nothing runs)
f b                  ->  env.len() == 2  ->  exec_effect(OrElse, [a, b])
```

and the LAST application performs the choice. The `retry` flag is checked inside
`exec_effect`, where `OrElse` already resets it and truncates the write log to
its mark — that code does not change.

**Cost: one branch in `apply_callable`.** Today it splits on the primitive
family and curries only `PrimOp::Value`, immediately running `PrimOp::Effect`.
Both families already share the record-appending and `arity()` comparison; only
the final call differs (`exec_value_call_builtin` vs `exec_effect`). The region
token needs no argument slot: `exec_effect` takes `state: Option<ArenaRef>` and
falls back to the current region when it is `None`, and `arity()` deliberately
excludes the token.

### What stays a primitive, and what stays open

`OrElse` remains a PRIMITIVE: transactional rollback (`tx.truncate_writes(mark)`)
is not expressible in the language, so it stays an instruction. What goes is its
n-arity — and with it `args: Vec`.

Still open, and not solved by currying:

- **`retry` is still not a value.** A `case` over an outcome remains impossible;
  currying works around it rather than fixing it.
- **Nested `orElse`.** `orElse (orElse a b) c` nests write marks; whether
  `truncate_writes` unwinds exactly its own mark is not measured.

### Consequence for `for_each_operand`

**They exist to serve the n-ary forms, and step 1 already orphaned them.**
Measured after the island was deleted: `for_each_operand` and `for_each_result`
have exactly 0 callers inside `rill-lang`. Their purpose was to let a consumer
walk a variable-width operand list without writing a `match` per instruction —
the stack model was that consumer, and it is gone.

They cannot be deleted yet, but not because something calls them: because step 5
has to DELETE the n-ary `args: Vec` fields first, so the reason they existed is
gone with them rather than orphaned in place. A method with no caller and a live
justification is one refactor away from coming back; the justification has to go
first. Open question 1 covers the other half — whether anything outside the crate
uses them.

## Open questions

These must be answered before the migration starts, and each one is a real
unknown rather than a detail:

1. **The register enumerators have no caller in this crate.** Measured after step
   1: `for_each_operand` and `for_each_result` have exactly 0 callers inside
   `rill-lang`. Before deleting them, check whether anything OUTSIDE the crate
   uses them — a `grep` over this crate is not evidence about the public API.
2. **`ValueMatch`'s payload extraction on the static path.** With a body
   returning its value, a static path's forced field must still be read somewhere;
   the current answer is `ValueProject`, which is already what the dynamic path
   does. Confirm no remaining case needs a payload REGISTER.
3. **RT-path allocation.** Measured (Measurement 6): execution holds at most SIX
   values per body and 66% of bodies hold none. So the RT-path question is much
   smaller than it looked: a fixed `[Option<ArenaRef>; 8]` on the native stack
   covers every fragment in the sample, and no allocation happens at all. What
   remains open is whether the observed maximum of 6 is a bound or just this
   sample's maximum — it must be measured on the full suite before a fixed size
   is chosen, and a fallback (grow from a pre-sized pool) must exist for the
   fragment that exceeds it.

## Migration order

Each step leaves the suite green; the gate runs between steps.

**Step 1 is done** (commit `56c1447`): the operand-stack island is deleted and
the gate is 1673/3 with `comm -13` empty (12 fewer tests because the two deleted
files held 12 tests, verified by diffing the SET of passing names).

The order below changed after an attempt. `out` was going to be step 3 —
"each arm writes the result directly" — and that was WRONG, because `out` IS
`result_reg` (Measurement 6) and `result_reg` is itself to be deleted. Driving
enumerated copies into a doomed register targets the wrong thing: the 33 copies
became 20 and could not go lower without telling every body which register to
write into, which is a `lower_value_into` parameter through hundreds of call
sites. **A body should RETURN its value, not name a register.**

1. *(done)* **Delete the operand-stack island.**

2. **`ValueMatch` out.** Static-path bang extraction becomes `ValueProject`; the
   instruction, its interpreter arm, and the three tests that pinned it go.
   *Verified already on an earlier attempt: samples and list suites pass.*

3. **A body walk RETURNS its value.** `run_blocks` is `-> ()` today, which is the
   single reason `result_reg` exists: all three callers work around it.

   | caller | what it does after the walk | after this step |
   |---|---|---|
   | `exec_entry` | reads `value_regs[result_reg]` into `world.main` | takes the returned ref |
   | `run_call` | reads `value_regs[base + result_reg]`, copies into `dst` | returns the ref; `dst` parameter goes |
   | `run_main_io` | nothing (result unused) | ignores the return |

   After this, `FragmentIr::result_reg` has no reader and is deleted — not
   replaced. `None` already had a distinct meaning (a body that yields no value)
   and that meaning moves to `ValueTy::Bottom`, which is where it belongs.

4. **`out` and the join block go, for free.** With a body returning its value, an
   arm's last value IS the return: `ValueMove { dst: out }` has nothing to write
   to, and the join block has nothing to join. This is why step 3 precedes it —
   doing it the other way round is what failed.

5. **Curry the effects.** Replace `ValueEffectOp { args: Vec }` with the curried
   shape builtins already use, applying one argument at a time until
   `operand_arity` is reached and the region token last. Delete
   `ValueCallBuiltin` (0 emission sites). This is what lets
   `for_each_operand`/`for_each_result` go, since a constructor's `payload` is
   walked as a `Vec` directly. `OrElse` is included: it curries at zero cost
   (see "Found on the way"), staying a primitive only for the transactional
   rollback that is not expressible in the language. Independent of steps 3-4.

6. **`value_regs` becomes computation order.** Operands stop being register
   numbers and become positions in the body's computation order. `num_value_regs`,
   `base`, `value_regs_top` and `max_call_regs` go; a call frame is the few values
   still live (measured: at most 6), not a slice of a shared array. Addresses open
   question 3. Largest step; its own branch if it cannot stay green in one commit.

**Why step 3 is not merged into step 6.** Step 3 is small and provable — three
callers, one return value — and it removes `result_reg`, `out`, the join block
and a `ValueMove` per arm on its own. Step 6 changes what an OPERAND is, which
touches every instruction. Doing 3 first means 6 starts from an IR with no
register-shaped result at all.

## What this removes, and what stays

| element | verdict | why |
|---|---|---|
| operand stack (`stack_effect`, depths) | **delete** | describes a machine that does not exist (Measurement 5) |
| `value_regs` as a store | **delete** | 66% of bodies hold nothing; the maximum is 6 (Measurement 6) |
| registers as cells | **delete** | 1167 of 1178 written once; reassignment is a join artifact (Measurement 1) |
| `ValueMove` | **delete** | exists only to overwrite a cell (Measurements 1-2) |
| `out` / join block | **delete** | same as `ValueMove`; `out` IS `result_reg` (Measurement 6), so it goes with that |
| `result_reg` | **delete** | exists only because `run_blocks` returns `()`; a body that returns its value needs no register to name it (step 3) |
| `base` / `value_regs_top` / `max_call_regs` | **delete** | offsets into an array that will not exist (Measurement 4) |
| `for_each_operand` / `for_each_result` | **delete in step 5** | already have 0 callers (step 1 orphaned them); they exist only to serve the n-ary `args: Vec`, which step 5 removes. Check outside `rill-lang` first (open question 1) |
| **arena** | **stays** | holds the values; they are immutable |
| **compiler scope** (`Local`) | **stays** | Tasks 1-4; resolves `Ref`, gone from the IR |
| **call frame** | **stays** | recursion requires nesting; now six values, not 32 slots |
| `captures` / `ValueReadCell` | **stays** | already the scope model, in production |
| `ValueWriteCell` (`STRef`) | **stays** | genuine mutation, orthogonal to bindings |
