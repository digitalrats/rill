# DOCS-GAPS / open conformance defects

> Living register. Every entry is an **open defect** or a **missing capability**,
> never "acceptable behaviour". Per `AGENTS.md`: a defect that predates a change is
> still a defect; "pre-existing" describes age, not status.
>
> **A documented deviation is still an error.** Recording a divergence here does
> not make it acceptable, settled, or a design choice — it only makes it visible
> and trackable. Do not cite a row in this file as justification for behaviour, as
> a reason not to fix something, or as "by design" unless the row's status is
> explicitly `by design` (which requires a recorded rationale approved by the
> user, not a self-assigned label). When reasoning about what the system should
> do, every non-`closed` row counts as a bug.
>
> Status values: `open` (no owner yet), `scheduled` (a plan task will close it),
> `by design` (deliberate, user-approved rationale recorded in the row),
> `closed` (delete the row).
>
> **Every currently-failing test must be NAMED in some row's reproduction
> cell.** That is the cheapest audit this file has: run the suite, collect the
> failing test names, and check each one appears here. Measured 2026-11-09: ten
> of the seventeen failures were named NOWHERE (OD-95…OD-103 were written from
> that audit), which is how a register drifts out of step with the suite without
> any row looking wrong. A row whose repro test now PASSES is the other half of
> the audit — see OD-32/OD-35/OD-37, closed that way.
>
> **The status is the FIRST word of the last cell, in lower case** (`open`,
> `scheduled`, `deferred`, `by design`, `closed`). Do not test the cell for the
> substring "closed": a still-open row may legitimately say so in its text
> ("the bound-name half is closed, the literal-argument half is not",
> "`open` — half done: (a) closed by stage 7a"). Reading the substring instead
> of the leading word is what once kept 38 closed rows in this table.

## Open defects (wrong behaviour, no licence to remain)

