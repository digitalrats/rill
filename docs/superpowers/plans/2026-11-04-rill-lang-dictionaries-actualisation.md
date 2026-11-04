# Runtime Dictionaries — plan actualisation (2026-11-04)

> **For the implementer:** this document does NOT replace
> `2026-10-25-rill-lang-runtime-dictionaries-design.md` (§3) or its migration
> order (§3.7). It records **what has already landed**, what changed since the
> design was written, and where §3.7 must be re-sequenced. Read both.

**Spec:** `docs/superpowers/specs/2026-10-25-rill-lang-runtime-dictionaries-design.md`

---

## 0. What was measured, and why the plan needed this pass

The design was written on 2026-10-25, before the two literal-constructor steps
(`2026-11-02-rill-lang-literal-constructors-*`) and before the instance-selection
work (`2026-11-03-rill-lang-instance-selection.md`). Measured on `a783546`:

| §3.7 step | Claim | Measured state |
|---|---|---|
| 0 | `Expr::Annot`, `ValueTy::Dict`, `Scheme.constraints`, selection table | **DONE.** `ValueTy::Dict(String)` at `ty.rs:92`; `Scheme.constraints: Vec<(String, TypeVarId)>` at `ty.rs:231`; `TypedProgram::dict_selections: HashMap<(Span, String), ValueTy>` at `infer.rs:99` |
| 0 | inference types a constrained body under GIVEN | **DONE.** `ctx.given` / `given_witness` / `in_loop` paths exist (`infer.rs:490,503,523,548`) |
| 1 | `Value::Dictionary` + `DictSlot` + every RC walker | **DONE.** `arena.rs:94` (`DictSlot::{Fragment, Kernel}`), `arena.rs:327`; the RC walkers handle it at `interp.rs:578,705,810` |
| 2 | dictionary construction at seat | **DONE.** `program.rs:549 build_dicts`, topological + validated by `dict_consistency` |
| 3 | polymorphic functions take a dictionary parameter | **NOT DONE** |
| 4 | method calls project a slot | **NOT DONE** — there is no slot projection anywhere (`grep call_slot`/`DictProject` → empty) |
| 5–6 | method-as-value, superclass projection | **NOT DONE** |
| 7 | literals as `fromInteger`, defaulting, missing kernels | **PARTLY**: literals already go through `fromInteger`/`IS` (literal-constructor step 2), so this step is *smaller* than designed; `missing_kernels` exists in `kernels.rs:144` |
| 8 | delete `ConstrainedDef` + the specialisation path | **NOT DONE** — all five paths still present |

**The five paths still exist**, with these reference counts on `a783546`:
`ConstrainedDef` 4, `lower_constrained_apply_site` 8, `instantiate_method` 9,
`lower_method_value` 2, `lower_operator_value` 2, `lower_primitive_method` 9.
The four `class_var_*` helpers the design expects to delete are also present:
`solved_ty` 3, `param_pattern` 5, `selector_index` 5, `arg_index` 9.

So §3.7's steps 0–2 are **already green**, and the plan starts at step 3. That is
good news: the groundwork the design called riskiest is behind us.

---

## 1. The measurement that decides the ordering

`method_dispatch_key` runs **714 times** over the test suite; **412** of those have
an **unresolved variable** as the selector (`Num` 352, `Eq` 52, `Ord` 4, user
classes 6). Those 412 cannot be answered by a concrete type, and today they are
answered anyway, by a guess that is then frozen — the mechanism behind OD-61, the
literal half of OD-63/OD-70.

Two attempts to replace the guess without dictionaries produced **220 and 21
regressions** (recorded in the instance-selection ledger) for one reason: every
caller of `method_dispatch_key` was written to always receive a key.

**Consequence for the ordering:** step 3 (dictionary as a parameter) is not just
"the next step" — it is the step that makes the other 412 answerable. Steps 4–6
then have somewhere to project a slot FROM. Trying to fix dispatch before a
dictionary parameter exists is what already failed twice.

---

## 2. Re-sequenced migration order

Each step must leave the gate at **no new failing names** (the 27-name baseline
plus the 25 currently failing after the instance-selection work). The count is
never the gate; the NAME SET is.

