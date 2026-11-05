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
