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