| Step | Work | Gate expectation |
|---|---|---|
| **0** | *(already done)* | — |
| **1** | *(already done)* | — |
| **2** | *(already done)* | — |
| **H** | *(done: `dad5558`)* `FuncSig` hygiene — drop the dead `signal_ins` (0 readers ever) and the derived `value_outs` (`output_value_regs.len()`), and rewrite the `value/block track` wording the AGENTS ban. This is a precondition for choosing the dictionary layout, because `FuncSig` is the struct §4.1 used to name as the precedent. | gate unchanged (26/26 names) |
| **3a** | `Scheme.constraints` becomes a LOWERING input: a constrained definition's IR takes one leading `Dict` parameter per constraint, and the seat passes the dictionary `build_dicts` already built. No call site changes yet; the extra parameter is unused. | no new failures |
| **3b** | `ConstrainedDef` call sites pass the dictionary: `lower_constrained_apply_site` stops specialising and becomes an ordinary application with one extra argument. The body is still inlined — so the gate must be unchanged; this step only moves the ARGUMENT. | no new failures |
| **4** | Method calls project a slot instead of inlining. This is where the 412 become answerable. `instantiate_method` and `lower_primitive_method` are deleted. | OD-61 and the literal half of OD-63/OD-70 are EXPECTED here |
| **5** | Method-as-value is a selector fragment (§3.8). Delete `lower_method_value` / `lower_operator_value`. | no new failures |
| **6** | Superclass projection (§3.10). | no new failures |
| **7** | Literals: already `fromInteger (IS 42#)` from the literal-constructor step, so this shrinks to "the `fromInteger`/`fromRational` instance bodies come from their dictionaries". `toInteger`/`fromEnum`/`toEnum` become `DictSlot::Kernel`s. | no new failures |
| **8** | Delete `ConstrainedDef`, the specialisation path, and the four `class_var_*` helpers; `grep` proves the five paths are gone. | no new failures |

**Why 3a and 3b are split.** The design has one step 3. Measured, the constraint
parameter and the call site that passes it are separable: 3a adds a parameter
nobody reads (no behaviour change, and the gate proves it), 3b makes the existing
specialisation path pass it. Doing both at once would make a regression
unattributable — the failure mode this session hit twice.

