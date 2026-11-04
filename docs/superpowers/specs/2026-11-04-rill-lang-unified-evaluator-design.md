# rill-lang: one evaluator, two policies (Strict/Complete merge)

> **Status:** Design proposed; NOT implemented.
> **Date:** 2026-11-04
> **Trigger:** after OD-1 (a Strict `let` bound nothing) and OD-76 (local
> recursion crashed the compiler) the two modes had become one EVALUATOR with
> two POLICIES. This document states what actually differs and what merging
> costs.
> **Measured on:** `10827c3`.

---

## 0. Summary

`Mode` is not two evaluators. It is **one lowering path plus one evaluation
loop**, with two decisions taken differently:

1. **Where a call is suspended** — `ValueCallLazy` (a thunk) or `ValueCallFunc`
   (eager).
2. **Whether cycles are legal** — a `Strict` graph is acyclic by construction.

Everything else that used to differ is now the same, because the two defects
that made it differ are closed:

| Was different | Closed by |
|---|---|
| a Strict `let` inlined its RHS into every use | OD-1 (`9a33f36`) |
| a local recursive binding overflowed instead of being rejected | OD-76 (`e801a15`) |

So the merge is not "unify two engines". It is **naming the two decisions
explicitly and deleting the places that branch on the MODE when they should
branch on a POLICY**.

---

## 1. What is measured today

23 mode branches in `lower.rs`; 26 elsewhere (`lib.rs` 12, `render.rs` 9,
`parser.rs` 5, `infer.rs` 5 — most of those are pragma parsing and tests).

Classified by what a branch actually decides:

| Class | Count | Branches | Fate |
|---|---|---|---|
| **A. Call suspension** | 2 | `1186` (`emit_call`), `1738` (`lower_lazy_arg`) | becomes `policy.eager_calls` |
| **B. Force before use** | 4 | `2279` (scrutinee), `2362` (cond), `4238`/`4364` (curried callee) | **delete the branch**: force unconditionally (a force of a non-thunk is a no-op) |
| **C. Value form** | 4 | `4560` (`[]`), `4872`/`4875` (`cons`/`list`), `4971` (signal position) | **delete**: one representation |
| **D. `let` binding** | 1 | `4624` | **delete**: both bind once (OD-1), policy decides force |
| **E. Cycle machinery** | 9 | `5944`, `6243`, `7711`, `7739`, `7814`, `7863`, `8095`, `8135`, `8412` | reachable only when cycles are allowed → `policy.allow_cycles` |
| **F. Capacity** | 2 | `11641`, `11678` | **delete**: one arithmetic (cycles simply cannot appear when not allowed) |
| **G. CAF cycle** | 1 | `10673` | subsumed by `allow_cycles` |

**Deletable outright: 11** (B+C+D+F). **Becomes one policy flag: 10** (A+E+G).

---

## 2. The proposed shape

```rust
/// How a program is evaluated. One evaluator; these are policies over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EvalPolicy {
    /// Suspend a call as a thunk (`Complete`) or run it now (`Strict`).
    ///
    /// This is the ONLY thing that puts `ValueCallLazy` into the IR, and
    /// therefore the only thing that makes a run allocate thunk cells.
    pub lazy_calls: bool,
    /// Allow a cyclic call graph / cyclic value binding (`Complete`).
    ///
    /// `false` rejects the program at compile time (OD-76), which is what makes
    /// the runtime call stack statically bounded — the Strict RT contract.
    pub allow_cycles: bool,
}

impl EvalPolicy {
    pub const STRICT: Self = Self { lazy_calls: false, allow_cycles: false };
    pub const COMPLETE: Self = Self { lazy_calls: true, allow_cycles: true };
}
```

`Mode` stays as the surface name (`{-# MODE strict #-}`, `compile_eval(…,
Mode::Strict)`), mapping 1:1 onto these two flags. Renaming the public surface
is a SEPARATE decision — this design only removes the internal ambiguity.

**Why two booleans and not one enum**: they are genuinely independent in the
implementation, and `allow_cycles: true, lazy_calls: false` is a legal (if
currently useless) combination. Keeping them separate is what lets a future
"tail-recursive Strict" land without touching the lazy decision.

---

## 3. What each deleted branch buys

### 3.1 Force-before-use (class B, 4 branches)

Today each site asks "is this Complete?" before emitting `ValueForce`. After
OD-1 a Strict `let` also binds through a register, and `case`/`if` on a bound
value sees the same shapes. **A force of a value that is not a thunk is a
no-op**, so the question is unnecessary: emit the force always.

Measured IR cost: one extra `ValueForce` instruction per site, whose execution
is a branch on `is_thunk`.

### 3.2 Value form (class C, 4 branches)

