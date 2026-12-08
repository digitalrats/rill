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
| OD-184 | **`non-exhaustive match` is a COMPILE ERROR, but the Report defines a non-matching alternative as `⊥` — a defined dynamic result, not an ill-formed program.** `f x = case x of { Just v -> v }` is refused by rill and ACCEPTED by GHC 9.10.3 under `-XHaskell2010`; GHC mentions it only under `-Wall` (`-Wincomplete-patterns`, a WARNING). The same refusal hits ordinary shapes with no partiality in sight: `f (Just v) = v`, `f xs = case xs of { (y:ys) -> y }`, `f b = case b of { True -> 1.0 }`. The check is UNCONDITIONAL — `check_exhaustive_scalar` / `check_exhaustive_sum` (`infer.rs`) take no `Mode` and are called for every match, so the restriction is the language's, not a mode's. It was a DESIGN CHOICE, recorded in `2026-09-28-rill-lang-branching-pattern-matching-design.md` §4.3 ("Under the strict totality rule a constructor covered only by a *guarded* arm is **non-exhaustive**: … is a **compile error**"), and that choice is defensible for `Realtime` — a real-time thread must not reach ⊥ — but it is not what Haskell 2010 says, and it is currently applied in BOTH modes. | **The Report's text, quoted (§3.13 and §3.3):** "If no alternative succeeds, then the result is **⊥**." / "if the pattern fails to match, then the result is ⊥." §3.17.2 gives matching three outcomes — FAIL, succeed, or DIVERGE — and Chapter 3 never says "exhaustive" (0 occurrences of "must be exhaustive", 0 of "non-exhaustive"); every "compile-time error" in the chapter is about record fields, not patterns. Measured 2026-12-08: `f :: Maybe Int -> Int; f x = case x of { Just v -> v }` → `ghc -XHaskell2010 -fno-code` rc=0; with `-Wall` the same file gives `Pattern match(es) are non-exhaustive … Patterns of type 'Maybe Int' not matched: Nothing`. rill: `non-exhaustive match: missing constructor(s) Nothing` for that form, and the same class of error for the list/Bool/equation spellings. | open — owner: rill-lang (inference, totality check). Proposal: make totality a MODE property — `Realtime` keeps the compile error (a ⊥ in an RT thread is not representable), `Complete` accepts the program and lets the missing alternative be ⊥ as the Report defines. Any read-only "warn" middle ground would need a diagnostic channel rill does not have yet. |
| OD-183 | **A class variable of kind `* -> *` (`m a`) is NOT unified with a constructor type when the value is DESTRUCTURED by a `case`, so the program is refused where GHC accepts it.** `data Box m a = Box (a -> m a); probe = case (Box (\x -> return x)) of { Box k -> case k 3.0 of { Just v -> v } }` → rill reports `` Ambiguous type variable: `Monad`'s variable is constrained by `unknown` ``, and GHC 9.10.3 infers `probe :: Double`. **NOT a dictionary defect and NOT the `Integer` default** (both were fixed: `098b801`, `aba5a5c`); the plan already holds the right pair where it exists. It is a TYPE-LEVEL unification that does not happen: the pattern `Just v` has type `Maybe a0`, the scrutinee `k 3.0` has type `m a`, and unifying them binds `m := Maybe`. rill leaves `m` free, so `return` has no instance to name. **The two mechanisms are distinct, and only one of them works today — measured, so a later pass does not conflate them:** a `do` block binds `m` through the SIGNATURE of `(>>=) :: Monad m => m a -> (a -> m b) -> m b` applied to `Just x` (Core: `>>= $fMonadMaybe (Just x) (\y -> return $fMonadMaybe y)`), and rill passes that form — `case (Box (\x -> do { y <- Just x; return y })) of { Box k -> 1.0 }` RUNS with no outer `case`. Destructuring by a CONSTRUCTOR PATTERN is the other mechanism, and it is the one that fails. | GHC 9.10.3 (`module Lib where`, no `main`, no `print` — measured 90 s timeout, `-fno-code`), `probe = case (Box (\x -> return x)) of { Box k -> case k 3.0 of { … } }`: `{ Nothing -> …; Just v -> v }` → `probe :: Double`; `{ Just v -> v }` ALONE → `probe :: Double` (and rill refuses THAT spelling for a different reason — `non-exhaustive match`, which is its own rule — so the row's reproduction uses the TWO-ARM form, which is exhaustive on both sides — measured, `case k 3.0 of { Just v -> v; _ -> 0.0 }` is refused identically, and the CONTROL with a CONCRETE `m` (`Box (\x -> Just x)`, same two arms) COMPILES, which isolates the defect to binding the head `m` rather than to the match or to OD-184); `{ Nothing -> …; j -> 1.0 }` → `probe :: Double`; `{ z -> 1.0 }` → `Ambiguous type variable 'm0'`; `{ _ -> 1.0 }` → `Ambiguous`; no destructuring at all (`Box (\x -> x)` then `k 3.0`) → `Ambiguous`. Core of the accepted form: `probe = let { k = \x -> return $fMonadMaybe x } in case k (D# 3.0##) of { __DEFAULT -> …; Just v -> v }`. So the binding comes from the CONSTRUCTOR in the pattern, not from `print`, not from `main`, and not from defaulting — a wildcard and a variable pattern bind nothing. | open — owner: rill-lang (inference): unify a `TyConApp(var, args)` scrutinee with a constructor pattern's type, binding the head. Repro is 2 lines and needs no class, no instance and no `Main`. |
| OD-182 | **A prime in an identifier is a LEX ERROR, so `even'`/`odd'` — the ordinary Haskell spelling — cannot be written at all.** Haskell 2010 §2.4 makes `'` part of a `varid`/`conid`, and every Haskell program that names a variant this way relies on it. rill reports `a character literal holds exactly one character`, i.e. the lexer decides `'` opens a character literal wherever it sees it. | `even' :: Int -> Bool; even' 0 = True; even' n = odd' (n - 1)` → `lex error: a character literal holds exactly one character`; GHC 9.10.3 compiles the same source (`-XHaskell2010`, measured 2026-12-08). | open — owner: rill-lang (lexer). Found while measuring OD-153 against GHC. |
| OD-144 | **A constraint-parameterised instance produces no `DictGap`, so the reason it cannot be built is invisible.** `instance ... => ProbeArrow (K m)` needs a dictionary that is a FUNCTION of another dictionary (design §3.10); when the plan cannot build it, the pair must appear in `Ir::dict_gaps` with the reason. Measured: the gap list is EMPTY, so a caller cannot tell "no instance" from "unbuildable instance". | `tests/dictionaries.rs::a_constrained_instance_is_reported_as_a_gap_not_a_broken_dictionary` → `the \`ProbeArrow (K m)\` gap must be visible: []`. | open |
| OD-154 | **`value_tys` of a LIBRARY module keeps type variables that only the CALLER can solve.** `Data.Array`'s body `listArray b es = arrayFromListChecked b (rangeSize b) es` is typed once, in its own module, while `i` is a variable (`Var(304)`). `refresh_value_tys` re-resolves the record when a GROUP closes — and `Data.Array`'s group closes BEFORE any program uses it — so that variable is frozen in the record permanently. Lowering then reads `value_ty_at(5872)` as the answer for a SPECIALISED call and gets `Tuple2 Var(304) Var(304)` where the call site had solved `i := Idx`. This is NOT "the body is legitimately polymorphic": GHC keeps the body polymorphic in its SIGNATURE and passes a DICTIONARY value `$fIxIdx` to the call, whereas rill leaves the TYPE unresolved inside a record that a later phase consumes. General to `value_tys`, not to `Ix`: any library body whose type mentions a variable its caller fixes is affected; `Ix` is only where it was caught. | `tests/array_immutable.rs::q1_user_ix_instances_drive_both_reads_and_construction`. Repro of the record itself: infer `import Data.Array; data Idx = Idx Double Double; instance Ix Idx where { range b = [fst b]; index b i = 0; inRange b i = true; rangeSize b = 1; }; x = (listArray (Idx 0 0, Idx 0 0) [7.5]) ! (Idx 0 0)` and read `env.modules[6].value_tys[(5872,5873)]` → `Con(#12,[Var(304),Var(304)])`, while GHC 9.10.3 compiles the same program and answers `7.5`. **PROGRESS (2026-12-01), four causes removed while tracing it:** (a) `cv` for an arity-0 class was solved from the selector, giving the COMPONENT instead of the instance type — GHC's `$fIxTuple2_$crangeSize :: ((a,b),(a,b)) -> Int` settles the shape; (b) the instance key was the HEAD, dropping the full-type spelling the registry may hold; (c) a `case` scrutinee with a KNOWN type was re-typed against fresh variables, so its pattern bound placeholders (this fixed a gate test); (d) the SUPERCLASS tower was checked for only `Functor`/`Applicative`, so an illegal `instance Ix Idx` (no `Ord Idx`) reached `dicts::plan`. The record itself is still wrong: `Data.Array`'s `value_tys[(5872,5873)]` remains `Con(#12,[Var(304),Var(304)])`. **MEASURED (2026-12-01, second pass) — the class variable in an instance BODY is the instance's own HEAD PARAMETER, never the instance type.** GHC 9.10.3, `-ddump-simpl`, on the minimal instance `instance (C a, C b) => C (a, b) where m bnd = case bnd of { ((lo1,lo2),(hi1,hi2)) -> m (lo1,hi1) + m (lo2,hi2) }`: `$cm1 = \ @a @b $dC_a $dC1 bnd -> … ($dC_a (lo1,hi1)) + ($dC1 (lo2,hi2))`. The nested call applies the CONTEXT's dictionary — `$dC_a :: C a` — to the pair, so `i` inside the body is `a`, and at `a := Idx` it is `Idx`. The body selects NO instance; it consumes one it was handed. rill's record agrees on the SHAPE: typing that body at `container = Tuple2 Idx Idx` gives `value_tys[(4536,4545)] = Con(#12,[Var(1),Var(1)])` — ONE shared variable in both slots, i.e. `i` is the head parameter `a`, not `(Idx,Idx)`. **A HYPOTHESIS WAS TESTED AND REFUTED:** setting `cv_subst := arg_vty` (making `i := (Idx,Idx)`) moved the failure into `Data.Array` and introduced `cannot unify value type Idx with (Idx, Idx)`; it was reverted. The defect is therefore NOT how `i` is solved — it is that the nested `rangeSize ((lo1,hi1))` is treated as a NEW SELECTION requiring a dictionary for the INSTANCE's type. Measured: `dict_slot_available` asks `dict_for` for `Ix (Tuple2 Idx Idx)` (`cv_subst = Ty(Tuple2 Idx Idx)` from the argument, `ty_name = Tuple2`) while `dict_index` holds exactly `Ix Idx`, so it answers `no dict` at every site. `Ix Idx` is the CORRECT and sufficient entry — it is what the program's own `listArray`/`!` sites build. **THREE CANDIDATE FIXES WERE MEASURED AND ALL THREE REFUTED** (2026-12-01, so no later pass repeats them). (1) *Widen `GivenVar::witness_of` to `vty_mentions_tyvar`* — the arm's own doc comment says an arity-0 class "is witnessed by the variable occurring ANYWHERE in the type", and the code matched only a bare `Var`/`TyConApp`. Widening it made the GIVEN path fire (measured: the nested `rangeSize` then sees `givens = ["(Ix:Con(#29,[]))", "(Ix:Con(#29,[]))"]`, i.e. `Ix Idx` twice), but it did NOT resolve the call, and it cost THREE regressions (`array_matrix::transpose_is_an_involution_checked_with_structural_equality`, `haskell2010_syntax_gaps::list_append::append_binds_tighter_than_comparison`, `type_ctor_app::parameterized_sum_payload_ordering`) — so it is too broad for the shape it targets. (2) *Re-solve the class variable from the signature (`class_var_solved_ty`) before asking the given* — measured, `subst_var` comes back as `Con(#29,[])` = `Idx` for a top-level call, but as the still-open `Var(0)` at the site that matters, and `class_var_solved_ty` deliberately returns `None` for an unresolved result, so the lookup never happens. (3) *`cv_subst := arg_vty`* (reported above) — refuted earlier. The measured conclusion is that the nested call inside an instance body cannot be resolved by widening the witness match or by re-solving the variable: what it lacks is the CONTEXT'S DICTIONARY as a parameter (§3.7 stage 4/5). **THE PLANNING HALF KEEPS THE LINKAGE AND THE DISPATCH HALF DOES NOT** (measured 2026-12-01): `DictPlan` carries `ty: ValueTy` and `class_var: String` — the pair "this class variable means this type", which is what `instance Ix (Tuple2 a b)` binds — while `DictDesc` carried only `ty_key` (the HEAD, `Tuple2`) and `id` (a display string). Adding `ty`/`class_var` to `DictDesc` compiles and changes nothing on its own, because `dict_slot_available` is reached with `current_slot = None` on this path: the body is being INLINED, not compiled as a slot, so there is no slot to read elements from. A second attempt routed the call through `inlining_def` (the body's context map, measured `{"Ix"}`), which is present — but it maps the class to the body's OWN type, so substituting it made the nested call re-enter the instance it was already in (`recursive class method rangeSize for type Idx`), and gating it on "the operand cannot name its type" (`Var`, or a constructor applied to fewer arguments than it declares — measured `Tuple2` with none) left the gate at 21 unchanged. All of it was reverted: `+262` lines that moved nothing. The measured shape of the defect is therefore sharper than "a missing parameter": on the INLINE path there is no dictionary value at all, because `compile_dict_method` never ran for this body. **THE GLOBAL LOOKUP WORKS AND IS NOT THE PROBLEM** (measured 2026-12-01): `any_instance_of` (`ty.rs`, zero callers) answers `Ix Idx` = `true`, `Ix Tuple2` = `true`, and `Ix Tuple2 Idx Idx` = `false` — that last one because NO module declares such an instance; the registry holds `Ix (Tuple2 a b)` under the HEAD `Tuple2` and `Ix Idx` separately. So an earlier attempt to look up `Ix (Tuple2 Idx Idx)` was searching for a thing that does not exist. The actual refusal is later and narrower: `dict_for` FINDS the `Ix Idx` descriptor and `dict_slot_available` then reports `slot not a fragment` because that descriptor is still `nslots=0 methods=[]` — its own slots have not compiled yet. So the defect is an ORDERING one on the inline path: the body of `listArray` is pasted and asks for `rangeSize` before the `Ix Idx` dictionary it needs has been filled. **BUILDING THE SLOTS UP FRONT IS ITSELF THE DEFECT** (measured 2026-12-01): a slot is the way a method body is CHOSEN, so it cannot be built before the bodies it chooses between. Measured in `build_dict_descriptors`, plan order `["Eq:Idx", "Ord:Idx", "Ix:Idx"]`: — START  Eq:Idx  row=0 FAILED Eq:Idx  method `/=`: cannot resolve method `==` of `Eq`: the argument type is not concrete START  Ord:Idx row=0      (the failed row was popped, Ord took row 0) START  Ix:Idx  row=1      (no DONE line — it never completed) pending_dicts: ["Ord:Idx slots=0", "Ix:Idx slots=0"] — The FIRST entry already fails with the same class of error this row is about — compiling a method body in isolation, before the dictionary machinery it needs exists — and the failure cascades: rows are popped, indices shift, and `Ix:Idx` is left with `slots=0`. GHC never does this: `$fIxTuple2` is a FUNCTION of its element dictionaries (`$fIxTuple2 = \@a @b $dC_a $dC1 -> …`), so "the dictionary" is computed where it is demanded rather than materialised ahead of every body. rill materialises the whole table first, which is a cycle: a slot needs a body, a body needs a slot. **THE INLINE PATH'S ARGUMENTS ARE BOUND, BUT THEIR TYPES ARE BARE VARIABLES** (measured 2026-12-01). Tracing `rangeSize ((lo1, hi1))` inside `Data.Ix`'s tuple instance: — inlining_def = {"Ix": Idx}      (the body's own context, correctly instantiated) current_slot = None             (inlined, not compiled as a slot) locals       = ["lo1:Var(1)", "hi1:Var(1)", "lo2:Var(2)", "hi2:Var(2)"] — Nothing is LOST — the registers exist and `lo1`/`hi1` correctly share ONE variable (they are the same head parameter `a`, matching GHC's `(lo1, hi1)` pair). What is missing is the LINK from that variable to the type the context names. Applying `inlining_def` at the three `scope.insert` sites AND at the pattern-binding site (`lower_pattern_test`, where `lo1`/`hi1` are actually bound) compiles, keeps the gate at 21 with no regressions, and does NOT fix the test: measured, the helper is never reached with a `Var` on this path, because the failing call is decided before those scopes exist. So "the argument was dropped" is wrong — the argument is present and untyped, and typing it at the binding site is not where the decision is made. **THE ROOT CAUSE IS A CASCADE THAT STARTS IN `Eq:Idx`** (measured 2026-12-01). `build_dict_descriptors` reports, in order: — ROW    Eq:Idx   methods=["==", "/="] OK     Eq:Idx   method === ERR    Eq:Idx   method /=  ->  method `/=`: cannot resolve method `==` of `Eq`: the argument type is not concrete ROW    Ord:Idx  methods=["compare","<","<=",">",">=","min","max"] ROW    Ix:Idx   methods=["range","index","inRange","rangeSize"] SKIP   Ord:Idx  because `Eq Idx` SKIP   Ix:Idx   because `Ord Idx` — `Ix` declares `class Ord i => Ix i`, so its dictionary needs `Ord Idx`, which needs `Eq Idx`. `Eq:Idx` compiles `==` and then fails on `/=`, so `Ord:Idx` and `Ix:Idx` are both SKIPPED as "superclass would dangle" — and `Ix:Idx` therefore never enters its slot loop at all (measured: zero `TRY` lines for it). Every downstream symptom in this row — `dict_for` finding a descriptor with `methods=[]`, `slot not a fragment`, the inline path having no dictionary — is this ONE failure propagating. The `(/=)` body is `class Eq`'s DEFAULT (`\x -> \y -> if x == y then False else True`), and inside it `x == y` cannot be resolved even though the slot is being built with `cv=a, ty=Idx, arity=0`, i.e. `a := Idx` is already supplied. `DictPlan::class_var` is `a` and `plan.ty` is `Idx`, so the substitution handed to `signature_param_and_result_tys_conv` is right; what fails is the nested `==` selection inside a DEFAULT body, whose operand is the class variable itself and whose dictionary is the one under construction. **CLOSED 2026-12-01.** The root cause was the cascade measured above, and the two fixes are in `4bdb92c`: (1) INSIDE a dictionary slot a CONCRETE operand names its own instance — the span record is what is unreliable there (one AST, many instantiations), not the operand's type, which is concrete because a slot is compiled under `plan.ty`; `Eq`'s default `(/=)` reached `x == y` with `arg_vty = Idx` and was refused only because the slot rule returned `None` unconditionally. (2) OUTSIDE a slot with nothing recorded, the ENCLOSING DEFINITION'S context is the answer: `checkedOffset :: Ix i => …` is a constrained definition that lowering INLINES, and at `inRange b ix` inside it there is no slot, no span record and no operand type (measured `inslot=false current_slot=None operand=None sel_count=0`) while `inlining_def` already says `{"Ix": Idx}` — the same fact a slot gets from `plan.ty`. VERIFIED after the fix: the repro's plan is `Eq:Idx, Ord:Idx, Ix:Idx` with every `Ix:Idx` method compiling (`range`, `index`, `inRange`, `rangeSize` all OK); the NESTED form also plans and compiles (`Eq:Tuple2 Idx Idx, Ord:Tuple2 Idx Idx, Ix:Tuple2 Idx Idx`); and the gate moved 21 → 20 with `array_immutable::q1_user_ix_instances_drive_both_reads_and_construction` fixed and no new names. **REOPENED (2026-12-02) for the `Array` INSTANCE, measured.** The cascade fix above closed the `Ix (Tuple2 …)` path; `Eq (Array i e)` still fails, by the SAME shape one level down. Measured in `build_dict_descriptors`:

```
Eq Array  plan_methods = ["==", "/="]
          (==) compiles                 -> Fragment{64}
          (/=)  FAILS: cannot resolve method `==` of `Eq`
          -> methods = [Fragment{64}], method_names = ["==", "/="]
```

so the dictionary carries ONE slot for TWO methods. `(/=)` is `class Eq`'s DEFAULT (`\x -> \y -> if x == y then False else True`), and its `x == y` asks for `Eq (Array i e)` — the very dictionary being built — while `/=` is the slot not yet compiled. A body that reaches its OWN dictionary through a CLASS DEFAULT therefore cannot be built ahead of itself, which is exactly the "slots before bodies is a cycle" note recorded above, now with a concrete victim.

CONSEQUENCE, measured separately: `assocs a == assocs b` compares `[Tuple2 i e]`, and the truncated `Eq Array` descriptor makes the pair comparison run `__eq_integer` on a `Sum(0, [324, 20])` — a TWO-FIELD `Tuple2` — hence `` `__eq_integer` needs two `Integer` operands ``. The type is right (`[Tuple2 (Tuple2 Integer Integer) Double]`) and the planner's keys are right (`Eq Array`, `Eq []`, `Eq Tuple2`, `Eq (Tuple2 …)`); only the slot list is short.

RELATED, same root: `at a i = a ! i; g = at` reports `` Ambiguous type variable: `a` `` where GHC 9.10.3 names the INDEX (`Ambiguous type variable 'i0' arising from a use of 'at'`). Both defects pick a CONTAINER where the component/structure is meant. | open — the `Array` instance; the `Ix` cascade stays closed |

```
decl at: vars = [8, 10]   ty = Array Var(8) Var(10) -> (Var(8) -> Var(10))
decl g:  vars = [14]      ty = Array Var(13) Var(14) -> (Var(13) -> Var(14))
```

`g`'s array variable is `Var(13)`, `at`'s is `Var(8)` — DIFFERENT variables for what must be one polymorphic type. The ambiguity stage then sees `id=13` constrained by `Ix` with `generalised_here = false` (13 is not in `at`'s `vars`), and `Ix` is not a standard class, so no default applies and it reports. The variable it NAMES is therefore a copy created while typing `g = at`, not the index of the value being referenced: **the diagnostic names the wrong variable because the reference was not instantiated from the referent's scheme.** Two separate defects: (i) a bare reference must share its referent's scheme rather than be re-generalised, (ii) a generalised-here variable must not be reported as ambiguous. **FURTHER MEASURED (2026-12-05): the letter is not LOST — it never existed.** `Subst::rigid_name` (the `TypeVarId -> (definition, letter)` map that a SIGNATURE fills) is EMPTY for this program, because `at a i = a ! i` has NO `::` — `a` and `i` there are TERM parameters, and nothing tells the compiler that `Var(8)` should be spelled `i`. `type_spelling(&ValueTy::Var(id))` is therefore asked about a lone variable and its generator (`b'a' + next % 26`) always starts at `a`: MEASURED, `spelling(8)` and `spelling(10)` are BOTH `"a"`. GHC names it `i0` from the same position in a printed SHAPE (`Array i0 e -> i0 -> e`), not from the source, so the fix is to print the scheme — where the variable has neighbours and the letters distribute by position — not to try to preserve a name that was never written. (d) `types.infer`'s defaulting had to move to the APPLICATION: an absent expectation is an ambiguous variable, not an error — that half is FIXED (`906f205`), the choice-of-body half is not. The common statement: a value that a context already determines is instead determined by a container head, a component type, or `default (Integer, Double)`. | `tests::deferred_dispatch::a_later_operand_solves_a_polymorphic_result` (a); `tests::array_matrix::structural_equality_compares_bounds_first_then_elements`, `tests::array_matrix::structural_order_is_bounds_then_lexicographic_elements` (b); `tests::defaulting_requires_numeric::a_bare_reference_to_a_per_call_site_accessor_names_the_definition` (c). GHC answers `3.5` for (a), binds `a := Int` for (c). | open |



| OD-22 | **A head whose bound argument is a CONCRETE type does not dispatch at the call site.** The KIND check now accepts `instance Functor (Pair Int)` (correctly: `Pair Int` is `* -> *`, GHC's `instance Functor ((,) Int)`), but a method call on `Pair Int a` cannot resolve it: the registry keys the instance by its full spelling (`Pair Int`), while method dispatch resolves the argument's head constructor (`Pair`) and fails with "the argument type does not apply `f`". This is a DISPATCH defect, not a kind defect — K1–K2 deliberately prove the partially-applied head at the checker level for that reason. | `typeclass Functor f where { fmap: (a -> b) -> f a -> f b; } instance Functor (Pair Int) where { fmap g p = Pair { first: g p.first, second: p.second }; } main = (fmap (\x -> x + 1.0) (Pair { first: 1, second: 2.0 })).second;` → `cannot resolve method `fmap` of `Functor`: the argument type does not apply `f``. The head itself kind-checks. Verified in GHC 9.10.3 with a user data type (`instance Functor (MyPair Int)` then `fmap (+1) (MyPair 1 2)` → `(1,3)`), so dispatch on a partial head is H2010-correct and rill's failure to dispatch is the divergence. **CORRECTION 2026-11-17: that GHC verification was run WITHOUT `-XHaskell2010`.** Re-measured with the flag as the ONLY one set: `instance C (P Int Int)` and `instance F (P Int)` are BOTH `Illegal instance declaration … All instance types must be of the form (T a1 ... an) where a1 ... an are distinct type variables` (`FlexibleInstances`); only variable-argument heads (`C (P a b)`, `F Maybe`, `F []`) compile. So dispatch on a CONCRETE partially-applied head is not a Haskell 2010 feature at all — it was a GHC2021 one, and this row's premise ("H2010-correct") is withdrawn. | open — dictionary/dispatch work (design §3.7), after the instance-key normalisation  **CORRECTION (measured): the stated cause is wrong.** The failing instance body was `fmap g p = Pair { first: g p.first, second: p.second }`, which projects `p.first` — and the error is `` `Pair Int` is not a record type ``, i.e. a FIELD PROJECTION failing, not dispatch. Measured with a projection-free body (`fmap g p = p`) the head `Pair Int` is accepted. So OD-22's blocker is OD-91's (projection against an applied head), and the "does not dispatch" reading was never isolated — it was inferred from an error that came from the projection. |




| OD-47 | **RE-MEASURED 2026-10-31: this was never a wrong value — the TEST asserts a program GHC rejects.** The row claimed inference and lowering disagreed about the instance. They do NOT: `dict_selections` records `Probe Double` and the run returns `1.5` from the `Double` instance, so one judgement produced both. The defect is in the test's premise. `probe: a -> Double` with the bare literal `1` leaves `a0` constrained by `Num` only, and GHC 9.10.3 rejects `probe 1` with `Ambiguous type variable 'a0'` — it rejects it even when a `Probe Integer`/`Probe Double` pair suggests a default, because `Probe` is not a standard class (§4.3.4, the same rule as OD-33). The test also declares the method NULLARY (`show: a`) while its instance bodies take a parameter, so it is not a well-formed Haskell module at all. GHC accepts the pinned form `probe (1 :: Int)` and answers `2.5`, and so does rill. **Owner: none — the test must be rewritten to the pinned form, which measures exactly what the row wanted (the ARGUMENT's type selects the instance).** | `tests/typeclass.rs::typeclass_selects_instance_by_argument_type` asserts `2.5` for `probe 1`; GHC errors GHC-39999. `probe (1 :: Int)` → `2.5` in both. | **open** — test-side; not an implementation defect |











| OD-63 | **An argument is not checked against its parameter type when either side is a bare literal or an unsigned definition.** `f :: String -> String; f 1` is ACCEPTED (GHC: `No instance for Num String`), and `y :: String; y = "s"; g :: Int -> Int; g z = z; g y` is ACCEPTED (GHC: `Couldn't match type String with Int`). The `Num` residual a literal carries is discharged at the literal, never against the parameter it is passed to, and `rerate_value`'s complete-mode re-registration replaces a defined name's scheme with a fresh unconstrained one, discarding the declared type. Both halves are **pre-existing**: reproduced on `737c635` before any step-1 change. This is the class of defect the literal-constructor work exists to remove — once a literal is `fromInteger (IS 42#)`, its type is the constructor's and the parameter check is an ordinary unification — so the fix belongs to step 2 of the literal-constructor design. **MEASURED 2026-11-09 — the gap is not specific to `let`: it is the SAME unchecked literal argument at every binding form.** `g :: Int -> Int; g y = y` applied to `1.5` ACCEPTS at top level, in a `let` group (`let g :: Int -> Int; g y = y in g 1.5`), through a lambda `(\y -> (y :: Int)) 1.5`, and as a direct application. GHC 9.10.3 rejects all four (`Fractional Int`). This is why `tests/declaration_groups.rs::a_class_demand_survives_a_let_group` fails: the monomorphic `let` group is only one spelling of the same missing check, and the row that recorded it (OD-95) was a duplicate of this one and has been merged here. **Tests 2026-11-09:** `tests/od63_unchecked_literal_argument.rs` (5 pins). Measured: the BOUND-argument half now PASSES (`y :: String; g :: Int -> Int; g y` is rejected), so that half is closed; the four LITERAL-argument pins still fail (`f 1` at `String`, `g 1.5` at `Int`, the lambda form and the `let` form).| `f :: String -> String; f 1` → ACCEPT (GHC rejects); `f :: Int -> Int; f y = y` applied to a bound `String` → ACCEPT (GHC rejects). **MEASURED after the instance-selection work: PARTLY closed** — the bound-`String` half is now REJECTED (`argument 1 of 'g' has type String, but the parameter has type Int`, both modes); the literal-argument half is NOT fixed — and it is WORSE than a loud fault: it COMPILES and produces a SILENT WRONG VALUE. Measured: `f :: String -> Bool; f x = x == "1"; f 1` prints `False`, and `h :: String -> Int; h x = 1; h 1` prints `1`; GHC rejects both. The one shape that does fail loudly (`f :: String -> String; f 1` → `stdio stream expects a String element`) fails for an unrelated reason (the literal's `Integer` value reaching a `String` sink), not because the parameter was checked. The remaining half needs the same dictionary path a deferred `fromInteger` does. | **open — the bound-name half is closed, the literal-argument half is not** |
| OD-70 | **A literal argument is not checked against its parameter, so a mistyped call COMPILES and returns a SILENT WRONG VALUE.** Measured: `f :: String -> Bool; f x = x == "1"; f 1` prints `False`; `h :: String -> Int; h x = 1; h 1` prints `1`. GHC rejects both (`No instance for Num String` / `Couldn't match type String with Int`). This is the surviving half of OD-63 and it is the most dangerous shape in the registry: not a loud fault but a plausible answer. Cause: a literal's type is decided by `fromInteger`'s `a`, and the residual that carries `Num a` is discharged at the LITERAL, never compared with the parameter it is passed to — so a literal argument's type is never unified against the formal. | `f :: String -> Bool; f x = x == "1"; main = show_bool (f 1)` → compiles, prints `False` (GHC: type error). | **open — needs the parameter check to consume the literal's residual (the dictionary path, or a direct formal-vs-literal unify)** |
| OD-101 | **A closure returning `x + 0.5` over an `Int` element is accepted instead of reporting `Fractional Int`.** `tests/collections_list.rs::map_result_element_type_comes_from_closure_return` expects `x + 0.5` over an `Int` element to be a type error (GHC: `Fractional Int`) and it compiles. The map result element type is taken from the closure's return without checking the literal against the element type. | `tests/collections_list.rs::map_result_element_type_comes_from_closure_return`. | open — no owner |
| OD-110 | **A brace literal without a left-hand constructor is accepted in two positions GHC rejects.** Haskell 2010 §3.15 makes `{ … }` a SUFFIX of a constructor application, never a standalone expression. GHC 9.10.3 answers `parse error on input '{'` for `R { x = { y = 1.0 } }` (a nested constructorless record as a field value), `[ { y = 8.0 } ]` (as a list element), and for a bare `z = { x = 1.0 }`. **CLOSED 2026-11-10 for the bare form and for the constructs that descend into a further expression** (an operator operand `1.0 + { y: 2 }`, a `case` arm body, and a `let` body are all rejected now — the licence is one-shot per atom, `parser.rs` `brace_atom_licensed`). **STILL OPEN:** a record FIELD value and a LIST element still accept the constructorless spelling. That is a measured DIVERGENCE, kept because it is load-bearing for rill's own FFI surface — the catalog declares `data EqBand = EqBand { … }` and `data EqConfig = EqConfig { bands: List EqBand }` and every call site writes `eq_parametric { bands: [ { freq: 1000.0, q: 1.0 } ] }`. Removing the licence costs four tests (`band_list_flattens_band_fields`, `eq_parametric_ffi_end_to_end`, `eq_parametric_ffi_two_bands`, `record_default_ffi_applies`), and the fix is to make those call sites name the constructor (`EqConfig { bands: [EqBand { … }] }`) — a change to rill's FFI ergonomics, not to the parser. | `z = { x: 1.0 }` → parse error ✅ matches GHC. `R { x: 1.0 + { y: 2.0 } }` → parse error ✅. `z = { x: 1.0 }`-style bare record → parse error ✅. OPEN: `R { x: { y: 1.0 } }` → ACCEPTED (GHC: parse error); `[ { y: 8.0 } ]` → ACCEPTED (GHC: parse error). Pinned by `tests/brace_literal.rs::the_forward_use_licence_is_limited_to_field_values_and_list_elements`. **MEASURED 2026-11-15 (module-surface change):** the two remaining positions now split by LOWERING, not by parsing. They still PARSE everywhere; what changed is that reading the module's surface from its header (Haskell 2010 §5.2) gives every declaration a standalone track, and a constructorless `{ … }` has no constructor to lower — so `z = R { x: { y: 1.0 } }` as a top-level declaration is now rejected with «unsupported expression in value position», while the FFI call shape `eq_parametric { bands: [ { … } ] }` still lowers (the record is folded into the call's argument, which supplies the type). The four FFI tests named below still pass, measured. The CONFORMANT spelling (`R { x: S { y: 1.0 } }`, `[ S { y: 8.0 } ]`) is accepted in every position, so the OD-110 fix remains the call-site rewrite it always was. | **open — narrowed**: the bare form and the subtree leaks are closed, and a top-level declaration using the shorthand is now rejected; the FFI field-value/list-element licence remains, owned by the FFI ergonomics change. |
**closed** — this commit |
| OD-115 | **The list operations that GHC puts in `Foldable` are hard-coded to `"List"` instead, so they work for exactly one type and no user collection can opt in.** GHC 9.10.3 (measured via `:t`): `length :: Foldable t => t a -> Int`, `foldr :: Foldable t => (a -> b -> b) -> b -> t a -> b`, `elem :: (Foldable t, Eq a) => a -> t a -> Bool`, `sum :: Num a => t a -> a` — the class is what generalises them, NOT a list privilege. `map :: (a -> b) -> [a] -> [b]` stays list-specific. Measured on GHC: a user `data MyList a = MyNil \| MyCons a (MyList a)` gets `length`/`sum`/`elem` for free from ONE `instance Foldable MyList`. rill instead compares the type name at each call site. Census of `"List"` mentions in `rill-lang/src` (excluding tests): 30 CONSTRUCT (building `List a` — legitimate, the type is named), 20 MATCH, 27 other (syntax `[a]`, `data` registration). Of the 20 MATCH sites only ~10 are the `Foldable` defect (`length`/`fold`/`elem`/`map`/`filter` in `infer.rs` 11790/11806/11841/12019/12096/12151); the rest are legitimate type inspection (`list_type_args`, `type_spelling` of `[a]`, the `check_acyclic` exemption for the lazy spine). **Consequence:** `length (Just 3)`, `sum (Just 3)`, `elem 2 (Just 2)` all fail, and no user collection can be folded — GHC answers them. | `main = do { write (Just (show (length (Just 3.0)))) stdout; return () };` → no `length` for `Maybe` (GHC: `1`). Control: the same over `[1.0,2.0]` works. Also measured as ABSENT: `grep -n 'typeclass Foldable' rill-lang/src/types/ty.rs` → nothing. | open — no `Foldable` class; owner: the typeclass layer |
| OD-118 | **A class variable that appears only inside a CONCRETE constructor argument cannot be solved, so a method whose parameter is `Pair a a` dispatches by the HEAD `Pair` and reports `no instance`.** Measured: `typeclass Probe a where { pSize: Pair a a -> Int; }` + `instance Probe Double where { pSize b = 1 + 0*b.first; }` + a call `pSize (Pair { first: 0.0, second: 2.0 })` (a VALID program under a `main :: IO t` entry) → `no instance of \`Probe\` for type \`Pair\``. The class variable IS recoverable: `class_var_param_pattern` finds the argument that mentions `a` (`Pair a a`), and unifying it against the call site's `Pair Double Double` solves `a := Double`. The dispatch path asks for the HEAD instead, so the lookup key is `Pair` while every instance is keyed `Double`. The same shape blocks the Prelude's own `Ix`: `index : Pair i i -> i -> Int` cannot be called at a `Pair i i` selector without an `Ix (Pair …)` instance, which is why the Prelude carries FOUR hand-expanded instances (`Ix Int`, `Ix Integer`, `Ix (Pair Int Int)`, `Ix (Pair Integer Integer)`) instead of GHC's single `instance (Ix a, Ix b) => Ix (a, b)`. **Consequence:** a parameterised instance over a tuple is not expressible, and every arity/element combination needs its own copy. **Owner: inference, the class-variable recovery path.** | `typeclass Probe a where { pSize: Pair a a -> Int; };` `instance Probe Double where { pSize b = 1; }` called at `Pair { first: 0.0, second: 2.0 }` → `no instance of \`Probe\` for type \`Pair\`` (GHC: solves `a := Double`). Control that the recovery EXISTS for a BARE variable: `pOne : a -> a` called at `1.0` solves `a := Double` when the literal is annotated (`pOne (1.0 :: Double)`); unannotated it is `Ambiguous type variable`, which is correct (§4.3.4). `Ix` shows the production consequence: 4 instances where GHC has 1.  **MEASURED 2026-11-15: the CARRIER is `type_var_bindings`, and the leak is a SCOPE leak, not an `Ix` special case.** The map is `HashMap<String, ValueTy>` keyed by the instance head's VARIABLE NAME (`head_args: Vec<String>`), written by `bind_constraint_instance` (`infer.rs:2192`) and read by `prepend_instance_head_args`, `set_instance_given`, three apply-path sites and the "name used as a value" arm — but `inline_instance_body` writes it WITHOUT save/restore, so a nested inlining overwrites its own head bindings and the body then holds witnesses for variables that are not its own. Instrumented writes, verbatim: `WRITE ctor=ST head_arg=s := Var(223) (map now {"s": Var(197)})` and `WRITE ctor=Tuple2 head_arg=a := Var(8) (map now {"a": Var(2), …})`. Bare names `"a"`/`"b"`/`"s"` are shared by `Show (Tuple2 a b)`, `Eq (Tuple2 a b)`, `Ix (Tuple2 a b)` and `Monad (ST s)`, so the key space is common to instances whose quantifiers are INDEPENDENT. Three measurements pin the fix. (1) With EVERY read of the map disabled, the gate stays at 21 with an IDENTICAL failing set — nothing depends on the map outliving its own call path, and three of the writers already RETURN the bindings as `(head_args, constraints)`. (2) Save/restore was added and REMOVED: polymorphic `Ix` still fails (`recursive typeclass method inRange for type Tuple2`) because the recursion guard keys on `type_key_spelling`, which erases variable ids to `(_)(_)` and therefore cannot tell the outer call from the body's inner one. (3) `head_args: Vec<String>` is why the key space is shared at all. So this is ONE change and it excludes save/restore: give `head_args` identity instead of spelling (`Vec<TypeVarId>`), pass the bindings as a PARAMETER to the five readers, and DELETE `Ctx::type_var_bindings` — a local map keyed by a fresh id cannot collide, so there is nothing left to save. NOT to be confused with the SIGNED-FUNCTION path, where the registry was asked about the argument's HEAD, and `f i :: Int -> Int = pair ((i, i))` now works; the INSTANCE-BODY path is this row and remains open. | **open — class-variable recovery inside a constructor argument; owner: inference** |  **CORRECTION 2026-11-17 (probe at the guard): the arriving type is NOT wrong — it is the ordinary mid-inference state, and the guard reads it with too little information.** Instrumented at the `identity` computation (`infer.rs`, the `method_lifting` key): `main = index ((0, 2)) 1` produces FOUR en-route entries, every one with `cv = None` and `container = Con(Tuple2, [Var(2), Var(3)])`, `[Var(10), Var(12)]`, `[Var(25), Var(26)]`, `[Var(33), Var(35)]`. `Tuple2 Var Var` at that point is CORRECT — Haskell 2010 §4.3.4 makes an unresolved variable the ordinary state of inference, and AGENTS.md states the rule: "an expected type that is still a type VARIABLE is the ordinary mid-inference state, not an error. A site that rejects it is a defect." The literals` `Num` constraints are simply not solved yet, and a different site (the end of the pipeline) is where they are. The defect is that the guard DEMANDS more than the type can give there: it wants the instance IDENTITY (`which Tuple2`), while what is known is `Tuple2 <unknown A> <unknown B>`. `type_key_spelling` then erases exactly the part that is unknown — `Var(2)` and `Var(3)` both print `(_)` — so DIFFERENT unknowns become the SAME string, and the instance body`s own inner call (different variables) is mistaken for a re-entry of the outer one. So `Vec<TypeVarId>` is the CORRECT fix, not a workaround: an unknown is still an identity, and two different unknowns are two different places. This also withdraws the earlier note that the fix is "ordering": the ordering is legitimate; the key is what loses information. Withdrawn claim: "the TYPE ARRIVING THERE IS WRONG" — it is not. Also measured (controls): a nested variable does NOT unify wrongly in general — `instance P i where { pSize: Tuple2 i i -> Double }` at `((1::Int),(2::Int))`, `instance (P a, P b) => P (Tuple2 a b)` at a nested annotated pair, and the same with an inner recursive call ALL pass; only the unannotated `Ix` shape fails.
| OD-119 | **`Tuple2` is declared as a RECORD with selectors `first`/`second`, which Haskell's tuple does not have — so the arity family cannot be added by renaming alone.** Measured on GHC 9.10.3: `first (1, 2)` is `Variable not in scope: first`; a tuple has NO selectors, and access is by pattern (`case p of { (a, _) -> … }`) or by the `fst`/`snd` FUNCTIONS. rill's `Tuple2` carries named fields, so `Tuple2 { first: …, second: … }` is the literal form and `.first` the projection — forms the standard does not have. **The measured consequence for making tuples positional:** renaming `Pair` to `Tuple2` and generating `Tuple2` … `Tuple15` as POSITIONAL types breaks the Prelude itself, because it contains 23 record literals `Tuple2 { first: …, second: … }` and 118 projections `.first`/`.second` (60 + 58, measured), plus 273 occurrences in `rill-lang/src` and 382 in `rill-lang/tests`. The tuple family is therefore not a mechanical rename: every record literal becomes a positional application and every projection becomes a pattern match or `fst`/`snd`, in the Prelude and in the test suite, BEFORE the arity family can land. Attempted and reverted on `df0562b`; the measured blocker is the selector form, not the arity machinery (which works: `Tuple2` … `Tuple15` bind with the right arities, and arity 16 is refused with the §6.1.6 message). | `first (1, 2)` on GHC → `Variable not in scope: first`; `case p of { (a, _) -> a }` → accepted. rill: `Tuple2 { first: 1.0, second: 2.0 }` and `p.first` are the working forms. Rename experiment: `cargo build` succeeds, but `main = do { return () }` then fails inside the Prelude with `\`map\` expects a unary function`, because `assocs`/`ixmap` build `Tuple2 { first: … }`. Census: 23 record literals + 118 projections in the Prelude; 273 in `src`, 382 in `tests`. | **open — `Tuple2` has selectors the standard does not give a tuple; it blocks the higher-arity tuple family; owner: the tuple/record model** |
| OD-120 | **Making the tuple positional (OD-119) is a coordinated change across the Prelude and the test suite, and it was half-done once: the tree reached 1439/228 from 1628/39.** Worked out and measured, in the order that compiles at each step: (1) declare `fst`/`snd` — DONE, `0e49e33`, they are ordinary Prelude definitions whose parameter is a tuple pattern (`fst (a, b) = a`), and GHC 9.10.3 confirms they are the report's only tuple projections; (2) make `Tuple2` POSITIONAL (`ConstructorField { name: None }`) — this alone breaks the Prelude, because a record constructor demands ONE `{…}` argument and the Prelude's bodies use `Tuple2 { first: …, second: … }` in 23 places and `.first`/`.second` in 118 (60 + 58); (3) rewrite those Prelude sites — record literals become positional `Tuple2 (a) (b)`, projections become `case p of { (a, b) -> … }`; the `Ix` instances are the hard part because their bodies index a NESTED pair (`((lo1, lo2), (hi1, hi2))`) and must not dispatch their own class; (4) rename the remaining `"Pair"` string literals in `lower.rs`/`parser.rs`/`render.rs`/`ty.rs`/`infer.rs` (hardcoded comparisons such as `name.is(self, "Pair")`, `(\"Pair\", [first, second]) =>` in `render`/`type_spelling`, and the `Expr::Tuple` lowering arm); (5) convert the TEST suite: `Pair { first: X, second: Y }` → `(X, Y)` (done mechanically, 36 files) and 128 `.first`/`.second` projections → patterns or `fst`/`snd`. **The pieces that already work and are measured:** `Expr::Tuple` exists and lowers to `ValueConstructRecord`; the parser maps `(a, b, c)` to `tuple_name(len)` (`Tuple2`, `Tuple3`, …) in TYPE, EXPRESSION and PATTERN position; `Tuple2` … `Tuple15` bind with the right arities and arity 16 is refused with the §6.1.6 message; `fst`/`snd` and the tuple pattern give `ACCEPTED` for `fst (1.5, 2.5)` and `f (a, b) = a`. | Steps 1–3 measured: after (2) alone the Prelude fails at `ixmap` with `\`map\` expects a unary function`; after rewriting the Prelude and the `"Pair"` literals the tree reached **1439 passed / 228 failed** (189 new) — every failure was `unknown constructor \`Pair\``, i.e. the TEST suite had not been converted yet. Reverted to `0e49e33` (1628/39) so the branch stays green; no piece of this is lost, only unfinished. | **open — the positional tuple is a 5-step coordinated change, steps 1 and the mechanics measured; owner: the tuple/record model** |
| OD-123 | **A `=>` context is only RECOGNISED at the outermost level of a signature; anywhere else the parser reports a syntax error instead of GHC's "Illegal qualified type".** Haskell 2010 §4.1.1 allows a context in exactly one place — between `::` and the body type — so `f :: Int -> Ix i => Int` and `f :: (Ix i => Int) -> Int` are not Haskell 2010 at all. GHC 9.10.3 says so precisely (`Illegal qualified type: Ix i => Int … Perhaps you intended to use RankNTypes`); rill says `expected definition name, found FatArrow` / `expected RParen, found FatArrow`, which names the TOKEN rather than the rule. The parse tree is not wrong (the forms are rejected), so this is a DIAGNOSTIC defect, not an acceptance one. `parse_paren_type` calls `parse_type_expr`, which never looks for a context, so a nested `TConstrained` is unreachable — `render.rs` documents that assumption. | `f :: Int -> Ix i => Int = 1;` → `parse error: expected definition name, found FatArrow` (GHC: `Illegal qualified type`). `f :: (Ix i => Int) -> Int = 1;` → `expected RParen, found FatArrow`. `f :: [Ix i => Int] -> Int` → `expected RBracket, found FatArrow`. Control accepted: `f :: Ix i => Int -> Int`. | open — diagnostic wording; the rejection itself is correct |
| OD-124 | **A constraint over a CONCRETE type argument is accepted without `FlexibleContexts`, where GHC rejects it in Haskell 2010.** `f :: Ix Int => Int` is `Non type-variable argument in the constraint: Ix Int … Perhaps you intended to use FlexibleContexts` on GHC 9.10.3 under `-XHaskell2010` (`Eq D` for a local `data D` is the same error). rill accepts it, and `scheme_constraints`/`decl_given_constraints` document the acceptance as "already discharged by that instance". The acceptance is defensible as a SUPERSET (the constraint really is satisfiable and needs no dictionary), but it is not Haskell 2010, so it is recorded rather than called correct. | `f :: Ix Int => Int = 1;` → accepted (GHC: `Non type-variable argument in the constraint`). Same for `f :: Eq D => Int = 1;` with a local `data D`. Control rejected by both: `f :: Maybe i => i -> Int` (`` `Maybe` is not a class ``). | open — Haskell 2010 conformance audit area A4; needs a decision on whether the superset is intended |
| OD-131 | **`concrete_or_double` is a defaulting rule WITHOUT the class check, so it answers `Double` where the Report answers `Integer` — or errors.** `TypeEnv::concrete_or_double` (`ty.rs:162`) maps any unresolved `Var` to `Double` in 15 lowering sites. Haskell 2010 §4.3.4 Rule 3 says the opposite: an ambiguous variable is replaced by "the first type in the default list that is an instance of ALL the ambiguous variable's classes", with the list `default (Integer, Double)` unless a `default` declaration says otherwise. Measured on GHC 9.10.3 (`-ddump-ds`), bare `print (show h)` with `h :: C b => b; h = 1`: **`Num b` → `h @Integer $fNumInteger`** (Integer, the FIRST candidate); **`Fractional b` → `h @Double $fFractionalDouble`** (Integer has no `Fractional`, so the search moves on); **`(Num b, Fractional b)` → `Double`** (same reason); **`Integral b` → `Integer`**. With `default ()` the same program is an ERROR (`Ambiguous type variable 'a0' arising from a use of 'show'`), not `Double` — so `Double` is never a silent fallback. The information the rule needs is already in the registry: `Scheme.constraints: Vec<(String, TypeVarId)>` names each class and its variable, and `TypeEnv::instance_exists` answers the membership question that `default_residuals` (`infer.rs`) already asks. `concrete_or_double` therefore is not a coarse approximation — it is a SECOND defaulting implementation that disagrees with the first. | `h :: Num b => b; h = 1; main = print (show h)` → GHC passes `@Integer`; `h :: Fractional b => b` → GHC passes `@Double`; `h :: Integral b => b` → GHC passes `@Integer`. rill's `concrete_or_double` answers `Double` for all three. 15 call sites in `lower.rs`. | open — owner: lowering's defaulting; the rule lives in `default_residuals` and must not be re-derived |
| OD-134 | **A TUPLE cannot be spelled in an `instance` HEAD: `instance C (Int, Int)` is a PARSE error, so a user class can only be given an instance for a tuple through a hand-declared wrapper type.** Haskell 2010 §4.3.2 gives the instance head the ordinary `type` syntax, and a tuple type is part of it; GHC 9.10.3 accepts `instance C (Int, Int) where { m p = 1 }`. Measured in rill: `typeclass C a where { m: a -> Int; } instance C (Int, Int) where { m p = 1; } main = 1.0;` → `parse error at Span { start: 52, end: 53 }: expected RParen, found Comma`. The same head with ONE type argument parses (`instance C (Duo a b)`), and the asymmetry is the tuple-syntax gap: a parenthesized head is parsed as an applied TYPE CONSTRUCTOR (`(Pair Int Int)`, `(Kleisli m)`), and `Int, Int` is not one — a comma inside the parentheses is only accepted in the CONSTRAINT list, never in the head. **This is NOT the derived-instance path:** the DERIVED tuple instances (`Show`, `Eq`, `Ord` for `Tuple2`…`Tuple64`) are generated by the compiler as `data`-shaped instances and never go through this parser path, which is why `show ((1,2),(3,4))` works while a user's own class cannot name a tuple. Measured on the parent commit as well, so it is pre-existing and independent. **Test:** `tests/od68_derived_context.rs` covers only the derived path; this row has no pin yet. | `typeclass C a where { m: a -> Int; }
instance C (Int, Int) where { m p = 1; }
main = 1.0;` → parse error (GHC accepts). Control: `instance C (Duo a b)` parses. | open — the `instance` head grammar must accept the tuple form (owner: parser, `parse_instance_def`) |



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
  `Var Var Var`). **NOT fully closed:** a class variable fixed by DESTRUCTURING
  the result is still refused — see OD-183, which is a TYPE-level gap and has
  nothing to do with dictionaries;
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
| Six `KernelId` variants with no IR instruction | Still REAL, but a different question: they are primitives a program can name (`negate`, `signum`, `abs`, `recip`, `compare`, `fromInteger`). Whether each has an instruction is about the kernel surface, not about dictionaries. Tracked separately. |

> **If a future change does introduce a runtime dictionary value**, this section
> is the specification of what it would have to be for: something at run time
> that SELECTS a body. Today nothing does.

### Declared-but-unimplemented `KernelId` variants

`rill-lang/src/arena.rs` declares the whole primitive-operation surface so the
slot layout is stable, but **six variants have no IR instruction** and cannot be
executed. This is a KERNEL-SURFACE question — each is a primitive a program can
name — not a dictionary one:

| Variant | Blocked on |
|---|---|
| `KernelId::Compare` | `ValueCompare3` (or a `-1/0/1` `ValueCompare`) — must keep the total order (`value_cmp_ref`: NaN greatest, NaN == NaN) |
| `KernelId::Negate` | a scalar `ValueUnOp` — buffers already have `UnOp::Neg` |
| `KernelId::Signum` | a `ValueUnOp` variant |
| `KernelId::FromInteger` | `ValueFromInteger` |
| `KernelId::Recip` | `ValueRecip` (`recip x = 1/x`) |
| `KernelId::Abs` (scalar) | a scalar `ValueUnOp` — the buffer form (`ValueBufferUn`) already exists |

`Eq`/`Ne`/`Lt`/`Gt`/`Le`/`Ge` and `Add`/`Sub`/`Mul`/`Div` map to existing
instructions and do execute.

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

## GHC 9.10.3 baseline, measured on every row's own program (2026-12-08)

Every remaining row's reproduction was written to a `.hs` file and compiled with
`timeout 90 ghc -XHaskell2010 -fno-code`, and the SAME source was compiled by
rill. The comparison is therefore verdict-for-verdict on one text, not on two
prose descriptions.

| row | GHC 9.10.3 | rill | |
|---|---|---|---|
| OD-22 | illegal instance declaration | illegal instance declaration | agree |
| OD-63 | `No instance for Num String` | `no instance of Num for String` | agree (wording) |
| OD-66 | `Too many parameters for class Convert` (needs `MultiParamTypeClasses`) | rejects (parse error) | **AGREE under H2010** — both refuse the multi-variable class; the row moved to DOCS-NON-STANDARD because the feature is an extension both offer under a flag |
| OD-70 | `No instance for Num String` | `no instance of Num for String` | agree (wording) |
| OD-101 | `No instance for Fractional Int` | `no instance of Fractional` | agree |
| OD-110 | `No instance for Fractional (Maybe a0)` | `unknown constructor Just` | agree (both reject) |
| **OD-115** | **ok** | **`cannot unify value type Maybe`** | **DIVERGE** |
| OD-118 | `Ambiguous type variable a0` | `Ambiguous type variable` | agree |
| **OD-119** | **ok** | **`unknown identifier first`** | **DIVERGE** |
| OD-123 | `Illegal qualified type` | parse error | agree (both reject) |
| OD-124 | `Non type-variable argument in the constraint` | rejects | agree |
| OD-131 | `No instance for Fractional Int` | `no instance of Fractional` | agree |
| OD-134 | illegal instance declaration | illegal instance declaration | agree |
| OD-136 | rejects (probe reused the class name) | rejects | agree |
| **OD-137** | **ok** | **parse error** | **DIVERGE** |
| OD-138 | ok | ok | agree |
| OD-139 | illegal instance declaration | illegal instance declaration | agree |
| **OD-153** | **ok** | **lex error on `'`** | **DIVERGE** |
| OD-158 | ok | ok | agree |
| OD-159 | `Not in scope: IO` | `cannot unify [a]` | agree (both reject) |
| **OD-163** | **ok** | **`unknown identifier log`** | **DIVERGE** |
| **OD-164** | **ok** | **`unknown identifier concatMap`** | **DIVERGE** |
| **OD-170** | **ok** | **`unknown identifier realToFrac`** | **DIVERGE** |
| **OD-177** | **ok** | **`no instance of Show for B`** | **DIVERGE** |

