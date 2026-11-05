# One application form: `Apply`

## Problem

`Expr` carries TWO application nodes:

- `Apply { name: String, args: Vec<Expr> }` — callee is a NAME.
- `ApplyExpr { callee: Box<Expr>, args: Vec<Expr> }` — callee is any expression.

They denote the same concept (Haskell 2010 §3.3: application `e1 e2`). Because
there are two, every pass that reasons about application must implement the same
decision twice, and the two copies drift. **Measured** in `reduce`:

| Guard in `reduce`'s inlining decision | `Apply` arm | `ApplyExpr` arm |
|---|---|---|
| recursion (`reducing`) | yes | yes |
| `is_self_recursive` | yes | yes |
| `is_inlinable` (`MAX_INLINE_NODES`) | yes | yes |
| `has_bang_param` | **yes** | **no** |
| `needs_caller_type` | **yes** | **no** |

The `ApplyExpr` arm therefore inlines a call whose binding is a field-bound
`let` (`let u = k.unKleisli in u x`), which the `Apply` arm deliberately keeps
because lowering needs the caller's expected type to resolve the projection.
Measured consequence: `kleisli_arrow_end_to_end` fails with
`cannot resolve method 'return' of 'Monad': the expected type is not concrete`,
because `apply`'s body was inlined instead of dispatched as a closure.

A second instance of the same class: the `Expr::Let` arm dropped a `let` node
whose binding was an arity-0 non-lambda (`u = k.unKleisli`), because
β-reduction cannot substitute through a field projection. That left `u` free in
the body — `unknown u in value lowering`. Fixed by testing "the binding is
still referenced" (see the `keep` predicate), but the underlying cause is the
same: two application representations disagreeing about what inlining did.

## Decision

One application node:

```rust
Apply {
    /// The callee. `Ref(name)` for a named call; any expression otherwise.
    callee: Box<Expr>,
    /// Arguments. Never empty (a bare name is `Ref`, arity 0).
    args: Vec<Expr>,
    span: Span,
}
```

`ApplyExpr` is deleted. `Ref` remains the atomic (arity-0) reference — the
user's convention: a `Ref` is an application of zero arguments.

Helpers keep the churn mechanical:

- `Expr::apply(name, args, span)` — builds `Apply { callee: Ref(name) }`.
- `Expr::callee_name(&self) -> Option<&str>` — `Some(name)` when the callee is
  a `Ref`, `None` otherwise. Every name-dispatched arm (builtins, constructors,
  FFI, kernels, user decls) reads this instead of a `name` field.
- `uncurry_apply_chain` already flattens `Ref`/`ApplyExpr` chains; it now
  flattens `Apply` chains with a `Ref` callee, and returns `None` for any other
  callee (those stay on the opaque call path).

## Stages

Each stage compiles and keeps the gate clean.

1. **AST + helpers.** Replace the two nodes with the one `Apply`; add
   `apply`/`callee_name`. Mechanical rewrite of construction sites.
2. **reduce.** One arm, one decision (the union of the current guards —
   including `has_bang_param` and `needs_caller_type`).
3. **lower.** Name-dispatched arms gate on `callee_name()`; the general path
   handles a non-`Ref` callee.
4. **infer / parser / desugar / render.** Parser emits `Apply` only (it already
   curries to unary chains); inference and rendering read `callee_name`.
5. **Gate.** Compare the SET of failing test names against the baseline; every
   stage must add none.

## Why the union of guards is the right rule

`has_bang_param` and `needs_caller_type` are not `Apply`-specific accidents:
they describe when inlining is UNSOUND for a given definition, independent of
how the call is spelled.

- `has_bang_param`: inlining drops the entry force.
- `needs_caller_type`: the body contains a field-bound `let`, whose projection
  is only typed at the call site.

After the merge these are applied once, where they belong.

## Outcome (measured)

The merge is done (`60ba3aa`). Gate: **1375 passed, 0 failed, 0 compile
errors**; zero new failing test names against HEAD, and two HEAD failures
(`complete_fibs_zipwith_infinite`,
`a_repeated_operand_survives_the_primitive_conversion`) now pass.

Deleted with the second representation:

| Gone | Why it existed |
|---|---|
| `Expr::ApplyExpr` | the second application node |
| `Lowerer::lower`, `lower_ref` | the block lowering track |
| `caf_cache`, `caf_lifting`, `locals` fields | read only by that track |
| `Ir::num_outputs`, `StateLayout::num_outputs` | zero readers; a program yields an `IO t` action, not a value |