**Measured before writing this**: the IR SHAPES are already one. `main = list`
produces `ValueCallBuiltin { op: ListEmpty }` in BOTH modes, and a list literal
produces the same instruction sequence in both. The only difference is the
`op` FIELD of one instruction:

```
cons 1.0 list  →  Strict:   ValueCallBuiltin { op: Cons,     args: [5, 6] }
                  Complete: ValueCallBuiltin { op: LazyCons, args: [5, 6] }
```

So this class is smaller than it looked: `ListEmpty`/`Nil` are already one
spelling, and collapsing `Cons`/`LazyCons` is a single enum case, not an IR
shape change. The eager `Cons` must stay correct for Strict, where nothing is a
thunk — but since a Strict run has no thunks, `LazyCons` and `Cons` agree on
every input it can see, which is what makes the collapse safe.

**Risk**: low. Only tests that assert the `op` name need updating.

### 3.3 `let` (class D, 1 branch)

Already identical after OD-1 except for the force. Delete the branch; the policy
flag drives the force.

### 3.4 Capacity (class F, 2 branches)

`slot_capacity`/`buffer_budget`/`call_depth_allowance` are doubled for Complete
because thunks add live slots. With one path the numbers must be ONE function of
the program, computed from whether `ValueCallLazy` occurs at all — which is
exactly `policy.lazy_calls`. So the branch becomes a parameter, not a mode test.

---

## 4. Non-goals

- **No change to the public `Mode` names.** `{-# MODE strict #-}` keeps working.
- **No attempt to make Strict lazy.** The RT contract (no thunks at run time,
  statically bounded call stack) is the reason `Strict` exists.
- **No merging of the two `def_arg_*` policies.** That work is done (OD-69).
- **No change to Complete's semantics.** It is the Haskell 2010 target.

---

## 5. Anti-goals (what would make this a failure even if it works)

| Anti-goal | Why |
|---|---|
| Strict ever emits `ValueCallLazy` | breaks the RT contract; the whole point |
| Strict accepts a cyclic program | the stack bound is what makes it RT |
| A test that passes in one mode and not the other for a NON-policy reason | means two paths survived |
| `EvalPolicy` leaking into `ast::Program` | it is a lowering input, not a syntax property |

---

## 6. Acceptance, measured not asserted

1. `grep -c 'Mode::Strict\|Mode::Complete' rill-lang/src/lower.rs` ≤ 2 (the two
   policy reads), from 23.
2. A Strict compile of any program emits **zero** `ValueCallLazy` — pinned by a
   test that walks every fragment's instructions.
3. A Strict compile of a recursive `where`/`let`/top-level program is REJECTED
   with a "recursive" message (OD-76 stays closed).
4. A Complete compile of the same program runs and produces GHC's answer.
5. The gate's failing-NAME set is unchanged (26), run with
   `RUST_MIN_STACK=33554432`.
6. `tests/strict_let_sharing.rs` and `tests/local_recursion_rejected.rs` still
   pass — they pin the two contracts the merge must not break.
7. clippy 0.

---

## 7. Order of work, each step gate-checked

| Step | Work | Expected |
|---|---|---|
| **1** | Introduce `EvalPolicy` next to `Mode`, derive it, and thread it into `Lowerer` **without changing behaviour** (both flags read from `mode`). | gate unchanged |
| **2** | Delete the force branches (B): emit force unconditionally. | gate unchanged; IR gains no-op forces |
| **3** | Delete the `let` branch (D). | gate unchanged |
| **4** | Collapse value forms (C). | shapes change; IR-inspecting tests updated |
| **5** | Replace the capacity branches (F) with one function of `policy.lazy_calls`. | gate unchanged |
| **6** | Replace the cycle branches (E) with `policy.allow_cycles`, deleting the Strict-only paths. | gate unchanged |
| **7** | Add the zero-`ValueCallLazy` test (§6.2). | new test green |

Steps 2–3 are the safest and already implied by OD-1; step 4 is the only one
that moves IR shapes.

---

## 8. Why this is worth doing

| | Now | After |
|---|---|---|
| Mode branches in `lower.rs` | 23 | ≤ 2 |
| Concepts | "strict mode" and "complete mode" (2 evaluators, apparently) | one evaluator + 2 named policies |
| Danger | a branch in the WRONG place is invisible (OD-1 hid in one for months) | both decisions are named, so a third place to check them is obvious |
| Future work | "is this Strict or Complete?" asked 23 times | asked of one struct |

The measured reason, not a stylistic one: **OD-1 and OD-76 were both a
`Mode` question asked in the wrong place.** OD-1 asked it about `let`
binding-once when the answer was "both bind"; OD-76 asked it about recursion
when `check_recursion` never ran for local bindings at all. Collapsing the
questions into two named flags is what makes the next such mistake visible.