| ID | Defect | Reproduction | Status |
|---|---|---|---|
| OD-123 | **A `=>` context is only RECOGNISED at the outermost level of a signature; anywhere else the parser reports a syntax error instead of GHC's "Illegal qualified type".** Haskell 2010 §4.1.1 allows a context in exactly one place — between `::` and the body type — so `f :: Int -> Ix i => Int` and `f :: (Ix i => Int) -> Int` are not Haskell 2010 at all. GHC 9.10.3 says so precisely (`Illegal qualified type: Ix i => Int … Perhaps you intended to use RankNTypes`); rill says `expected definition name, found FatArrow` / `expected RParen, found FatArrow`, which names the TOKEN rather than the rule. The parse tree is not wrong (the forms are rejected), so this is a DIAGNOSTIC defect, not an acceptance one. `parse_paren_type` calls `parse_type_expr`, which never looks for a context, so a nested `TConstrained` is unreachable — `render.rs` documents that assumption. | `f :: Int -> Ix i => Int = 1;` → `parse error: expected definition name, found FatArrow` (GHC: `Illegal qualified type`). `f :: (Ix i => Int) -> Int = 1;` → `expected RParen, found FatArrow`. `f :: [Ix i => Int] -> Int` → `expected RBracket, found FatArrow`. Control accepted: `f :: Ix i => Int -> Int`. | open — diagnostic wording; the rejection itself is correct |
| OD-154 | **`value_tys` of a LIBRARY module keeps type variables that only the CALLER can solve.** `Data.Array`'s body `listArray b es = arrayFromListChecked b (rangeSize b) es` is typed once, in its own module, while `i` is a variable (`Var(304)`). `refresh_value_tys` re-resolves the record when a GROUP closes — and `Data.Array`'s group closes BEFORE any program uses it — so that variable is frozen in the record permanently. Lowering then reads `value_ty_at(5872)` as the answer for a SPECIALISED call and gets `Tuple2 Var(304) Var(304)` where the call site had solved `i := Idx`. This is NOT "the body is legitimately polymorphic": GHC keeps the body polymorphic in its SIGNATURE and passes a DICTIONARY value `$fIxIdx` to the call, whereas rill leaves the TYPE unresolved inside a record that a later phase consumes. General to `value_tys`, not to `Ix`: any library body whose type mentions a variable its caller fixes is affected; `Ix` is only where it was caught. | `tests/array_immutable.rs::q1_user_ix_instances_drive_both_reads_and_construction`. Repro of the record itself: infer `import Data.Array; data Idx = Idx Double Double; instance Ix Idx where { range b = [fst b]; index b i = 0; inRange b i = true; rangeSize b = 1; }; x = (listArray (Idx 0 0, Idx 0 0) [7.5]) ! (Idx 0 0)` and read `env.modules[6].value_tys[(5872,5873)]` → `Con(#12,[Var(304),Var(304)])`, while GHC 9.10.3 compiles the same program and answers `7.5`. **PROGRESS (2026-12-01), four causes removed while tracing it:** (a) `cv` for an arity-0 class was solved from the selector, giving the COMPONENT instead of the instance type — GHC's `$fIxTuple2_$crangeSize :: ((a,b),(a,b)) -> Int` settles the shape; (b) the instance key was the HEAD, dropping the full-type spelling the registry may hold; (c) a `case` scrutinee with a KNOWN type was re-typed against fresh variables, so its pattern bound placeholders (this fixed a gate test); (d) the SUPERCLASS tower was checked for only `Functor`/`Applicative`, so an illegal `instance Ix Idx` (no `Ord Idx`) reached `dicts::plan`. The record itself is still wrong: `Data.Array`'s `value_tys[(5872,5873)]` remains `Con(#12,[Var(304),Var(304)])`. **MEASURED (2026-12-01, second pass) — the class variable in an instance BODY is the instance's own HEAD PARAMETER, never the instance type.** GHC 9.10.3, `-ddump-simpl`, on the minimal instance `instance (C a, C b) => C (a, b) where m bnd = case bnd of { ((lo1,lo2),(hi1,hi2)) -> m (lo1,hi1) + m (lo2,hi2) }`: `$cm1 = \ @a @b $dC_a $dC1 bnd -> … ($dC_a (lo1,hi1)) + ($dC1 (lo2,hi2))`. The nested call applies the CONTEXT's dictionary — `$dC_a :: C a` — to the pair, so `i` inside the body is `a`, and at `a := Idx` it is `Idx`. The body selects NO instance; it consumes one it was handed. rill's record agrees on the SHAPE: typing that body at `container = Tuple2 Idx Idx` gives `value_tys[(4536,4545)] = Con(#12,[Var(1),Var(1)])` — ONE shared variable in both slots, i.e. `i` is the head parameter `a`, not `(Idx,Idx)`. **A HYPOTHESIS WAS TESTED AND REFUTED:** setting `cv_subst := arg_vty` (making `i := (Idx,Idx)`) moved the failure into `Data.Array` and introduced `cannot unify value type Idx with (Idx, Idx)`; it was reverted. The defect is therefore NOT how `i` is solved — it is that the nested `rangeSize ((lo1,hi1))` is treated as a NEW SELECTION requiring a dictionary for the INSTANCE's type. Measured: `dict_slot_available` asks `dict_for` for `Ix (Tuple2 Idx Idx)` (`cv_subst = Ty(Tuple2 Idx Idx)` from the argument, `ty_name = Tuple2`) while `dict_index` holds exactly `Ix Idx`, so it answers `no dict` at every site. `Ix Idx` is the CORRECT and sufficient entry — it is what the program's own `listArray`/`!` sites build. **THREE CANDIDATE FIXES WERE MEASURED AND ALL THREE REFUTED** (2026-12-01, so no later pass repeats them). (1) *Widen `GivenVar::witness_of` to `vty_mentions_tyvar`* — the arm's own doc comment says an arity-0 class "is witnessed by the variable occurring ANYWHERE in the type", and the code matched only a bare `Var`/`TyConApp`. Widening it made the GIVEN path fire (measured: the nested `rangeSize` then sees `givens = ["(Ix:Con(#29,[]))", "(Ix:Con(#29,[]))"]`, i.e. `Ix Idx` twice), but it did NOT resolve the call, and it cost THREE regressions (`array_matrix::transpose_is_an_involution_checked_with_structural_equality`, `haskell2010_syntax_gaps::list_append::append_binds_tighter_than_comparison`, `type_ctor_app::parameterized_sum_payload_ordering`) — so it is too broad for the shape it targets. (2) *Re-solve the class variable from the signature (`class_var_solved_ty`) before asking the given* — measured, `subst_var` comes back as `Con(#29,[])` = `Idx` for a top-level call, but as the still-open `Var(0)` at the site that matters, and `class_var_solved_ty` deliberately returns `None` for an unresolved result, so the lookup never happens. (3) *`cv_subst := arg_vty`* (reported above) — refuted earlier. The measured conclusion is that the nested call inside an instance body cannot be resolved by widening the witness match or by re-solving the variable: what it lacks is the CONTEXT'S DICTIONARY as a parameter (§3.7 stage 4/5). **THE PLANNING HALF KEEPS THE LINKAGE AND THE DISPATCH HALF DOES NOT** (measured 2026-12-01): `DictPlan` carries `ty: ValueTy` and `class_var: String` — the pair "this class variable means this type", which is what `instance Ix (Tuple2 a b)` binds — while `DictDesc` carried only `ty_key` (the HEAD, `Tuple2`) and `id` (a display string). Adding `ty`/`class_var` to `DictDesc` compiles and changes nothing on its own, because `dict_slot_available` is reached with `current_slot = None` on this path: the body is being INLINED, not compiled as a slot, so there is no slot to read elements from. A second attempt routed the call through `inlining_def` (the body's context map, measured `{"Ix"}`), which is present — but it maps the class to the body's OWN type, so substituting it made the nested call re-enter the instance it was already in (`recursive class method rangeSize for type Idx`), and gating it on "the operand cannot name its type" (`Var`, or a constructor applied to fewer arguments than it declares — measured `Tuple2` with none) left the gate at 21 unchanged. All of it was reverted: `+262` lines that moved nothing. The measured shape of the defect is therefore sharper than "a missing parameter": on the INLINE path there is no dictionary value at all, because `compile_dict_method` never ran for this body. **THE GLOBAL LOOKUP WORKS AND IS NOT THE PROBLEM** (measured 2026-12-01): `any_instance_of` (`ty.rs`, zero callers) answers `Ix Idx` = `true`, `Ix Tuple2` = `true`, and `Ix Tuple2 Idx Idx` = `false` — that last one because NO module declares such an instance; the registry holds `Ix (Tuple2 a b)` under the HEAD `Tuple2` and `Ix Idx` separately. So an earlier attempt to look up `Ix (Tuple2 Idx Idx)` was searching for a thing that does not exist. The actual refusal is later and narrower: `dict_for` FINDS the `Ix Idx` descriptor and `dict_slot_available` then reports `slot not a fragment` because that descriptor is still `nslots=0 methods=[]` — its own slots have not compiled yet. So the defect is an ORDERING one on the inline path: the body of `listArray` is pasted and asks for `rangeSize` before the `Ix Idx` dictionary it needs has been filled. **BUILDING THE SLOTS UP FRONT IS ITSELF THE DEFECT** (measured 2026-12-01): a slot is the way a method body is CHOSEN, so it cannot be built before the bodies it chooses between. Measured in `build_dict_descriptors`, plan order `["Eq:Idx", "Ord:Idx", "Ix:Idx"]`: — START  Eq:Idx  row=0 FAILED Eq:Idx  method `/=`: cannot resolve method `==` of `Eq`: the argument type is not concrete START  Ord:Idx row=0      (the failed row was popped, Ord took row 0) START  Ix:Idx  row=1      (no DONE line — it never completed) pending_dicts: ["Ord:Idx slots=0", "Ix:Idx slots=0"] — The FIRST entry already fails with the same class of error this row is about — compiling a method body in isolation, before the dictionary machinery it needs exists — and the failure cascades: rows are popped, indices shift, and `Ix:Idx` is left with `slots=0`. GHC never does this: `$fIxTuple2` is a FUNCTION of its element dictionaries (`$fIxTuple2 = \@a @b $dC_a $dC1 -> …`), so "the dictionary" is computed where it is demanded rather than materialised ahead of every body. rill materialises the whole table first, which is a cycle: a slot needs a body, a body needs a slot. **THE INLINE PATH'S ARGUMENTS ARE BOUND, BUT THEIR TYPES ARE BARE VARIABLES** (measured 2026-12-01). Tracing `rangeSize ((lo1, hi1))` inside `Data.Ix`'s tuple instance: — inlining_def = {"Ix": Idx}      (the body's own context, correctly instantiated) current_slot = None             (inlined, not compiled as a slot) locals       = ["lo1:Var(1)", "hi1:Var(1)", "lo2:Var(2)", "hi2:Var(2)"] — Nothing is LOST — the registers exist and `lo1`/`hi1` correctly share ONE variable (they are the same head parameter `a`, matching GHC's `(lo1, hi1)` pair). What is missing is the LINK from that variable to the type the context names. Applying `inlining_def` at the three `scope.insert` sites AND at the pattern-binding site (`lower_pattern_test`, where `lo1`/`hi1` are actually bound) compiles, keeps the gate at 21 with no regressions, and does NOT fix the test: measured, the helper is never reached with a `Var` on this path, because the failing call is decided before those scopes exist. So "the argument was dropped" is wrong — the argument is present and untyped, and typing it at the binding site is not where the decision is made. **THE ROOT CAUSE IS A CASCADE THAT STARTS IN `Eq:Idx`** (measured 2026-12-01). `build_dict_descriptors` reports, in order: — ROW    Eq:Idx   methods=["==", "/="] OK     Eq:Idx   method === ERR    Eq:Idx   method /=  ->  method `/=`: cannot resolve method `==` of `Eq`: the argument type is not concrete ROW    Ord:Idx  methods=["compare","<","<=",">",">=","min","max"] ROW    Ix:Idx   methods=["range","index","inRange","rangeSize"] SKIP   Ord:Idx  because `Eq Idx` SKIP   Ix:Idx   because `Ord Idx` — `Ix` declares `class Ord i => Ix i`, so its dictionary needs `Ord Idx`, which needs `Eq Idx`. `Eq:Idx` compiles `==` and then fails on `/=`, so `Ord:Idx` and `Ix:Idx` are both SKIPPED as "superclass would dangle" — and `Ix:Idx` therefore never enters its slot loop at all (measured: zero `TRY` lines for it). Every downstream symptom in this row — `dict_for` finding a descriptor with `methods=[]`, `slot not a fragment`, the inline path having no dictionary — is this ONE failure propagating. The `(/=)` body is `class Eq`'s DEFAULT (`\x -> \y -> if x == y then False else True`), and inside it `x == y` cannot be resolved even though the slot is being built with `cv=a, ty=Idx, arity=0`, i.e. `a := Idx` is already supplied. `DictPlan::class_var` is `a` and `plan.ty` is `Idx`, so the substitution handed to `signature_param_and_result_tys_conv` is right; what fails is the nested `==` selection inside a DEFAULT body, whose operand is the class variable itself and whose dictionary is the one under construction. **CLOSED 2026-12-01.** The root cause was the cascade measured above, and the two fixes are in `4bdb92c`: (1) INSIDE a dictionary slot a CONCRETE operand names its own instance — the span record is what is unreliable there (one AST, many instantiations), not the operand's type, which is concrete because a slot is compiled under `plan.ty`; `Eq`'s default `(/=)` reached `x == y` with `arg_vty = Idx` and was refused only because the slot rule returned `None` unconditionally. (2) OUTSIDE a slot with nothing recorded, the ENCLOSING DEFINITION'S context is the answer: `checkedOffset :: Ix i => …` is a constrained definition that lowering INLINES, and at `inRange b ix` inside it there is no slot, no span record and no operand type (measured `inslot=false current_slot=None operand=None sel_count=0`) while `inlining_def` already says `{"Ix": Idx}` — the same fact a slot gets from `plan.ty`. VERIFIED after the fix: the repro's plan is `Eq:Idx, Ord:Idx, Ix:Idx` with every `Ix:Idx` method compiling (`range`, `index`, `inRange`, `rangeSize` all OK); the NESTED form also plans and compiles (`Eq:Tuple2 Idx Idx, Ord:Tuple2 Idx Idx, Ix:Tuple2 Idx Idx`); and the gate moved 21 → 20 with `array_immutable::q1_user_ix_instances_drive_both_reads_and_construction` fixed and no new names. **REOPENED (2026-12-02) for the `Array` INSTANCE, measured.** The cascade fix above closed the `Ix (Tuple2 …)` path; `Eq (Array i e)` still fails, by the SAME shape one level down. Measured in `build_dict_descriptors` | **open — RE-MEASURED 2026-12-15: the cited test and the program repro now PASS (answers 7.5; `assocs==assocs` True, `==` False on unequal); ONLY the internal record claim still holds — `Data.Array.value_tys` still carries 117 entries containing `Var` (e.g. `Con(#12,[Var(301),Var(301)])`). Keep for the record, not for the reproduction.** |
| OD-163 | **Forty-one of §9's Prelude names are ABSENT from rill, so the Prelude is not Haskell 2010's Prelude.** Measured by referencing each name as a VALUE from a program (`probe = <name>;`) and requiring a compile: 41 names remain absent — `$`, `=<<`, `$!`, `!!`, `^^`, `concat`, `unwords`, `splitAt`, `replicate`, `cycle`, `scanl`, `scanr`, `last`, `init`, `zip`, `zip3`, `zipWith`, `unzip`, `lookup`, `lines`, `words`, `unlines`, `and`, `or`, `any`, `all`, `notElem`, `takeWhile`, `dropWhile`, `span`, `break`, `mapM`, `sequence`, `maybe`, `either`, `curry`, `uncurry`, `until`, `asTypeOf`, `undefined`, `seq`. rill does have `map`, `filter`, `foldl`, `head`, `tail`, `length`, `concatMap`, `(++)`/`(:)`, and the eight now-resolving `Foldable` names `foldr`, `foldr1`, `null`, `elem`, `sum`, `product`, `maximum`, `minimum` (plus `error` in applied form; bare `probe = error;` is still `unknown identifier`). | `probe = replicate;` → `unknown identifier `replicate``; same for all 41. Control: `probe = map;` compiles; `null []`, `sum [1.0]` and `error "x"` now compile. | open — owner: rill-lang (prelude surface). Under AGENTS.md ("a missing construct needed to implement the task is part of the task") these are not optional: §9 defines them, `Data.List` only generalises some of them (`genericLength` etc.), and no test can pin §9 conformance while they are absent. |

## Missing capabilities (Haskell 2010 / GHC Prelude present, rill absent)

| ID | Capability | Reproduction | Status |
|---|---|---|---|

## Runtime typeclass dictionaries — NOT NEEDED, proven (2026-12-08)

> Formerly "planned, not implemented (stages 3–8)". That framing was wrong in
> both directions: the stages were never going to be needed, and the description
> of what exists was itself out of date. This section now records the
> MEASUREMENT that settles it.

**The conclusion: a dictionary never has to reach the runtime.** A class method
is chosen statically and compiled to a fragment; the fragment is then called
like any other function. Nothing at run time selects an instance, so nothing at
run time needs a table of instances. GHC agrees and says so in its own Core:
`$fShowDouble`, `$fNumDouble`, `$fArrowMyKleisli` are BINDINGS, and the call site
is `arr ($fArrowMyKleisli $fMonadMaybe) …` — the choice of instance is decided
where the program is typed, and the dictionary is an argument of a
compile-time-generated function, not a value that exists at run time.

**Measured in rill, on the compiler's own artefacts:**

| Claim | Measurement |
|---|---|
| A dictionary never reaches execution | `Value` has NO `Dictionary` variant at all (`arena.rs`: `Int`, `Double`, `String`, `Sum`, `Callable`, `List`, `Map`, `Set`, `Array`, `Bytes`). There is nothing to carry. |
| No runtime instruction loads one | `ValueLoadDict` / `ValueLoadDictSlot` appear **nowhere** in `ir.rs`, `interp.rs` or `lower.rs` (grep: zero hits). |
| The interpreter has no dictionary arm | `interp.rs`'s only mentions are `dicts: Vec::new()` in four `Ir` literals (an empty COMPILE-TIME table), plus TWO comments describing a `Dictionary` clone/compare shape that the code no longer has — the arms are `_ => v.clone()` and `_ => kind_rank(a).cmp(...)`. Dead commentary, not an execution path. |
| `Ir.dicts` is a COMPILE-TIME table | Its only readers are the compiler (`pending_dicts`, `dict_for`, `dict_slot_available`) and the tests that inspect the plan (39 in `dictionaries.rs`, 1 each in `numeric_tracks.rs`, `od68_derived_context.rs`, 2 in `typeclass.rs`). |
| Dispatch is still static | A method call selects a body at lowering (`dict_for` → slot → fragment) and β-reduces or applies it. `dict_selections` is recorded by inference and read by lowering to choose the body — it is not a runtime value. |

So stage 3 ("construct one dictionary per used pair at seat") has no consumer: a
`Vec<ArenaRef>` table on the world would exist only to be looked at by nothing.
Stage 4 ("a dictionary parameter"), stage 5 ("slot projection"), stage 6
("method-as-value selectors"), stage 7 ("superclass projection") and stage 8
("literals as `fromInteger`") are all ways to ROUTE a dictionary to a call. Once
the caller's instance is known where the call is compiled, there is no route left
to take — which is what the compiler already does.

**What the stages were mistaken for.** The observed defects are real, but they are
not "missing runtime dictionaries":

* a method whose class variable is fixed by an ENCLOSING context rather than by
  this call's arguments needed the dictionary that inference already computed to
  be consulted at the point of lowering — measured and closed for the `arrow`
  family (the plan held `Arrow MyKleisli Maybe` while lowering used an abstract
  `Var Var Var`), and closed as well for the OTHER direction: a class variable
  fixed by DESTRUCTURING the result is now both bound and recorded, so
  `Box (\x -> return x)` matched by `Just`/`Nothing` runs and prints `3.0` as
  GHC does. Neither was a dictionary problem; both were records that did not
  exist;
* a dictionary that cannot be built at all must be REPORTED, not silently
  half-filled — that is `DictGap`, and it is the subject of OD-144;
* `DictDesc`/`DictSlot` remain useful as the COMPILE-TIME representation of "one
  body per method of an instance", which is exactly what `Ir::dicts` is.

**What this means for the listed sub-items**, which are consequently withdrawn:

| Former item | Verdict |
|---|---|
| Stage 3 — dictionary construction at seat | NOT NEEDED. No runtime consumer exists, by construction. |
| Stage 4 — dictionary parameters | NOT NEEDED. The instance is chosen where the call is typed; a parameter would carry a value nothing reads. |
| Stage 5 — slot projection, delete `instantiate_method`/`lower_primitive_method` | NOT NEEDED as stated. Those paths choose a body statically, which is the whole job. Any remaining duplication is an internal-tidiness question, not a dictionary one. |
| Stage 6 — method-as-value selectors | NOT NEEDED. `fold (+)` builds a closure over a statically known body; a `(dict_ref, slot)` pair would be a reference to a value that does not exist at run time. |
| Stage 7 — superclass projection | NOT NEEDED at runtime. `supers` is compile-time structure; the SUPERCLASS body is selected the same way as any other. |
| Stage 8 — literals as `fromInteger dict n` | NOT NEEDED in that form. Literal elaboration and defaulting are type-level decisions (§4.3.4), already implemented in inference. |
| `supers` heap-cloned in `pool_clone_value` | NOT APPLICABLE: no dictionary value is ever cloned, because no dictionary value is ever made. |
| Six `KernelId` variants with no IR instruction | NOT A DEFECT: `KernelId` does not exist at all any more, and each of the six primitives it named is reachable through `ValueBuiltinOp` or a dedicated instruction (`negate`/`abs` as `ValueBuiltinOp::NegateInt`-family, `fromInteger` as `ValueInstr::ValueFromInteger`, `compare` as `ValueInstr::ValueCompare3`). See the measurement below. |

> **If a future change does introduce a runtime dictionary value**, this section
> is the specification of what it would have to be for: something at run time
> that SELECTS a body. Today nothing does.

### `KernelId` no longer exists — the surface is `ValueBuiltinOp` (2026-12-08)

This subsection used to table six `KernelId` variants "declared but with no IR
instruction". **Every part of that is stale**, and the type it described is gone:

| Former claim | Measured today |
|---|---|
| `KernelId` declared in `arena.rs` | No `enum KernelId` / `struct KernelId` / `pub use KernelId` anywhere. Three COMMENTS still say the word (`interp.rs`, `compiler.rs`, `ir.rs`) and nothing else. |
| `KernelId::Compare` blocked on `ValueCompare3` | `ValueInstr::ValueCompare3` exists (`ir.rs:1283`) and is used. |
| `KernelId::FromInteger` blocked on `ValueFromInteger` | `ValueInstr::ValueFromInteger` exists (`ir.rs:1300`), is implemented in `interp.rs`, and the numeric tracks share one representation. |
| scalar `Negate`/`Signum`/`Abs` blocked on a `ValueUnOp` | No `ValueUnOp` exists — and none is needed: the scalar forms are `ValueBuiltinOp::NegateInt` / `NegateInteger` / `NegateDouble` / `AbsInt` / `AbsInteger` / `AbsDouble`, i.e. ordinary builtin operations. |
| `KernelId::Recip` blocked on `ValueRecip` | `recip` is a Prelude-level definition over `/`; no instruction of its own is required. |
| buffers "already have `UnOp::Neg`" | the buffer form is `ValueInstr::ValueBufferUn` (`ir.rs:1594`), which is what exists. |

So the primitive surface is **`ValueBuiltinOp`** (the builtin operation table)
plus the dedicated value instructions, and the items the table called blockers
are present and executing. There is no leftover `KernelId` work, and the three
comments naming it are the only trace.

**What this does NOT claim:** that every §9 Prelude operation is reachable. That
is a separate question with its own row (OD-163 for the absent names); a name
can be missing from the Prelude surface while every instruction it would need
exists.

### `supers` is heap-cloned in `pool_clone_value` — WITHDRAWN

This subsection described `Value::Dictionary`'s `supers` arm. That variant does
not exist in `Value` (`arena.rs`: `Int`, `Double`, `String`, `Sum`, `Callable`,
`List`, `Map`, `Set`, `Array`, `Bytes`), so there is no `supers` field to clone
and no pool arm to add. Withdrawn together with the stages it belonged to — see
the section above.

## `Thunk` is a binary arrow (2026-11-05) — CLOSED

`ValueTy::Thunk` is `Thunk(Box<ValueTy>, Box<ValueTy>)` — exactly `* -> *`, one
argument and one result. It previously carried a vector pair, which let ONE
variant mean an arrow, a flat n-ary function, a constant and "not known yet".
The change deleted: the single flat construction site, three `flatten_thunk`
copies (now one, public, in `types/ty.rs`), `is_curried_thunk` (unreachable in
the binary form), `is_unknown_thunk` and `ValueTy::const_ty` (both dead), and the
call-arity reads of `Scheme::lam_count` (which stays as a λ-HEAD count, its only
legitimate meaning). Design note and measurements:
`docs/superpowers/specs/2026-11-05-thunk-as-binary-arrow.md`; plan:
`docs/superpowers/plans/2026-11-05-thunk-as-binary-arrow.md`.

Two behaviours this change FIXED, both measured against GHC 9.10.3:

- `f :: Double -> (Double -> Double); f x = \y -> x + y; f 1.0 2.0` was rejected
  ("expects 1 argument(s), got 2") because a λ-head count was read as the call's
  arity; GHC accepts it.
- a closure's result type inside `map`/`concat_map` was "unknown"
  (`Thunk(elem, vec![])`), which now has no spelling; the replacement is a free
  variable, and the difference is observable — writing `Unit` there instead
  rejected every element-returning closure reached from `(!)` inside `ixmap`.

## Built-in instances: table-at-seat (2026-11-06) — architectural debt, NO measured defect

Moved to its own note:
[`specs/2026-11-06-builtin-instances-table-debt.md`](specs/2026-11-06-builtin-instances-table-debt.md).

**Summary:** an earlier version of this file called "built-in instances are created
BEFORE the program runs" the root defect of the execution model. Six measurements found
no program that behaves differently under "build at seat" than "build on first
execution" — unreachable call sites are discarded by lowering, and a seat builds fresh
instances so repeated runs stay independent. The claim that it produces wrong behaviour
is withdrawn. The INDEX-based table (`Ir::builtins`, `WorldState::builtins`,
`ValueCallForeign { instance }`) remains real decoupling work because it gives a
per-thread region nowhere to put state (OD-71, and the dictionary channel), but it is not a bug fix. The
parameter-addressing half (OD-80) and the phantom `q` half (OD-79) WERE real defects and
are closed.

## Open defects found while narrowing `Thunk` (2026-11-05)

### The FFI channel counters — CLOSED

Four counters described a shape the language does not have. All four are gone.

- **`FuncSig::value_ins`** — a fragment's "arity". Measured: inside a program it
  was ALWAYS `0` or `1` (647×`1`, 383×`0`), because `emit_call` decomposes a
  multi-argument call into nested unary dispatches and the parser curries every
  application; `f x y z; f 1.0 2.0 3.0` lowers to fragments of `1`. A λ with two
  parameters is not even expressible (`\\a b -> a` is a parse error). The field
  is deleted; `run_call` splits a lazy env by `num_capture_cells` (an exact
  number) and binds the caller's argument list as it is.
- **`signal_ins`** — duplicated `srcs.len()` (measured 4/4 identical). Deleted.
- **`signal_outs`** — a foreign call returns ONE value, so an output COUNT cannot
  describe it: a `Pair (FixedBuffer Double) (FixedBuffer Double)` is one
  record-typed value with two FIELDS, and `Pair Int Int` has two fields and zero
  buffers. Deleted, with the multi-output assembly in lowering.
- **`n_buf_args`** — an `operands` count that was always the site's own
  `srcs.len()`; renamed and reduced to that.

The `MultichannelBlock` path went with them: measured, nothing in the workspace
calls `register_multichannel_block`, and a foreign call has one result to
dispatch to. `MultichannelBlockBuiltin`, `BuiltinFactoryKind::MultichannelBlock`,
`register_multichannel_block`, `BuiltinInst::MultichannelBlock` and
`outs_from_typeexpr` are removed. The result-element VALIDATION they carried was
not dropped: `validate_result_typeexpr` keeps "the host must be able to produce
the result's element" (`FixedBuffer Int` is still rejected).

**What replaced the heuristics.** `exec_value_foreign` now UNBOXES each operand
(a buffer's own page, or a scalar broadcast) and BOXES one result, so
`Algorithm::process(Option<&[T]>, &mut [T])` keeps its plain-slice API and
nothing outside `rill-lang` changed. The old code asserted that input and output
registers must DIFFER and copied the input into a scratch buffer first; both were
guesses about the algorithm's behaviour, and `rill-core-dsp`'s design permits
writing the output in place (`OnePole::process` reads `input[i]` then writes
`output[i]`). Tests: `tests/ffi_boundary.rs`, `tests/one_result_one_arity.rs`.
Gate: 1396 passing / 27 failing, the same SET as HEAD.

### `is_unknown_thunk` and the `Thunk([], [])` it looks for are both dead — CLOSED

Removed with the binary-`Thunk` change: the empty-argument form is inexpressible
in `Thunk(Box, Box)`, "not known yet" is `ValueTy::Var`, and `ValueTy::const_ty`
(measured: zero callers) was deleted with it. The detail below is the original
finding.

`infer.rs:10688` defines `is_unknown_thunk` as "the empty `Thunk([], [])` a bare
named definition reference carries", and uses it at two sites. Measured: that
form is NEVER CONSTRUCTED — `grep -rn 'Thunk(vec![], vec![])' rill-lang/src/` is
empty, and both fallbacks that could produce it (`infer.rs:1897`, `infer.rs:9835`)
are `(vec![], vec![])` tuple literals for a different purpose. A bare reference
actually types as a REAL arrow over unresolved variables: `double x = x * 2.0;
f = double` gives `f : Thunk([Var(14)], [Var(14)])`, and a constant gives plain
`Double`.

So "the type is not known yet" is already `ValueTy::Var` (GHC's `a` in
`a -> a`) and needs no sentinel. `Scala`'s `Nothing` is a BOTTOM type (Haskell's
`Void`), not an unknown marker, so it is not the right model either.
**Owner: the type checker. Reproduction: `grep -rn 'Thunk(vec![], vec![])' rill-lang/src/`
— no construction; delete the predicate with the binary-`Thunk` change.**

### `ValueTy::const_ty` is dead, and a constant must NOT be `Thunk[Void, a]`

`const_ty` (`ty.rs:151`) builds the nullary `Thunk([], [t])` and has ZERO callers
(measured: its only occurrence is its own definition).

The design question behind it is real but settles the other way. A constant IS
the degenerate arrow: `Void -> a` and `a` are isomorphic (`to x _ = x`;
`from f = f undefined`), so "gettable but inapplicable" describes it exactly.
Measured on GHC 9.10.3, BOTH `c :: Double` and `d :: Void -> Double` typecheck in
one module, yet `:t c` says `Double`. The reason is the direction of the
isomorphism: `from` needs `undefined :: Void` — a lie, since `Void` is
uninhabited. Choosing the right-hand side therefore COSTS FORCEABILITY: a
`Double` thunk can be forced, a `Void -> Double` function is forced only when
applied and can never be applied. rill matches GHC:
`c = 1.5` is `Value::Double(1.5)` with `is_callable == false`, and
`apply_callable` is unary, so a nullary callable is inexpressible at run time.
**Owner: the type checker. Action: delete `const_ty` with the binary-`Thunk`
change; do NOT encode constants as `Thunk[Void, a]`.**

### `ValueFunc::arity` is dead

`Ir::value_funcs` is `Vec::new()` at every one of the 12 construction sites in
`rill-lang/src` (`interp.rs` and `program.rs`) and has no `.push` anywhere in
`rill-lang/src`. `ValueFunc::arity`
therefore has no reader. **Owner: the IR value track. Remove with the `Thunk`
plan's Task 7.**

### `FragmentIr::output_value_regs` is a `Vec` read as an `Option`

Every reader takes `.first()` or `.is_empty()`
(`interp.rs:7202, 7209`). Construction sites pass either `vec![reg]` or a range
for an FFI arrow. The field encodes "the result register(s)", and the value
track is unary, so the FFI arrow is again the only multi-element source.
**Owner: the IR value track. Reproduction: `grep -rn output_value_regs
rill-lang/src/` — no reader indexes past 0.**

### A unit PATTERN does not parse (`f () = …`)

Measured: `f () = 1.0;` is `parse error … expected a parameter`, while
`f x = 1.0; f ()` compiles and passes `()`. GHC 9.10.3 accepts
`u :: () -> Int; u () = 7` and rejects `u 1` with `No instance for Num ()`. rill
therefore lacks the unit pattern, which is ordinary Haskell 2010 (§3.17: `()` is
a pattern). **Owner: the parser. Reproduction: `parses("f () = 1.0;")` — the
parameter position does not accept `()`.**

### `ValueTy::Void` was the unit type — CLOSED (renamed to `Unit`)

Renamed `ValueTy::Void` → `ValueTy::Unit` (23 sites). Measured on GHC 9.10.3,
`:kind ()` is `data Unit = ()` (inhabited) while `Void` is `data Void` (empty),
and the two are distinct types; rill has only the inhabited one, so the old name
was wrong. The EMPTY type still does not exist — see the next entry.

### `ValueTy::Void` is the unit type, not the empty type

`ValueTy::Void`'s doc says "The unit type `()`", and the registry seeds
`("()", ValueTy::Void)`. GHC separates them: `:kind ()` is `data Unit = ()`
(inhabited) and `Void` is `data Void` (empty); both `f :: () -> Int` and
`g :: Void -> Int` are legal in one module. rill has only the unit type, so the
variant is misnamed (`Void` → `Unit`), and the EMPTY type does not exist at all.
The empty type is not needed for the unary value track (`apply_callable` takes an
argument, so a nullary callable is inexpressible), but it IS what makes "a
constant as `Void -> a`" expressible, so the absence is a real gap.
**Owner: the type registry. Reproduction: `TypeEnv::with_builtins().vty_of_name("Void")`
is `None` while `ValueTy::Void` is documented as unit.**


## Every literal is constructed (2026-11-10) — CLOSED

Formerly row OD-64. `Double`/`Int` literals used to lower to ONE fused arena
constant, so "a value of type `Double`" and "a machine `f64`" were the same
object — the defect `Integer` had before it became `IS`/`IP`/`IN`.

**The measured design facts (GHC 9.10.3):**

- `data Integer = IS Int# | IP ByteArray# | IN ByteArray#` (three constructors);
- `data Int = I# Int#`, `data Double = D# Double#` (one each);
- `:t I#` is `Int# -> Int`, `:t D#` is `Double# -> Double`;
- `a :: Double; a = 1.5` → `D# 1.5##`; `b :: Int; b = 7` → `I# 7#`;
- **`I#` has NO runtime cost**: `h n = I# (unbox n)` compiles to a register
  move with no allocation (`movq`/`jmp` only), while a real `data Pair Int Int`
  emits `addq $24` + a heap check.

**Why the constructor is load-bearing, not cosmetic:** an unlifted type can hold
no class instance (`instance Num Int#` → "Expected a lifted type, but `Int#` is
an IntRep type") and no top-level binding (`g :: Int#; g = 42#` → "Top-level
bindings for unlifted types aren't allowed"). The constructor is the ONE thing
that gives a literal its LIFTED binding for `Num`/`Show`/`Ord`.

**What changed:** a fixed `Int`/`Double` literal lowers to
`ValueConstInt`/`ValueConstDouble` (the payload) followed by
`ValueConstructData` (the `I#`/`D#` constructor), whose handler COPIES the
payload — GHC's zero-cost lift, so the arena representation is unchanged and no
reader migration was needed. `1 :: Integer` keeps `ValueConstructSum(IS)`.

Measured IR, `main = (1 :: Int)` — before: `ValueConstInt → ValueConstructSum(IS)`
`→ ValueFromInteger(→Int)` (an `Integer` that merely LOOKED like an `Int`);
after: `ValueConstInt → ValueConstructData`.

**Rejected by measurement**, each with its reason:

- `Sum(0, [payload])` for `Int` — byte-identical to `IS 1#` (verified:
  `data R = A Int; A 1` and `1 :: Integer` both reach the arena as
  `Sum(tag=0, [Int(1)])`), so the `Integer` shape cannot carry `Int`;
- `Value::Newtype` — encodes `data` as `newtype`, which GHC rejects
  (`newtype N = N Int#` → "Newtype has non-* return kind `TYPE IntRep`");
- declaring `data Int = I# Int#` in `PRIMITIVES` — registers, but leaves the
  scalar row answering `vty_of_name("Int") = Some(Int)` via `type_entry`: TWO
  sources of truth for one name, the dual representation this row removed.

**Gate:** 30 failures, zero new against the 31-name baseline;
`gap_od64_double_is_a_constructor::a_double_literal_is_a_constructor_over_an_unboxed_payload`,
failing before, now passes. Pinned by `tests/literals_are_constructed.rs::
a_fixed_int_literal_is_built_by_i_hash_not_through_integer` and
`::a_fixed_double_literal_is_built_by_d_hash`.

## A recursive `case` over a constructor (2026-11-11) — CLOSED

Formerly row OD-112. `len xs = case xs of { [] -> 0; (y : ys) -> 1 + len ys }`
made `rill_lang::compile` abort with a Rust stack overflow. Measured on
`5ab0c52` as well, so it predated the list work.

**Root cause (traced, not guessed):** `reduce::is_self_recursive`'s `mentions`
walk listed only `Ref`, `Apply`, `Lambda` and `Let`, with `_ => false` for
everything else. A self-reference inside an `Expr::Match` arm was therefore
invisible: the definition was classified as NOT self-recursive, inlined by
β-reduction, and expanded into itself forever. The `if` spelling escaped only
because it exceeds `MAX_INLINE_NODES` and is never inlined — which is why the
defect looked `case`-specific rather than "the walk misses variants".

**Fix:** a single exhaustive `walk_subexprs` (no catch-all arm, so a new `Expr`
variant fails to compile until it is handled) plus a RECURSIVE `mentions`. The
first attempt visited only the root's direct children, which still saw only
`Match` — measured `DETECTS = false` — and the recursion in `mentions` is what
closed it.

**Verified:** `len [1.0,2.0,3.0]` → `3`, `len []` → `0`; the `if`/`tail` and
plain-recursion spellings still compile; gate 30 failures, zero new against the
31-name baseline. Pinned by
`tests/list_constructors.rs::a_recursive_case_over_a_list_constructor_compiles`
and `::a_recursive_case_over_a_list_runs`.

## The β-reduction contract and its test (2026-12-08) — CLOSED

`tests::curried_recursion::a_non_recursive_two_arg_definition_still_reduces`
asserted `ir.fragments.len() == 0` for `add2 g x = g + x; probe = add2 1.0 2.0`.
It measured 17. The intent was right and the NUMBER was stale: a program's
fragment table carries BASELINE bodies, so `probe = 1.0 + 2.0` alone already
compiles to 17 (measured — and `probe = 1.0` alone to 0). Counting to zero
therefore failed for a reason unrelated to `add2`, and read as "β-reduction
broke" when it had not.

**What the test asks now** is the property that isolates the reduction: the
definition leaves no TRACE. `add2 1.0 2.0` must compile to exactly the same
fragment table as the same expression with `add2` never written, `1.0 + 2.0` —
compared as the sorted multiset of fragment types, so an extra closure would
show up as an extra entry.

GHC 9.10.3 agrees with the intent on the same program: `-ddump-ds` gives
`main = print $fShowDouble (+ $fNumDouble (D# 1.0##) (D# 2.0##))` — the
definition is β-reduced away at desugaring, with no residual binding.

## Duplicate dictionary fragments (2026-12-08) — CLOSED

A dictionary slot reserves its fragment id before any body compiles, so a
sibling body can name it. The body was compiled into a FRESH id and adopted
into the reservation afterwards, so the fresh one stayed behind as an
unreachable clone. MEASURED on `probe = 1.0 + 2.0`: `Num@Double`'s seven slots
produced `interned=8..16` and adopted them into `0..6`, giving **17 fragments
of which five pairs were `PartialEq`-identical** (`0 == 8`, `1 == 10`,
`3 == 13`, `4 == 14`, `6 == 16`) and **thirteen were referenced by nothing**.

`lower_fragment_into` now takes the reservation and writes the body THERE.
Two facts had to follow it, each found by measurement (four regressions each
time): the normalized HEAD of a multi-parameter body is a nested fragment and
that path dropped the reservation (`instance Num T` with `a + b = T` left four
slots holding `ValueArrayHoleFault` — Bottom, zero registers — and every program
using them died with `value-track resource exhausted`); and the slot must ship
the id its body ACTUALLY landed on, because assuming the reservation produced a
slot pointing at an id the caller never saw (`fragment` = 8, `reserved` = 0).
Interning still holds — an equal body elsewhere is SHARED into the reservation
(one `Arc`, two indices; a slot's identity is its position) — so nothing is
stored twice. 17 fragments become 8.

Not a defect, and recorded so a later pass does not "fix" it: `Num` declares
seven methods and `plan` builds a descriptor with one slot per method, because a
dictionary is a vtable indexed by position (a method may call its siblings). The
ten unreachable fragments were the defect; the seven legitimate slots are the
representation.

> **Gate at `95f718e` (2026-12-08): 0 failing**, 56/56 binaries
> (`RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp
> --no-fail-fast --tests`, `grep -cE '^\s+Running '` == `grep -cE '^test result:'`).
> Closed since the previous note: `arrow::constraint_instance_resolves`,
> `curried_recursion::a_non_recursive_two_arg_definition_still_reduces`.

## Conformance pins written (2026-12-08)

Every open row without a test now HAS one: `src/tests/conformance_open.rs`, one
test per row, each stating the behaviour the Report requires (or that GHC
measures on the same source). The direction is deliberate — a failing pin is a
live defect, a passing pin means the row must be deleted, and nothing is
`#[ignore]`d because **any divergence from the standard is a defect**.

Two limits were applied while writing them, both supplied by the user and both
load-bearing:

* **A different FORMULATION with the same MEANING is not a defect.** `OD-70`'s
  row recorded that the diagnostic "names the wrong problem" while the verdict
  (`f 1` at a `String` parameter is refused) already matched GHC. The pin now
  asserts the VERDICT; the wording debt is not counted as a conformance defect.
* **GHC itself may not follow the standard exactly.** So the pin's authority is
  the Report where it speaks, and GHC only as a measurement of what the standard
  permits — and every GHC probe was re-run with the flags the two implementations
  agree on. That caught four of my own mistakes: `OD-118`, `OD-134`, `OD-138` and
  the scope pin (now closed) were initially pinned on programs GHC refused for reasons unrelated to
  the row (an unannotated ambiguity, an illegal instance head, and importing
  rill's `write`/`stdout` from the Prelude). Corrected against re-measured
  verdicts, and `OD-134`'s premise REVERSED: GHC rejects `instance C (Int, Int)`
  under `-XHaskell2010`, so rill refusing it is CONFORMANT and the row's claim
  that the head is legal was wrong.

**The pins below were RED when written, each a live defect confirmed by GHC
accepting the same source** (`-XHaskell2010`); every one has since been FIXED
and its row deleted (the tests stay as green guards):

```text
od115  length (Just 3.0)          GHC 1        rill cannot unify Maybe with []
od124  f :: C Int => Int          GHC reject   rill ACCEPTS  (reverse direction)
od137  g :: (->) Double Double    GHC accept   rill parse error
od159  import Prelude (head)      GHC accept   rill unknown identifier
od163  null                       GHC accept   rill unknown identifier
od164  concatMap                  GHC accept   rill unknown identifier
od170  toRational (1 % 2)         GHC accept   rill cannot resolve
od177  deriving Show              GHC accept   rill no instance
od182  e' (a prime)               GHC accept   rill lex error
```

Nine further pins are GREEN and are kept as guards, each annotated with the
aspect of its row that is STILL open — a green verdict does not close a row whose
defect is a different claim in the same row.

## GHC 9.10.3 baseline, measured on every row's own program (2026-12-08)

Every remaining row's reproduction was written to a `.hs` file and compiled with
`timeout 90 ghc -XHaskell2010 -fno-code`, and the SAME source was compiled by
rill. The comparison is therefore verdict-for-verdict on one text, not on two
prose descriptions.

| row | GHC 9.10.3 | rill | |
|---|---|---|---|
| OD-66 | `Too many parameters for class Convert` (needs `MultiParamTypeClasses`) | rejects (parse error) | **AGREE under H2010** — both refuse the multi-variable class; the row moved to DOCS-NON-STANDARD because the feature is an extension both offer under a flag |
| OD-123 | `Illegal qualified type` | parse error | agree (both reject) |
| OD-154 | `value_tys` internal `Var`s | `q1_user_ix_instances` now passes (7.5) | **internal claim only** |
| **OD-153** | **ok** | **lex error on `'`** | **DIVERGE** |
| **OD-163** | **ok** | **`unknown identifier log`** | **DIVERGE** |

**The surviving rows in the 2026-12-08 baseline agree except OD-163** (see the
2026-12-15 re-measure below); rows since proved stale were deleted. A row that AGREES on its reproduction is not thereby
proved closed — several of those probes are weaker than the row's own
reproduction, and the table below says which. The divergence list is the part
that is proved: on these nine texts GHC accepts and rill rejects, or the reverse.

The eight DIVERGING, and what each proves — plus one CORRECTION:

* `OD-115` — `length (Just 1.0)`: GHC accepts through `Foldable`, rill refuses.
  A real §9.1 gap, and the reproduction is the row's own claim.
* `OD-119` — `fst (1.0, 2.0)`: GHC accepts, rill has no `fst`/`snd`/tuple
  selectors (`unknown identifier first`). The row is about `Tuple2` carrying
  record selectors; the measured consequence is that the STANDARD projection is
  missing. Both halves are real.
* A METHOD NOTE, not a divergence: `f !x = 1.0` was once listed here as "GHC
  rejects, rill accepts". That was a FLAG mistake — `-XHaskell2010` alone
  refuses the bang, `-XBangPatterns` accepts it and prints `1.0`, and GHC's
  DEFAULT language (GHC2021) enables it. `!` is an extension BOTH have, so the
  row was not a conformance row at all, and it was then found to be stale as
  well (`bang_patterns` 11/11 pass, including the forcing case) and deleted.
  Lesson for this table: a divergence must be measured with the flags the two
  implementations actually agree on.
* `OD-153` — the probe used `even'`/`odd'` and rill's LEXER refuses a prime in an
  identifier (`a character literal holds exactly one character`). That is a
  separate, newly measured defect: Haskell 2010 §2.4 allows `'` in a variable
  identifier. The row's own reproduction (`even`/`odd`) is untested by this
  probe.
* `OD-163` — `log`: GHC accepts, rill `unknown identifier`.

NOTE on probes weaker than their row: two former rows (the ones about a
narrowed import's surface and about `foreign-catalog` naming, both now DELETED)
were compiled at a shape that could not expose their defect, so their "agree"
verdict said nothing — and each was later re-checked against its OWN
reproduction and found stale. The lesson is recorded rather than the ids: a
weak probe proves nothing, in either direction. The rest of that list has since been
re-checked against each row's OWN reproduction and found STALE, so those rows
are gone (see the second revision note below) and the weak probe no longer
matters for them.

## Third revision: verbatim re-probe of every survivor (2026-12-08)

The previous pass could still be wrong in one way: my probe might not BE the
row's program. That is exactly what happened to `OD-81` — I ran a `print` shape
where the row's reproduction used `write`, and then declared the row alive. It
was dead: `data Pair = MyPair Double` with a `do` block now compiles and runs
(`ok out="x"`), as do all four controls. DELETED.

This pass re-ran every survivor with the row's text taken LITERALLY, and each
claim checked against GHC 9.10.3:

**CONFIRMED (26 rows, each by its own program):**

    OD-182  lex error: a character literal holds exactly one character
    OD-118  `pSize (0.0, 2.0)`       -> Ambiguous type variable `a`
    OD-115  `length (Just 3.0)`      -> cannot unify Maybe a with [a]; control `length [1.0,2.0]` = 2
    OD-119  `first (1.0, 2.0)`       -> unknown identifier (and GHC has no `first` either)
    OD-123  three `=>`-in-a-signature spellings -> parse errors, as the row says
    OD-131  `h :: Num b => b` -> "1"; `Fractional b` -> "1.0"; `Integral b` -> "1"
            (GHC accepts all three; this matches the row's `@Integer`/`@Double`/@Integer)
    OD-134  `instance C (Int, Int)` -> illegal instance declaration
    OD-138  `class Size0 a where {...}` -> ACCEPTED (see below)
    OD-139  `instance C String`      -> illegal instance declaration
    OD-163  `null` -> unknown identifier; `map` -> ok (the row's own control)
    OD-154  a user `Ix`/`Ord` pairing -> no instance for `Ord Idx`
    OD-158  `import Prelude (head); head [1.0,2.0]` -> cannot unify [a] -> [a] with [a]
            AND `import Prelude (cons); cons 1.0 []` -> unknown identifier `[]`
            (both halves of the row confirmed)
    OD-120  a coordinated-change PLAN, not a defect to reproduce (kept as such)
    OD-136  the §4.3.2 head rules; its own text carries the GHC matrix
    OD-144  a DictGap visibility row, pinned by its test
    OD-47   `probe 1` for `probe x = x + 1.5` accepts where GHC rejects
    OD-63/OD-70  a literal argument reports `Num [Char]` instead of naming the argument
    OD-22   an instance head with a CONCRETE argument -> illegal head
    OD-101  `x + 0.5` at `Int` -> Fractional

**CORRECTED TWICE, and the second correction matters more:**

* `OD-158`'s SECOND half (`data Maybe = MyM Double`) now WORKS — I measured
  `p` alone and it compiles; GHC accepts the same. The row's first half is
  still confirmed above, so the row survives on that half only.
* `OD-138` still COMPILES (`class Size0 a where { size0 :: a -> Int }` parses
  with no trailing `;`). The row's reproduction is the one I changed to make it
  pass, so it is ambiguous: the row claims a `parse error: expected Eq, found
  KwWhere` that I cannot reproduce. It is kept OPEN pending a probe of the
  keyword spelling itself, not deleted on a negative result.

**A METHOD NOTE, because this is now the third time a probe lied:**

    Pair   is rill's spelling of `Tuple2`, which has NO record constructor,
           so `Pair { first = … }` is a PARSE error that proves nothing.
    `:`    is the FIELD DECLARATION separator in a row's prose (`x: Double`);
           rill's real syntax is `::`.
    `print` is not GHC-only: rill's programs write with `write … stdout`, and a
           probe that uses the wrong sink tests the sink instead of the row.

Every probe above was re-run after fixing all three.

## Second revision: every surviving row re-measured (2026-12-08)

The previous note re-checked only rows that cited no test, which left the
opposite hole open: a row can name a pin that PASSES. Found that way: `OD-142`
claimed `bang_patterns.rs::bang_lambda_param_forces_argument` "expects the marker
to FORCE a thunk and observes the unforced value" — the test passes and does
force (`bang_patterns` 11/11, no ignores). Thirteen rows were deleted then.

This pass ran EVERY surviving row's own reproduction. Result, by verdict:

**STALE — deleted (13):**

    OD-23, OD-30, OD-38, OD-39, OD-48, OD-61, OD-73, OD-85,   (first pass)
    OD-141, OD-142, OD-152, OD-153, OD-162                     (this pass)

**CONFIRMED — the defect reproduces, row kept (23):**

    OD-182  a prime in an identifier is a LEX ERROR          (`even'`)
    OD-22   an instance head with a CONCRETE argument        (`Fun2 (Tuple2 Int)`)
    OD-63   `f :: String -> String; f 1`                      (wrong diagnostic)
    OD-70   `f :: String -> Bool; f 1`                        (wrong diagnostic)
    (OD-66 moved to DOCS-NON-STANDARD: H2010 rejects it in BOTH, so it is not a
     conformance row — see the note below the list)
    OD-101  `x + 0.5` at an `Int` element                     (`Fractional`)
    OD-110  a brace literal in two positions                  (one of two accepted)
    OD-115  `length (Just 3.0)`                               (`cannot unify Maybe a`)
    OD-118  a class var INSIDE a concrete constructor arg     (`Ambiguous`)
    OD-119  `first (1.0, 2.0)`                                (`unknown identifier`)
    OD-123  a nested `=>` in a signature                      (parse error)
    OD-134  a tuple in an instance head                       (illegal head)
    OD-136  an instance head that is not `T a1..an`           (rejected)
    OD-138  `class` as the declaration form                   (WORKS — see below)
    OD-139  `instance C String`                               (illegal head)
    OD-163  `null` is an unknown identifier                   (and `map` works)
    OD-154  a user `Ix`/`Ord` pairing                         (`no instance Ord Idx`)
    OD-47   `probe 1` for `probe x = x + 1.5`                 (accepts; GHC rejects)

**TWO CORRECTIONS to earlier notes:**
* `OD-110` — the row claims two positions are "ACCEPTED where GHC rejects".
  Measured now: `R { x = { y = 1.0 } }` is a PARSE ERROR in rill (`a brace
  literal needs a constructor`), so that half is CLOSED. The LIST-ELEMENT form
  `[ S { y = 8.0 } ]` is ACCEPTED, and GHC accepts it too once `Show S` exists —
  so the second half is not a divergence either. The row survives only on its
  FFI field-value licence, which the pin test still states.

A METHOD LESSON, recorded so the next pass does not repeat it: my first probes of
`OD-22`/`OD-118`/`OD-110` were themselves WRONG — `Pair` was used as if it were
a declared type (it is rill's spelling of `Tuple2`, which has no record
constructor), and record fields were written with `:` instead of `::`. Re-run
with `Tuple2`/`(,)` and `::`, both rows confirm. A probe that fails to PARSE
proves nothing about the row.

## Register revision by measurement (2026-12-08)

The header of this file requires that every currently-failing test be named in
some row, and the reverse audit is the same rule: a row whose defect no longer
reproduces is not a row. Measured: of 108 rows, **61 named no test at all**.
Each of those was RUN against the compiler with its own reproduction, and
**eighteen no longer reproduce** — they were deleted:

`OD-10 OD-11 OD-20 OD-21 OD-27 OD-28 OD-84 OD-102 OD-103 OD-106 OD-116
OD-122 OD-125 OD-126 OD-127 OD-149 OD-156 OD-169`

Every deletion is backed by a VALUE, not by "it compiles" — the program was
executed and its stdout compared with the Report's answer:

```text
OD-149  show (show [True])                 -> "[True]"        (row said: fold fault)
OD-156a g 0 + 2.5 :: Double                -> 3.5             (Num method under an expectation)
OD-10   local fn calls a param sibling     -> 3.0
OD-11   guard in a let-bound function      -> 3
OD-20   "ab" == "ab"                       -> 1.0
OD-21   arrayBounds (arrayFromBuffer …)    -> (0,255)         (row only awaited `Float`)
OD-27   show (fromInteger 5)               -> 5
OD-28   ((+) (1::Integer)) 2               -> 3
OD-84   (+) 1.0 2.0 through a dict slot    -> 3.0
OD-102  ((add 1.0) 2.0) :: Double          -> 3.0             (monomorphic, as the row wanted)
OD-103  (f 1.0) :: Double                  -> 2.0
OD-106  show [1.0, 2.0]                    -> [1.0,2.0]
OD-116  show (1.0, 2.0, 3.0)               -> (1.0,2.0,3.0)   (arity 3 works)
OD-122  user ctor vs a Prelude lambda param-> 2.0
OD-125  case x of { !y -> 1.0 }            -> 1.0
OD-126  let { !x = 1.0 } in x              -> 1.0
OD-127  !y = 1.0; show y                   -> 1.0
OD-169  show (quot 7 2)                    -> 3               (defaulting into a superclass)
```

STILL REPRODUCING and kept, each by its own run: `OD-70` (a literal argument
reports `no instance of Num for [Char]` where it must report the argument),
`OD-114`, `OD-115`, `OD-123` (a nested `=>` in an argument type is a parse
error), `OD-138`, `OD-139`, `OD-140`, `OD-158`, `OD-163` (`log`, `floor`,
`ceiling` are unknown identifiers), `OD-129`.

**A BROKEN CITATION FOUND AND CORRECTED:** `OD-146` claimed to be pinned by
`tests/stack_depths.rs::{…}` — neither that file nor those functions exist in
the tree. The row now records that it has NO pin, instead of claiming one.

NOT YET REACHABLE by a program, so neither confirmed nor removed: `OD-2`,
`OD-3`, `OD-4`, `OD-5`, `OD-7`, `OD-8`, `OD-67`, `OD-77`, `OD-87`, `OD-93`,
`OD-117`, `OD-118`, `OD-119`, `OD-120`, `OD-134`, `OD-140`, `OD-146`, `OD-155`,
`OD-171`, and `MC-…`. These are the rows that most
need a pin written — a defect with no reproduction cannot be closed by
measurement either.

## Open rows re-measured (2026-12-15)

Every remaining open row was re-run with its own reproduction on the current
tree (GHC 9.10.3 `-XHaskell2010` where a GHC comparison applies) and the
following rows are STALE — each reproduction now behaves as the Report/GHC
requires, so the row was deleted:

    OD-182  prime in identifiers now compiles and runs (lexer accepts apostrophe)
    OD-144  constrained-instance probe builds as a dictionary, not a gap;
            the row's named test does not exist; the current dictionary test passes
    OD-22   concrete-argument instance heads are refused per §4.3.2 (the row had
            already withdrawn its H2010 premise and pointed at OD-91)
    OD-47   the test now asserts the pinned form and rejects the ambiguous one
    OD-63/70 literal arguments are refused (f 1 at String / g 1.5 at Int); pins pass
    OD-101  map (x -> x + 0.5) ([1,2,3] :: [Int]) is refused (Fractional Int)
    OD-110  constructorless brace literals are rejected in field/list positions
    OD-115  length (Just 3.0) answers 1; Data.Foldable is present; pin passes
    OD-118  annotated pSize (0.0 :: Double, 2.0 :: Double) answers 1; unannotated
            is ambiguous as GHC measures; pin passes
    OD-119  Tuple2 is positional (fst works, record spelling is refused)
    OD-120  positional tuple family and fst/snd are in place
    OD-131  Num default gives 1, Fractional gives 1.0; the dead Double fallback is deleted
    OD-134  instance C (Int, Int) is refused by the §4.3.2 head rule with the
            same verdict as GHC -XHaskell2010; pin passes
    OD-136  §4.3.2 head rules enforced (concrete argument, repeated variable,
            synonym, kind disagreement); matrix verified
    OD-139  instance C String is refused as a type synonym; Char/String exist; pin passes
    OD-158  import Prelude (head) with list syntax compiles; []/:/() are built-in
    OD-183  ArgUnify::BufferConstant/literal_fills_buffer are gone; tests use bufferFromDouble

Remaining open rows in this register: **OD-123** (nested `=>` diagnostic wording;
the verdict matches GHC), **OD-154** (its cited test and program repro now pass —
and answer 7.5 — but the raw `Data.Array.value_tys` record still carries entries
with unresolved `Var`s, so only that internal record claim is kept), and
**OD-163** (41 §9 Prelude names still absent — updated from 50 after foldr,
foldr1, null, elem, sum, product, maximum, minimum, error now resolve).

## Stale tests deleted (2026-12-15)

The remaining 26 `--lib` ignores (plus the one integration ignore) were measured
under `--ignored` and disposed of:

* **2 now PASSED** and their stale `#[ignore]`s were removed:
  `types::infer::tests::a_reserved_primitive_is_not_reachable_from_a_program`
  (OD-159 module scoping) and `tests::lazy_mode::
  a_divergent_body_never_answers_a_value` (the register-file bound).
* **23 asserted an API that no longer exists** and were deleted: the 22
  `Num`/`Fractional`-for-a-buffer tests (buffer arithmetic was deliberately
  removed per OD-148/OD-183), `numeric_kernels::
  compare_distinguishes_two_distinct_buffers` (its stated defect — no
  `(Buffer, Buffer)` compare arm — was stale; the program failed only for
  unrelated missing-import/Num-literal reasons), and `lower::tests::
  non_folding_caf_in_builtin_param_is_error` (its program used `param 1.0`,
  which is not the API).
* **1 conformance defect remains ignored**: `literal_polymorphism::
  stage_3_does_not_fire_inside_a_signature_constrained_body` (`f :: Num a => a;
  f = 1 + 2` → `cannot resolve method `+` of `Num`: the argument type is not
  concrete`) in the integration suite, not part of the `--lib` gate.

MEASURED after the deletion: `--lib` gate
**1429 passed, 0 failed, 0 ignored**.

> **Gate after OD-136: 1696/53** (`cargo test -r -p rill-lang --features dsp --no-fail-fast`,
> 158 test binaries). 1 closed (`the_prelude_loads_with_every_head_kind_checked`), 29 opened —
> the 29 are OD-136's work queue. The comparison that matters is the SET of names
> (`comm -13` against the previous list), never the count.
>
probe = cons 1.0 [];` → `unknown identifier `[]``; `import Prelude (head)
probe = head [1.0];` → `cannot unify value type [a] -> [a] with [a]` (the constructor is missing, so `[1.0]` does not become a list). Control: the same programs with NO selective import compile, and GHC accepts the selective-import form. | open — owner: rill-lang (parser + registry). The fix is to make `[]`, `:` and `()` built-in syntax that never depends on scope, which is a compiler-wide change (desugar, inference, lowering all currently NAME them). **Deliberately deferred** by the user: unrelated to the current defect set, and touching the whole compiler. |

data Box m a = Box (a -> m a)
probe = case (Box (\x -> return x)) of { Box k -> case k 3.0 of { Just v -> v; Nothing -> 0.0 } }
```

```text
Box (\x -> do { y <- Just x; return y })   rill: dict_selections = Monad@Maybe, Monad@Maybe   RUNS
Box (\x -> return x)                      rill: dict_selections = []                        ERR  no instance of `Monad` for `Integer`
```

```text
x = 42                rill: x : Integer    GHC: x :: Integer        AGREE (legitimate: Num present)
x = 42, used at Double rill: x : Double     GHC: x :: Double         AGREE
x = Box (\y -> return y), unused
                      rill: x : Box Var Var  GHC: Ambiguous type variable `m0`   DISAGREE
```

So the owner's refinement is exactly right at the mechanism level: a literal does NOT need defaulting by default — the `Integer` there is the CHOICE OF REPRESENTATION (`IS 42#` vs `fromInteger (IS 42#)`), which is legal only because `Num` is in the constraint set and the variable is ambiguous. `Monad` has no numeric class, so §4.3.4 forbids a default entirely. rill's inference gets that right and TYPES THE BINDING AS POLYMORPHIC (`Box Var Var`) where GHC demands a context; then LOWERING, reaching `return` with no expectation, invents `Integer` — a type `Monad` has no instance for — and reports "no instance of `Monad` for `Integer`" instead of GHC's ambiguity. THE TWO FIXES THIS NAMES: (a) inference must not generalise a binding whose `m` is ambiguous in the §4.3.4 sense with a non-numeric class set — it should report ambiguity where GHC does; (b) `lower.rs:4493` must never fall back to `Integer` for a method call: a result-directed method with no expectation and no recorded selection is an ERROR, not a numeric default. Both are local, and neither is the dictionary machinery. **WHAT GHC ACTUALLY DOES WITH DEFAULTS, MEASURED (2026-12-08, 60 s timeouts, all `rc=0`).** The proposal under discussion was to replace rill's "standard class" gate with GHC's model of per-class default lists. The measurements say GHC does NOT have per-class lists, and that its gate is narrower than rill's:

```text
default (Int);  x = 1 + 2                        -> x :: Int        (a user list OVERRIDES Integer)
{-# ExtendedDefaultRules #-}; user class C, instance C ()   -> still Ambiguous unless Num is present
default ((), Double); class Only a; instance Only (); x = only -> STILL Ambiguous
{-# ExtendedDefaultRules #-}; x = 1 + 2         -> Integer, warning names (Show a0) AND (Num a0)
```

So: (1) the default DECLARATION replaces the LIST, not a per-class binding; (2) a variable is defaulted only when a NUMERIC class is among its constraints — `Only a` alone, even with `()` in the explicit list, stays ambiguous; (3) `ExtendedDefaultRules` makes a USER class defaultable (`instance C ()` gives `x :: ()`) only in the form where the class is applied to a variable that ALSO carries a numeric constraint or is otherwise unconstrained — measured, `class Only a { only :: a }` remains ambiguous under it. rill's `default_residuals` therefore implements the same RULE as GHC (numeric class required, all classes standard), and it is NOT too wide there; what rill lacks is the `default (…)` DECLARATION itself — no parser, no AST node, measured: `grep -rn 'Decl::Default|DefaultDecl'` finds nothing and neither `parser.rs` nor `lexer.rs` knows the keyword. THE ONLY PIECE OF THE PROPOSAL THAT SURVIVES IS DESCENDING TO LOWERING AS A LAST RESORT: `lower.rs:4493` may substitute a type ONLY when it can choose one from the same constraint set inference sees (the program's `default` list if there is one, else `(Integer, Double)`, and only when a numeric class is present) — never unconditionally. That makes the two implementations ONE mechanism applied at two stages, and it keeps GHC's guarantee: `Monad` (no numeric class) is an ERROR, `Num`/`Show` is `Integer`. **DEFAULTING IS NOT SEPARATE FROM UNIFICATION — AND RILL AGREES WITH GHC ON EVERY CASE MEASURED (2026-12-08).** The owner's model: with `a:Num` and `b:Double`, `(+) a b` does not default `a` first — `(+)` demands ONE type, so `a` unifies with `b`, and `a := Double` FOLLOWS from unification; the default list is only the LAST resort when unification leaves a variable. Measured on GHC 9.10.3 (60 s timeouts, `rc=0`), and the same three cases on rill, which agrees on all of them:

```text
f a b = a + b;  x = f 1 (2.0 :: Double)   GHC: x :: Double    rill: Double    (UNIFICATION, no default)
x = 1 + 1                                 GHC: x :: Integer   rill: Integer   (Num, first candidate)
x = 1.5 + 1                               GHC: x :: Double    rill: Double    (Fractional excludes Integer)
default (Double, Integer); x = 1 + 1      GHC: x :: Double    -- the LIST ORDER decides
default (Int, Integer);    x = 1          GHC: x :: Int       -- the list applies to any Num
x = 1; y = x + 1                          GHC: both Integer   rill: BOTH #7    (one variable for the group)
```

So the "interesting case" the owner named — a WIDER constraint set (`Num` + `Fractional`) — is exactly what makes the answer `Double` rather than `Integer`: `Integer` is not `Fractional`, so the FIRST candidate is excluded by INSTANCE LOOKUP, not by a second rule. rill implements this correctly already (`default_residuals` tries each candidate against ALL the variable's constraints). What is missing is only the DECLARATION that replaces the list (`default (…)`, unparsed, measured earlier) — and the ordering guarantee that comes with it, which rill cannot currently express because its list is the hard-coded `["Integer", "Double"]` at `infer.rs:8064`. The lowering-side fallback therefore must NOT invent `Integer`: it must run the SAME candidate search against the constraints inference recorded, and report ambiguity only when no candidate satisfies them all — which is precisely the owner's "last line of choosing a concrete type from the constraints". **UNIFICATION AND DEFAULTING ARE TWO ACTS, AND AN INSTANCE CHECK SITS BETWEEN THEM (2026-12-08, measured on both).** The owner asked whether unification can simply produce a concrete type when `a` is unknown, or whether the existence of `Num Double` is what is being checked. Answer: BOTH, in a fixed order, and neither is the other. GHC 9.10.3 (60 s timeouts):

```text
f a b = a + b;  x = f 1 (True :: Bool)    -> No instance for `Num Bool`   (unification SUCCEEDED: a := Bool; the INSTANCE check failed)
f a b = a + b;  x = f (1 :: Int8) 2       -> x :: Int8                    (Int8 is in NO default list, yet no default was needed)
f a b = a + b;  x = f 1 (2.0 :: Double)   -> runs, prints 3.0             (a := Double by unification, then Num Double holds)
```

So the order is: (1) UNIFICATION binds what it can — `a := Bool`, `a := Int8`, `a := Double` are all bindings, not defaults; (2) an INSTANCE check confirms the variable's class constraints hold at that type, and `Num Bool` fails there, not at unification; (3) DEFAULTING runs ONLY if the variable is STILL free afterwards, and it picks the first candidate from the list that satisfies all its constraints — that is the only place `Integer` can come from. rill reproduces all three measured rows: `f 1 (True :: Bool)` reports ``no instance of `Num` for `Bool` ``, `f (1 :: Int) (2 :: Int)` gives `Int`, and `f (1 :: Int) 2` gives `Int` — the third showing that the second literal is UNIFIED into `Int` rather than defaulted to `Integer`. Consequence for the lowering fallback: it must distinguish "the variable is free" (default may apply) from "the variable is bound to a type whose instance is missing" (an error GHC reports as `No instance`), and the current `lower.rs:4493` conflates them by answering `Integer` in both cases. **CONFIRMED AS A RULE, AND RILL FOLLOWS IT: a default fires ONLY on a variable left open by unification, and a unification failure ends inference with an error (2026-12-08).** The owner's formulation, measured at both ends on GHC 9.10.3 and on rill:

```text
g :: Int -> Int;  y = g (2.0 :: Double)     GHC: Couldn't match `Int` with `Double`   rill: error "argument 1 of `g`"
class W a; instance W Int; y = w            GHC: Ambiguous type variable `a0`         rill: "Ambiguous type variable"
```

The second row is the sharper one: there is EXACTLY ONE instance (`W Int`) and GHC still refuses — so a default is not "pick the only possible type"; it is strictly "pick the first candidate from the DEFAULT LIST that satisfies all the variable's constraints", and a user class is not in that list. The order is therefore fixed and rill implements it correctly in inference: unification first (its failure is an error and stops everything), then the instance check for whatever got bound, then defaulting for what is still free. The ONE place that breaks this rule is `lower.rs:4493`, which answers `Integer` for a method call whose expectation is absent — i.e. it applies a NUMERIC default to a variable that (a) is not known to be free, and (b) carries `Monad`, which no numeric candidate satisfies. THE FIX IS NOW FULLY SPECIFIED: at that site, if the recorded constraints admit a default candidate (numeric class present, all classes in the list's scope) pick it, otherwise report the same ambiguity inference would have reported — never `Integer` unconditionally. That makes lowering a consumer of inference's rule instead of a second, weaker implementation of it. **THE INTERSECTION PROPOSAL IS RIGHT ABOUT THE CANDIDATES AND WRONG ABOUT THE GATE (2026-12-08, six measurements on GHC 9.10.3).** The proposal was to drop the fixed list and derive candidates as the INTERSECTION of each class's candidate set. Measured:

```text
Integral                                -> Integer
Integral + Fractional (empty intersection) -> Ambiguous
RealFloat                               -> Double    (Integer rejected by the class)
Num + Ord                               -> Integer
class Num a => MyC a;  instance MyC Integer; instance MyC Double;  y = m 1  -> Ambiguous
same, with {-# ExtendedDefaultRules #-}                                        -> Integer
```

The first four support the proposal: the class set FILTERS the list (`RealFloat` excludes `Integer`, an empty intersection refuses). The FIFTH REFUTES the "intersection of instances" reading: `MyC` has a `Num` superclass and instances for BOTH candidates, so an instance-derived intersection would be `{Integer, Double}` and would pick `Integer` — GHC refuses instead, and only `ExtendedDefaultRules` makes it default (warning names `(MyC a0)`). So GHC's gate is MEMBERSHIP OF THE CLASS SET, not instance availability; what the class set contributes is the FILTER, not the admission. rill already implements exactly this split and matches all six rows where it is reachable — `Fractional` gives `Double`, `Integral` gives `Integer`, `Integral + Fractional` is Ambiguous (measured on rill, same three results). CONCLUSION: the proposal should be adopted as the IMPLEMENTATION SHAPE of the candidate filter (`default_residuals` should intersect per-class candidate sets rather than test a hard-coded `["Integer", "Double"]` against all constraints — the two agree today on the standard classes and the intersection is the honest form), while KEEPING the admission gate (all classes must be standard, at least one numeric). It does NOT license defaulting a user class, which is the fifth row's lesson. Tree clean, gate 2/0 regressions/56-56.| open — owner: rill-lang (types/infer.rs `inline_instance_body`, and lowering's slot path). The fix is to compile the body ONCE against the abstract class variable and select that body at the call site, not to gather more constraints at the inline point. `tests::arrow::constraint_instance_resolves`. |