**Why step 4 is where the defects close, and not earlier.** A slot projection
needs a dictionary VALUE in scope at the method call. That value only exists once
step 3 put it in the parameter list. Inlining a body (today's path) needs no
dictionary, which is exactly why today's code must guess: the guess stands in for
the dictionary it does not have.

---

## 3. What this plan must NOT do

- **Do not keep two dispatch paths "for the cases that work".** Measured, the
  cases that "work" are the 302 with a concrete selector — and they work by the
  same mechanism that guesses for the other 412. A second path is what produced
  the five paths this design exists to remove.
- **Do not delete the three `method_dispatch_key` heuristics before step 4.** They
  are load-bearing for all 714 dispatches until slot projection exists. Removing
  them early is the 220-regression attempt.
- **Do not inline during step 4.** Inlining is §3.8's optimisation, and it needs a
  selector to inline; adding it in the same step makes a regression
  unattributable.

---

## 4. Open questions the design does not answer (decide before step 3a)

1. **How is a dictionary passed — as a parameter, or on its own channel?** This is
   the decision step 3a must make, and the tree already contains the precedent.

   What GHC does, measured on `-ddump-ds`/`-ddump-simpl`:
   ```
   f = \ @a $dNum x -> …      -- ONE list, but the leading entries are
   g = f $fNumInteger (IS 2#)   -- INVISIBLE arguments of known length, and
   h = f $fNumInt               -- applying one leaves `x` as the remainder
   ```
   So GHC does not use a separate channel; it uses a TYPED PREFIX — `apply` knows
   how many leading arguments are type/dictionary applications and does not count
   them against the source arity. C++ differs (`this` is genuinely outside the
   parameter list), and both work because the compiler, not the ABI, tracks it.

   **Correction (measured 2026-11-04, after `dad5558`).** `FuncSig` does **not**
   have that shape, and it never did:
   ```
   value_ins, value_outs, signal_ins
   ```
   `signal_ins` was a leftover of the block track, which `b8fff9d` deleted
   ("signals on the value track, block track deleted"). It had **0 readers** for
   its whole life — `git grep sig.signal_ins b8fff9d^` is empty, i.e. it was dead
   even in the block era — and every one of its 10 constructors passed `0`.
   `value_outs` was duplicate state (`output_value_regs.len()`, 1 reader). Both
   are now removed; a buffer is an ordinary value, so its arguments are
   `value_ins` like any other. **`signal_ins` is a warning, not a precedent:** a
   "channel" field added for symmetry outlived the mechanism it described by a
   month and nobody noticed. A `dict_ins` added the same way would repeat it.

   The real precedents are narrower and both measured:
   - **`ValueReadParam { dst, idx }`** — the only instruction that reaches a
     global table by INDEX instead of naming a register. Shape to borrow; but see
     OD-71: its write path is unobservable from a program, so it is not proof that
     an ambient dictionary store works.
   - **`num_capture_cells` + `ValueReadCell`** — a genuine second channel, live
     (60 sites), but it carries FREE VARIABLES. A dictionary is not a free
     variable, so borrowing it would make a constraint look like a closure.

   The measured constraint that decides the layout is `run_call`
   (`interp.rs:7038`): value arguments bind DENSELY from `base + 0`:
   ```rust
   for (i, a) in regs.iter().take(value_ins).enumerate() {
       world.value_regs[base + i] = …
   }
   ```
   Through BOTH `ArgsSource` arms (`Registers` and `EnvTail`), so the shift cost
   of a prefix is paid twice, and `apply_callable` (`interp.rs:5253`) clamps
   partial application by `value_ins` as well. Three options:

   | Option | `FuncSig` | `run_call` | Cost |
   |---|---|---|---|
   | (a) tail | `+ dict_ins` | dicts at `base + value_ins ..` | one range; both `ArgsSource` arms keep their meaning |
   | (b) prefix (GHC's shape) | `+ dict_ins` | shift every arg by N | both arms + `apply_callable`'s clamp + the `EnvTail` split |
   | (c) ambient table by index (like `ValueReadParam`) | — | `ValueReadDict { idx }`, no register position | cannot express two different dictionaries at two sites in one body |

   **No recommendation yet.** (a) still costs a field on `FuncSig` — the struct
   this section just showed is the wrong home for speculative channels. (c) has
   the right shape but OD-71's unproven lifecycle. Decide (a) vs (c) at the start
   of step 3a, with a test that pins the choice, rather than recording one now.
   (b) is rejected on measurement: it is the only option that rewrites both
   argument arms and the partial-application clamp.

2. **What does a `Dict` parameter do to `method_dispatch_key`?** Once the
   dictionary is a parameter, the class variable is known from the DICTIONARY's
   type, not from the selector. Whether `method_dispatch_key` can be deleted
   outright or only narrowed is a step-4 question, but step 3a must record which
   of the 412 it expects to stop needing.

3. **Does defaulting move?** §3.5 keeps defaulting at the end of inference. After
   step 4, a defaulted literal must name a dictionary too; the design's §3.6 says
   `fromInteger dictNumT n`, so the defaulted type must be materialised as a
   dictionary. Step 7 owns this, but step 4 must not make it impossible.

---

## 5. First task, stated so it can be executed

**Task 3a: a constrained definition's IR takes one leading `Dict` parameter.**

Files: `rill-lang/src/ir.rs` (the fragment signature), `rill-lang/src/lower.rs`
(the definition's fragment header), `rill-lang/src/types/ty.rs` (only if the
`Dict` placement question above forces a second shape).

Interfaces:
- Consumes: `Scheme.constraints` (`ty.rs:231`), `ValueTy::Dict` (`ty.rs:92`),
  `Ir::dicts` / `build_dicts` (`program.rs:549`).
- Produces: a definition whose `Scheme.constraints` is non-empty lowers to a
  fragment taking one `Dict` per constraint BEFORE its source parameters, and the
  seat passes the dictionary selected for the concrete call. Nothing reads it yet.

Acceptance, measured, not asserted:
- the gate's failing-NAME set is unchanged;
- a constrained definition still runs (`g :: Num a => a -> a; g x = x + 1` at
  `Int` and at `Double`);
- the fragment's parameter count is `constraints.len() + source_arity`, which a
  unit test pins — that number is the thing question 1 is about.

---

## 6. Why this order is better than "static where it works, dynamic elsewhere"

| | Hybrid (static stays, dynamic added) | This order (dictionaries everywhere, inline later) |
|---|---|---|
| 412 free-selector dispatches | still have no type to dispatch on — the hybrid does not answer them | answered by the dictionary parameter |
| Paths | a SIXTH path, on top of the five | five become one |
| Defects OD-61/63/70 | fixed one by one, each with its own patch | fixed as a class |
| Inlining | already the default, and it is what forces the guess | becomes §3.8's optimisation, over a selector |
| Risk | every new case must decide which path to take | one mechanism, stepwise, each step gate-checked |

The measured fact that settles it: **58% of dispatch decisions happen where the
hybrid has nothing to dispatch on.** A model that keeps static dispatch "where it
works" is keeping it for the minority and leaving the majority on the guess.