## The runtime stays STRICTLY unary

`apply_callable` takes exactly one argument, and a fragment binds exactly one
parameter. This is a constraint, not an accident to be optimized away:

- `run_call` CAN bind several arguments (`ArgsSource::Registers { regs }`), and
  `ValueCallFunc`/`ValueCallForeign` carry a `Vec` of them. Those are the FFI
  and batch shapes at the WORLD BOUNDARY.
- FFI is a boundary, not a reason to change the execution model: the adapter
  converts at the edge, and the core stays one-argument.

So `curry_thunk`, `nest_value_thunk`, and `emit_call`'s one-argument loop are
NOT workarounds for an incomplete `apply_callable` — they are the model. The
tempting refactor (make `apply_callable` take `&[ArenaRef]` and delete the
currying) was considered and rejected on this ground.

## Follow-ups this opened

- `ValueBuffer*` instructions (`ValueBufferUn`, `ValueBufferBin`,
  `ValueBufferFill`, `ValueBufferMove`, `ValueBufferParamRead`,
  `ValueBufferStateRead`, `ValueBufferStateWrite`) duplicate `ValueUn`/
  `ValueAdd`/etc. and differ only in operand KIND. If an instruction is
  supposed to dispatch on its operand, they are redundant; that is the next
  same-class duplicate to examine.
- `result_reg` and `num_value_regs` are derivable from the block layout in
  every program measured so far (`result_reg == num_value_regs - 1`, 11/11
  cases) but the invariant is an implementation property, not a type
  guarantee — so the fields stay until a construction makes it unrepresentable.

## OD-73: what the stack measurement says (2026-11-05)

`do` with N statements overflows the compiler stack LINEARLY in N:

| stack | ceiling N |
|---|---|
| 2 MiB | ~7 |
| 4 MiB | ~22 |
| 8 MiB | 32 passes |

The recursion is REAL but SHALLOW — it is not a runaway:

| quantity | measured |
|---|---|
| AST depth of a desugared `do` | `2N+5` (N=4→13, 8→21, 16→37, 32→69) |
| `lower_value_expected` recursion depth | `2N+6` (14, 22, 38) |
| stack budget per AST level | **~110 KiB** (4 MiB/38, 2 MiB/22, 8 MiB/70 — the same number three ways) |
| compile TIME vs N | linear (110→239 ms for N=4→24), so nothing is quadratic |

So the cost is ~110 KiB per level against ~1–3 KiB frames: roughly 40–50 calls per
node. The per-`do`-node chain is `lower_apply_value` (3256 B) →
`lower_value_ref_inner` (2632 B) → `lower_fragment` (152 B) → `emit_env_snapshot`
(1256 B) + `free_vars_impl` (1944 B) + `capture_tys` (88 B).

### `free_vars` / `capture_tys` cannot be removed

- `free_vars` computes a closure's capture set: names the fragment body
  mentions but does not bind. Without it the fragment gets no env record and the
  body fails with `unknown X`.
- `capture_tys` resolves a static type for each captured name (`value_locals` →
  `fragment_captures` → `shared_cell_result_tys` → `Double`), so a field
  projection or method call on a captured parameter resolves.

Neither is the multiplier: `capture_tys` is an iterative `map`, and
`free_vars_impl`'s recursion is bounded by the CURRENT sub-tree (~3–5), not by N.
Their cost is a constant per level, not a factor in N.

### Trampolines are the wrong tool here

A trampoline applies to recursion over DATA. The deep recursion here is over the
`bind` CHAIN, and the state it threads is `&mut self` (registers, blocks,
scopes) — that state IS the stack. Flattening it by hand means reimplementing
the whole lowering pass.

The technique that already worked twice in this task is ITERATION over a linear
chain: the parser and `reduce` both iterate the λ-nest instead of recursing per
level (`f33e1b1`), which removed a linear growth. MEASURED that `do` has exactly
this shape:

```
Apply(bind, [action, Lambda x -> Apply(bind, [action2, Lambda y -> …])])
```

verified by walking the desugared tree: level 0..3 are `callee=Some("bind")`,
`nargs=1`, `last_is_lambda=true`, then the block result. A linear chain, so one
loop can process it with O(1) stack in N.