**10 agree, 8 diverge** among the rows that survive; eight more agreed and were
since proved stale, so their rows were deleted (see below). A row that AGREES on its reproduction is not thereby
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
* `OD-137` — `g :: (->) Double Double`: GHC accepts, rill's parser refuses
  `(->)` in a type. §4.1.2.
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
* `OD-164` — `concatMap`: GHC accepts, rill `unknown identifier`.
* `OD-170` — `realToFrac`: GHC accepts, rill `unknown identifier`.
* `OD-177` — `deriving Show`: GHC accepts and prints `B 1.0`, rill `no instance
  of Show for B`.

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
    OD-124  `f :: Ix Int => Int`     -> rejected (`Ix` is not a class in that scope);
            control `f :: Maybe i => ...` rejected by GHC too
    OD-131  `h :: Num b => b` -> "1"; `Fractional b` -> "1.0"; `Integral b` -> "1"
            (GHC accepts all three; this matches the row's `@Integer`/`@Double`/@Integer)
    OD-134  `instance C (Int, Int)` -> illegal instance declaration
    OD-137  `f :: (->) Int Bool`     -> parse error
    OD-138  `class Size0 a where {...}` -> ACCEPTED (see below)
    OD-139  `instance C String`      -> illegal instance declaration
    OD-163  `null` -> unknown identifier; `map` -> ok (the row's own control)
    OD-164  `concatMap` -> unknown identifier
    OD-170  `toRational (1 % 2)`     -> cannot resolve method `toRational`
    OD-177  `deriving Show`          -> no instance of Show for B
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
    OD-124  a constraint over a CONCRETE type                 (rejects; GHC too)
    OD-134  a tuple in an instance head                       (illegal head)
    OD-136  an instance head that is not `T a1..an`           (rejected)
    OD-137  `f :: (->) Int Bool`                              (parse error)
    OD-138  `class` as the declaration form                   (WORKS — see below)
    OD-139  `instance C String`                               (illegal head)
    OD-159  `import Prelude (head); head [1.0]`               (`cannot unify [a]`)
    OD-163  `null` is an unknown identifier                   (and `map` works)
    OD-164  `concatMap` is an unknown identifier              (`concat_map` only)
    OD-170  `toRational (1 % 2)`                              (`cannot resolve`)
    OD-177  `deriving Show`                                   (`no instance`)
    OD-154  a user `Ix`/`Ord` pairing                         (`no instance Ord Idx`)
    OD-47   `probe 1` for `probe x = x + 1.5`                 (accepts; GHC rejects)

**TWO CORRECTIONS to earlier notes:**

* `OD-138` (`class` as a declaration form) now WORKS — `class Size0 a where {
  size0 :: a -> Int; }` compiles and `size0 1.0` runs. The row's reproduction is
  out of date even though the row was never re-run. It is kept only because the
  keyword spelling in the LEXER may still be `typeclass`; a fresh probe of the
  keyword itself is needed before deleting it.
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
error), `OD-124`, `OD-137` (`(->)` in a type is a parse error), `OD-138`,
`OD-139`, `OD-140`, `OD-158`, `OD-163` (`log`, `floor`, `ceiling` are unknown
identifiers), `OD-164` (`concatMap` unknown), `OD-170`, `OD-177`, `OD-129`.

**A BROKEN CITATION FOUND AND CORRECTED:** `OD-146` claimed to be pinned by
`tests/stack_depths.rs::{…}` — neither that file nor those functions exist in
the tree. The row now records that it has NO pin, instead of claiming one.

NOT YET REACHABLE by a program, so neither confirmed nor removed: `OD-2`,
`OD-3`, `OD-4`, `OD-5`, `OD-7`, `OD-8`, `OD-67`, `OD-77`, `OD-87`, `OD-93`,
`OD-117`, `OD-118`, `OD-119`, `OD-120`, `OD-134`, `OD-140`, `OD-146`, `OD-155`,
`OD-171`, and `MC-…`. These are the rows that most
need a pin written — a defect with no reproduction cannot be closed by
measurement either.

## Stale `#[ignore]`s removed (2026-12-08)

Fifteen tests were still marked `#[ignore]` for reasons that had long stopped
being true — most said "`Integral`/`fromIntegral`/`fromInteger` not
implemented", and those constructs exist and work. Each was RUN under
`--ignored` first, so the removal is a measurement, not a guess: 15 passed,
which is the audit the header of this file prescribes ("A row whose repro test
now PASSES is the other half of the audit").

Removed from: `integral.rs` (5), `literal_polymorphism.rs` (3),
`literal_constructors.rs`, `declaration_groups.rs`, `rank2_poly.rs`,
`module_surface.rs` (2), `integer_constructors.rs`, `typeclass.rs`.
Two module-level STATUS blocks that still described the files as fully ignored
were rewritten to state what actually runs.

MEASURED after the removal, twice in a row (no flakes): 56/56 binaries,
**1722 passed, 0 failed, 27 ignored**.

WHAT THE REMAINING 27 IGNORES ARE, split by what they can be blamed on — this
matters because `Buffer`/`FixedBuffer`, `sine`, `lowpass`, `param` and
`fromList` are rill EXTENSIONS and have no Haskell 2010 counterpart, so their
failures are not conformance defects and must not be counted as such:

* **19 are `FixedBuffer` arithmetic.** `Num`/`Fractional` for a buffer were
  removed deliberately (a block of samples is a value, not a number), so these
  tests assert an API that no longer exists: `no instance of `Num` for type
  `FixedBuffer``. Owner decision needed — either reinstate a buffer algebra or
  delete the tests; neither is a standard question.
* **5 are rill-API surface** that has no Report counterpart: `sine`/`lowpass`
  generators (`ir_tests::closed_caf_compiles`, `lower::tests::
  non_folding_caf_in_builtin_param_is_error`), `from`/`fromList` with an arena
  budget (`prelude_shadowing::benchmark_size_take_64_…`), and a CAF capture
  through `bufferFromDouble` (`caf_free_variables::…`).
* **1 is a conformance defect and is named here**: `literal_polymorphism::
  stage_3_does_not_fire_inside_a_signature_constrained_body`
  (`f :: Num a => a; f = 1 + 2` → `cannot resolve method `+` of `Num`: the
  argument type is not concrete`).
* **2 others**: `types::infer::tests::a_reserved_primitive_is_not_reachable_
  from_a_program` (`__gcd 4 6` is reachable — OD-152) and the `Buffer`-mutation
  half of `numeric_kernels::compare_distinguishes_two_distinct_buffers`
  (`value_cmp_ref` has no `(Buffer, Buffer)` arm — OD-3).

> **Gate after OD-136: 1696/53** (`cargo test -r -p rill-lang --features dsp --no-fail-fast`,
> 158 test binaries). 1 closed (`the_prelude_loads_with_every_head_kind_checked`), 29 opened —
> the 29 are OD-136's work queue. The comparison that matters is the SET of names
> (`comm -13` against the previous list), never the count.
>
| OD-136 | **§4.3.2: a head must be `T a1 … an` with DISTINCT TYPE VARIABLES, and `T` must not be a synonym. rill accepted heads the standard rejects, so 29 sites that relied on them now fail.** Measured on GHC 9.10.3 with `-XHaskell2010` as the ONLY flag: `M0 [Int]`, `M0 (Maybe Int)`, `M0 (FixedBuffer Double)`, `M1 ((,) Int)`, `M0 String`, `M0 (a, a)`, `M0 (a -> a)`, `M0 a`, `M0 (f a)` are ALL rejected; `M0 Int`, `M0 ()`, `M0 [a]`, `M0 (Maybe a)`, `M0 (a, b)`, `M0 (a -> b)`, `M1 Maybe`, `M1 (ST s)` are accepted. `TypeEnv::check_instance_head` now enforces all three judgements (no synonym, the syntactic shape with distinct variables, kind agreement), and the prelude's own heads were made legal: `instance Monoid [a]` (saturated, class variable kind `*`) and `instance Functor []` (bare, kind `* -> *`), plus `instance Num a => Num (FixedBuffer a)` instead of the `FlexibleInstances`-only `instance Num (FixedBuffer Double)`. Gate 1643/25 → 1696/53: 1 closed (`the_prelude_loads_with_every_head_kind_checked`), 29 opened. **The 29 are the work queue of this row, not a regression to be tolerated** — each is a head or a test that encodes a GHC2021-only form. | `cargo test -r -p rill-lang --features dsp --no-fail-fast`; the opened set is `comm -13` against the pre-change list. Parser-side fixes landed with it: `Num a =>` needs no parentheses (§4.1.3 "The outer parentheses may be omitted when n = 1"), and an instance head parses as a full type expression so `(a, b)` is a legal pair head. | open — owner: rill-lang (instance dispatch) |
| OD-137 | **§4.1.2: `(->)` must be nameable as a type constructor, and the arrow's TYPE representation must stay BINARY.** `:kind (->)` is `* -> * -> *` (measured, `-XHaskell2010`), and `f :: (->) Int Bool` compiles in GHC; rill answers `is_type_name("(->)") == false` and `f :: (->) Int Bool` is a PARSE error (`expected type expression, found ThinArrow`). **The representation is NOT the defect**, and changing it is a trap: GHC's own `Type` (`:i Type` in `GHC.Core.TyCo.Rep`) has a SEPARATE two-field constructor `FunTy { ft_arg, ft_res }` and does NOT use `TyConApp (->) [a, b]`. `ValueTy::Thunk(Box, Box)` is that binary shape and holds the "one argument, one result" invariant BY CONSTRUCTION; replacing it with `Con(_, Vec)` would let `Con("->", [a])` or a three-argument arrow exist. So the fix is the PREFIX SPELLING only: register `(->)` (kind arity 2) and let the parser produce the existing binary `TFunc`/`Thunk` from both spellings. `arrow_arity` is a wrong concept for the same reason — an arrow is always ONE arrow; "how many arguments" is the LENGTH of a chain of binary applications (`flatten_thunk`). The EVALUATION side already enforces unarity: `ValueInstr::ValueApply` carries one `arg: Option<usize>` and one `closure_slot`, so `f a b` is two applications — the IR was never part of this defect. | `TypeEnv::with_builtins().is_type_name("(->)")` → `false`; `f :: (->) Int Bool; f x = True; main = 1.0;` → `parse error: expected type expression, found ThinArrow`. GHC control: `ghc -XHaskell2010 -fno-code` on the same signature → compiles. | open — owner: rill-lang (parser + type registry) |
| OD-138 | **`class` is a Haskell 2010 reserved identifier (§2.4) and the declaration form of §4.3.1; rill knows only `typeclass`, which is not a Haskell word at all.** | `class Size0 a where { size0 :: a -> Int }` → `parse error: expected Eq, found KwWhere` (the lexer has only `"typeclass" => Tok::KwTypeclass`). | open — owner: rill-lang (lexer) |
| OD-139 | **`String` is a primitive leaf, not `type String = [Char]` (§6.1.2), and `Char` does not exist.** Consequence: `String` is not a synonym, so it can be used in an instance head where GHC answers `All instance types must be of the form (T t1 ... tn) where T is not a synonym` (`TypeSynonymInstances`). | `instance C String` compiles in rill; `ghc -XHaskell2010` on the same → `Illegal instance declaration for 'C String' … Perhaps you intended to use TypeSynonymInstances`. | open — owner: rill-lang (type registry) |
| OD-158 | **`[]`, `:` and `()` are ordinary module NAMES in rill, not the built-in syntax §3.7/§4.1.2 define, so a selective import removes the list and tuple constructors from a program that still writes list literals.** The Report is explicit that these forms «always denote the built-in type constructors … regardless of what is in scope» (§4.1.2), and GHC 9.10.3 agrees: `import Prelude (head, Int, Bool, Double)` followed by `x = head [1,2]` compiles (only a partial-function warning), because `[1,2]` IS `(:) 1 ((:) 2 [])` and neither `:` nor `[]` needed importing. rill instead resolves `[]` and `:` as value names of `RLC.base`, so a program that narrows its import loses them. | `import Prelude (cons) **TRACED 2026-12-07: the constructor's SHAPE is read from the wrong declaration.** `data Maybe = MyM Double; p = MyM 1.0` reports `` `constructor `MyM`` is applied to more arguments than its type takes: `Maybe` is not a function``. Traced: `constructor_owner_of("MyM")` correctly answers `Some(("Maybe", 9))`, but `sum_ctor_scheme_from` then calls `sum_ctor_payload_from(ctx, "Maybe", "MyM", 9)`, which asks `data_of("Maybe", 9)` — and THAT resolves the TYPE name in module 9's scope, giving the PRELUDE's `Maybe` (`Nothing`, `Just`), where `MyM` does not exist, so the payload is empty and the scheme has zero parameters. Measured on the base environment: only module 4 declares `Maybe`, as `Sum(2)`. The fix is to read the shape from the declaration that OWNS the constructor — `data_of_owned(sum_name, owner)` — rather than by re-resolving the type name. Two refactors landed first and are neutral on the gate: `newtype_info_from`/`newtype_field_vty_from`/`newtype_of_ctor_from` resolve through the READER scope instead of a flat module-id scan.
probe = cons 1.0 [];` → `unknown identifier `[]``; `import Prelude (head)
probe = head [1.0];` → `cannot unify value type [a] -> [a] with [a]` (the constructor is missing, so `[1.0]` does not become a list). Control: the same programs with NO selective import compile, and GHC accepts the selective-import form. | open — owner: rill-lang (parser + registry). The fix is to make `[]`, `:` and `()` built-in syntax that never depends on scope, which is a compiler-wide change (desugar, inference, lowering all currently NAME them). **Deliberately deferred** by the user: unrelated to the current defect set, and touching the whole compiler. |
| OD-159 | **A body inlined from another module resolves its free names in the CALLER's scope instead of its OWN (§5.5.2/§5.5.3), so narrowing an import breaks every Prelude body that calls a helper.** §5.5.3 makes this explicit: a module must be closed, but «entities that the compiler requires for type checking … need not be imported if they are not mentioned by name», and an inlining site is famously NOT a scope. `Expr::Ref` already carries an `owner` for exactly this reason (see the comment at `lower.rs` `lookup`), and inference was fixed for the SCHEME lookup (`declaring_module_visible_from`), but LOWERING still resolves a body's constructors and helpers through the program's own imports. | `import Prelude (head)
probe = head [1.0];` → `unknown identifier cons` (head's body is `cons`-based). After the scheme fix the message becomes `cannot unify [a] -> [a] with [a]`, i.e. the constructor itself is now missing — the same defect one layer down. GHC accepts both forms. | open — owner: rill-lang (lowering). Deferred with OD-158: both are consequences of "names are scoped by the module that USES them rather than the module that DECLARES them", and fixing either in isolation leaves the other blocking. |
| OD-163 | **Fifty-one of §9's Prelude names are ABSENT from rill, so the Prelude is not Haskell 2010's Prelude.** Measured by referencing each name as a VALUE from a program (`probe = <name>;`) and requiring a compile: all 51 fail. The list is the whole `PreludeList` remainder plus the `Prelude` footer — `$`, `=<<`, `$!`, `!!`, `^^`, `concatMap`, `concat`, `unwords`, `splitAt`, `replicate`, `cycle`, `foldr`, `foldr1`, `scanl`, `scanr`, `last`, `init`, `null`, `zip`, `zip3`, `zipWith`, `unzip`, `lookup`, `lines`, `words`, `unlines`, `and`, `or`, `any`, `all`, `elem`, `notElem`, `sum`, `product`, `maximum`, `minimum`, `takeWhile`, `dropWhile`, `span`, `break`, `mapM`, `sequence`, `maybe`, `either`, `curry`, `uncurry`, `until`, `asTypeOf`, `error`, `undefined`, `seq`. rill does have `map`, `filter`, `foldl`, `head`, `tail`, `length`, `cons`, `concat_map` (non-standard spelling, see OD-164), `append_list`, `concat_string`. | `probe = null;` → `unknown identifier null`; same for all 51. Control: `probe = map;` compiles. | open — owner: rill-lang (prelude surface). Under AGENTS.md ("a missing construct needed to implement the task is part of the task") these are not optional: §9 defines them, `Data.List` only generalises some of them (`genericLength` etc.), and no test can pin §9 conformance while they are absent. |
| OD-164 | **Four names rill exports are NON-STANDARD spellings of operations §9 spells differently, and the standard spelling is missing.** `concat_map` ≈ `concatMap` (§9.1 `PreludeList`), `append_list` ≈ `(++)`, `concat_string` ≈ `(++)` on `[Char]`, `cons` ≈ `(:)` (§3.7 built-in syntax). Recorded because the rule added to `AGENTS.md` this session makes a misspelled standard name a defect, not an "ext=rill extension": the rill spelling may exist as an alias but may never be the only name. | `:i concatMap` → `Not in scope: 'concatMap'` in GHC; rill has `concat_map` only. GHC `(++)`/`(:)` exist and rill carries the operations under `append_list`/`cons` in `PRELUDE_REEXPORTS`, which makes those names collide with a program's own definition where the standard would not. | open — owner: rill-lang (prelude surface). `append_list`/`concat_string` are the monomorphic bodies `(++)` desugars to and should become non-exported helpers; `cons` is `(:)`'s implementation. |
| OD-177 | **`deriving Show` produces NO instance: `Show` is not a derivable class in rill at all.** `data B = B Double deriving Show; show (B 1.0)` is refused with `no instance of 'Show' for type 'B'`, while `Eq`/`Ord` derive correctly from the same clause. GHC 9.10.3 accepts it (§11.2 derives `Show` for any `data`, and §11.1 lets a lone class be written without parentheses). The generator is `TypeEnv::derived_bodies`, whose FIRST line is `if !matches!(class, "Eq" \| "Ord") { return HashMap::new(); }` — so a `Show` clause is parsed, recorded, and then silently produces an EMPTY body map: the instance exists with no methods, and every `show` on the type is unresolvable. `derivable_classes_for` does return `Show` when the clause asks for it, so the defect is one gate below, in the body generator. | Measured via `compile` (so `main` is exported and its body IS lowered; an unexported declaration gets no track and would have passed VACUOUSLY — that is the trap in this area): — `data B = B Double deriving Show; show (B 1.0)` → `no instance of 'Show' for type 'B'` — the same for a NULLARY `data B = A \| C deriving Show`, for an `Int` field, and for two fields: the class never derives, whatever the shape — `deriving (Show)`, `deriving Show`, `deriving (Show, Eq)` and `deriving (Eq, Show)` all fail IDENTICALLY, so the parenthesised/single-class spellings and clause order are not the variable — `data B = B Double deriving Eq; B 1.0 == B 1.0` → OK, and a hand-written `instance Show B where { show (B x) = show x; }` → OK, so `Show` itself and the dispatch path work; only the DERIVER omits it — GHC 9.10.3 compiles `data B = B Double deriving Show; print (B 1.0)` (measured). `data B = B Double` with NO clause + `==` IS correctly refused (`No instance for 'Eq B'` on GHC too), so the absence of an automatic derivation is not a defect. | open — owner: rill-lang (types/ty.rs: `derived_bodies` + `generated_eq_ord_body`). `Show`'s derived body is a real template over the constructor names and each field (`show (B x) = show x`, GHC's `showsPrec` form), so this is a generator to WRITE, not a flag to flip. |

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

| OD-170 | **`Real Rational` is absent, so the superclass chain of `Fractional` stops there.** §9.5 declares `instance Real Rational` (Report §9.5 lists `Real` for `Int`, `Integer`, `Float`, `Double`, and `Data.Ratio` adds `Ratio a`). rill declares `instance Real Int`/`instance Real Integer` only, so `Real (Ratio a)` has no instance and every supersclass demand of `Fractional`/`RealFrac` over a `Ratio` cannot be discharged. MEASURED: an empty `Real` instance has no `toRational` body, so it is blocked on the same missing bodies. | `toRational (1 % 2)`, `realToFrac` over a `Ratio`; not covered by any gate test because the whole tower is unreachable. | open — owner: rill-lang (Prelude + `Data.Ratio`). Blocked on the `Real` bodies: without `toRational` a `Real` instance cannot be built for ANY type. |
