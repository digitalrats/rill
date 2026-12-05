# Haskell 2010 conformance — session ledger, 2026-12-01

Branch: `feature/rill-lang-haskell2010-conformance`
Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --tests`

## Result

| | start | OD-154 | buffers | literals | **now** |
|---|---|---|---|---|---|
| failing tests | 21 | 20 | 17 | 14 | **12** |
| regressions | — | **0** | **0** | **0** | **0** |
| completeness | 56/56 | 56/56 | 56/56 | 56/56 | 56/56 |
| tree | — | clean | clean | clean | clean |

Fixed tests (7):

* `array_immutable::q1_user_ix_instances_drive_both_reads_and_construction`
  — the OD-154 cascade below;
* `lower::tests::gain_lowers_to_const_and_mul`,
  `types::infer::tests::gain_is_1_to_1`,
  `types::infer::tests::scalar_param_broadcasts_to_buffer`
  — the buffer scalar-operand defect below.

Regressions are judged by the failing-name SET (`comm -13` against a saved
baseline), never by counts. The final state was re-run a second time and was
identical.

## Commits in this session

The gate started this session at 25 failing and ended at 20.

```
8b2a6ff feat(rill-lang): FragmentBody::Builtin — a body can be a compiler primitive
90d7527 fix(rill-lang): the class variable is solved from the SIGNATURE at every arity
4bdb92c fix(rill-lang): an inlined constrained definition supplies the dictionary contract
9ad5240 fix(rill-lang): a scalar operand of `bufferMul` is the buffer's ELEMENT, not the buffer
```

Plus the measurement commits that record WHY each rejected approach fails, so no
later pass repeats them:

```
b8acc6d docs: OD-154/OD-155 — the instance body CONSUMES a dictionary, it never selects one
635e975 docs: three candidate fixes measured and refuted
3b3f9e7 docs: the linkage lives in DictPlan and dies at DictDesc
3e8089c docs: the global instance lookup WORKS; the refusal is `methods: []`
b96f530 docs: building slots up front is the defect, and it cascades
e049336 docs: the inline path's arguments are bound; what is missing is the type LINK
eb19c20 docs: root cause is a cascade that starts at `Eq:Idx`'s `/=`
0d5311f docs: OD-154 CLOSED
```

### Also in this session, before the OD-154 work

* `SlotKind` removed — it had ONE variant (`Body`), was compared against itself,
  and its only reader discarded it (`let _ = slot`). Kernels had already become
  `Decl::Builtin` + `ValueInstr::ValueBuiltin`, which never travels through a
  slot, so the tag carried no information.
* `FragmentBody::Builtin` added — `FragmentBody`'s own doc claimed two shapes and
  implemented one. A body can now be a compiler primitive, executed through the
  same `exec_value_call_builtin` a `BuiltinCallable` uses, so there is one
  callable shape instead of two. Nothing CREATES such a fragment yet.

## The defect that was closed (OD-154)

A two-level cascade, measured rather than inferred:

```
class Ord i => Ix i          =>  Ix:Idx needs Ord:Idx
                                 Ord:Idx needs Eq:Idx
Eq:Idx   `==` compiles
Eq:Idx   `/=` FAILS          ("the argument type is not concrete")
Ord:Idx  SKIPPED             ("`Eq Idx` would dangle")
Ix:Idx   SKIPPED             ("`Ord Idx` would dangle") — never entered its slot loop
```

Every downstream symptom in the register — `dict_for` finding a descriptor with
`methods=[]`, `slot not a fragment`, the inline path having no dictionary — was
this ONE failure propagating.

### The two fixes

1. **Inside a dictionary slot, a CONCRETE operand names its own instance.** The
   span-keyed record is what is unreliable inside a slot (one AST is shared by
   every instantiation of a derived instance); the operand's TYPE is not,
   because a slot is compiled under `plan.ty`. `Eq`'s default
   `(/=) = \x -> \y -> if x == y then False else True` reached `x == y` with
   `arg_vty = Idx` and was refused only because the slot rule returned `None`
   unconditionally.

2. **Outside a slot with nothing recorded, the ENCLOSING DEFINITION'S context is
   the answer.** `checkedOffset :: Ix i => Tuple2 i i -> i -> Int` is a
   constrained definition that lowering INLINES; at `inRange b ix` inside it
   there is no slot, no span record and no operand type — measured
   `inslot=false current_slot=None operand=None sel_count=0` — while
   `inlining_def` already says `{"Ix": Idx}`. That is the same fact a slot gets
   from `plan.ty`.

### Verification (not just the failing test)

* repro plan is `Eq:Idx, Ord:Idx, Ix:Idx`; every `Ix:Idx` method compiles
  (`range`, `index`, `inRange`, `rangeSize` all OK);
* the NESTED form also plans and compiles —
  `Eq:Tuple2 Idx Idx, Ord:Tuple2 Idx Idx, Ix:Tuple2 Idx Idx` — so this is a
  mechanism, not a patch shaped to one test.

## Measured, refuted, and recorded so nobody repeats them

Each of these was implemented, measured, and REVERTED. The reason is in OD-154.

| Approach | Result |
|---|---|
| Widen `GivenVar::witness_of` to `vty_mentions_tyvar` | GIVEN path starts firing, but 3 regressions and the call still unresolved |
| Re-solve the class variable from the signature before asking the given | returns `Idx` at a top-level call, `None` at the site that matters |
| `cv_subst := arg_vty` (make `i := (Idx,Idx)`) | moved the failure into `Data.Array`, added `cannot unify Idx with (Idx,Idx)` |
| Add `ty`/`class_var` to `DictDesc` | +262 lines, gate unchanged: on the inline path there is no slot to read them from |
| Apply `inlining_def` at the three `scope.insert` sites and the pattern binder | compiles, gate unchanged: the decision is made before those scopes exist |

**`any_instance_of` is sound and is not the problem.** Measured:
`Ix Idx` = true, `Ix Tuple2` = true, `Ix Tuple2 Idx Idx` = false — the last
because NO module declares such an instance (the registry holds
`Ix (Tuple2 a b)` under the HEAD `Tuple2`). An earlier attempt to look that
spelling up was searching for something that does not exist.

## The second defect closed: a buffer is not a number

`bufferMul :: FixedBuffer Double -> FixedBuffer Double -> FixedBuffer Double`
accepts a SCALAR second operand — lowering's `buffer_operand` fills the block with
it. The checker typed that literal against the BUFFER instead of its element, so
it acquired a `Fractional (FixedBuffer Double)` demand:

```
bufferMul (sine …) 0.5        -> no instance of `Fractional` for `FixedBuffer Double`
bufferMul (sine …) (sine …)   -> OK
```

No such instance exists and none must. A buffer is not a `Num`: `(+) :: a -> a ->
a` promises a FRESH value, while whole-block arithmetic writes in place — which is
exactly why the operations have names (`bufferAdd`/`bufferSub`/`bufferMul`/
`bufferDiv`). `class Buffer b` survives only as a MARKER over `FixedBuffer a` and
`Tape a`, for the FFI boundary's "is this a block of samples" question.

Fixed by typing a literal at a `BufferConstant` position as the parameter's
ELEMENT when the parameter is a buffer.

Three TESTS were rewritten, not weakened: they used `sine … * 0.5`, the operator
form that only existed while buffers had a `Num` instance. They now spell the same
scalar broadcast the new way, `bufferMul (sine …) 0.5`; the assertions are
unchanged.

## Still open in this area — NOT OD-154

**Slots are built ahead of every body, which is a cycle.** A slot is how a method
body is CHOSEN, so it cannot be built before the bodies it chooses between.
GHC never does this: `$fIxTuple2 = \@a @b $dC_a $dC1 -> …` is a FUNCTION of its
element dictionaries, computed where it is demanded. rill materialises the whole
table first. In practice this is survivable while the cascade above is fixed, but
it remains the structural divergence and is the next thing to look at.

## The 17 remaining failures, grouped

| group | tests | measured cause |
|---|---|---|
| `Array` structural comparison | 3 | `recursive class method `<` for type `Array``; the derived `Eq`/`Ord` body compares `assocs` and re-enters itself. Same SHAPE as OD-154, different class. |
| `Arrow` / `Ratio` | 2 | value-track fault at run time; for `Ratio`, a class-method demand inside a kernel argument |
| `collect_ref_names` | 1 | `the kernel itself is not a name: {"h", "__gcd"}` — `__gcd` is collected as a free name |
| assorted | 11 | user `data Tuple2` vs builtin constructors (2), `fromInteger` at an unknown expectation, β-reduction not taken, nested region reaching an outer cell, `Multiple declarations of `probe`` (the TEST itself is malformed), `unknown identifier g`, and three run-time value-track faults |

None of these is a regression from this session: every one of the 17 was already
failing in the earliest saved baseline.

**Next target:** the `Array` group — 3 tests, one cause, and the same shape as the
cascade just fixed.

## Second half of the session — literals, constructors, defaulting

Four more defects closed, all measured against GHC 9.10.3 first.

### `Ord`'s anchors are the Report's, and `(<)` is not one

§6.3.2 names two legal anchors: a type-specific `compare`, or `==` and `<=`.
`(<)` is neither. Measured: an instance supplying ONLY `(<)` makes GHC generate
`$ccompare = … case $ccompare of …` — `compare` calling itself — and the program
LOOPS (exit 124). The defaults now follow the Report verbatim, `Ord Double` is a
total order (`compare nan nan` = `GT`, as GHC), and `Ord (Array i e)` anchors on
`compare`.

### Nothing emits an unlifted value except its own literal, in pair with its constructor

`length :: [a] -> Int` returned the bare `Int#` word; a control parameter
(`?gain`) stored a bare `Double#` and was then multiplied by `4.0` through a
tolerant operand reader. Both now build `I#` / `D#`, and every conversion arm
(`fromInteger` → `Int`/`Double`, `__integer_tag`, `__integer_magnitude_bytes`,
`Rational` → `Double`) does the same. The tests that PINNED the bare spelling
were rewritten to assert the VALUE through helpers that read either form —
they now say nothing about the representation, which is the property they are
about.

### A literal specialises only on a PROVEN type

`lower_integer_literal` branched on `expected.unwrap_or(Integer)`, so an ABSENT
target became the value `Integer` and took the `Integer` arm — returning the `IS`
payload as the RESULT and skipping the conversion. Measured: every literal of
`listArray ((0,0),(2,2)) [1.0]` arrived with `expected = None` (34 of 34, all
`branch=IS-direct target=Integer`). Now only `Int` and `Double` specialise, and
both require a PROVEN type; everything else — `Integer` included — is the `Num`
path, which is exactly where GHC specialises.

### Defaulting is the APPLICATION's decision

An absent expectation at a result-directed method was an error in TWO places for
a program GHC accepts (`show (fromInteger 5 + fromInteger 6)` prints `11` via
`$fNumInteger`). §4.3.4 applies where the constraint is AMBIGUOUS — a property of
the use, not of the fact that the type was typed — so inference now leaves the
variable open and lowering takes the first default candidate.

A TEST WAS WRONG and is corrected: `stage_3_fires_only_where_the_variable_is_ambiguous`
asserted that `print ((k + 0) :: Int)` for a user class `K` must be REJECTED. GHC
answers `1` — the annotation FIXES `a := Int`, so there is no ambiguity. The test
confused "a user class cannot DEFAULT" with "a user class cannot be USED"; it now
pins both halves, measured.

## What the `Array` group actually is

Measured in `build_dict_descriptors`:

```
Eq Array  plan_methods = ["==", "/="]
          (==) compiles                  -> Fragment{64}
          (/=)  FAILS: cannot resolve `==` of `Eq`
          -> methods = [Fragment{64}], method_names = ["==", "/="]
```

ONE slot for TWO methods. `(/=)` is `class Eq`'s DEFAULT, and its `x == y` asks
for `Eq (Array i e)` — the dictionary being built. That is the "slots are built
before bodies, which is a cycle" note, with a concrete victim. Its consequence is
measured too: the truncated descriptor makes `assocs a == assocs b` run
`__eq_integer` on a TWO-FIELD `Tuple2`.

The TYPE is right, the planner's keys are right, only the slot list is short. The
fix is §3.7 stages 4–5 (the dictionary as a value built where it is demanded), not
a local edit.

### Same root, measured separately

`at a i = a ! i; g = at` reports `` Ambiguous type variable: `a` `` where GHC
names the INDEX (`Ambiguous type variable 'i0' arising from a use of 'at'`). Both
this and the truncated `Eq Array` choose a CONTAINER where a component or a
structure is meant.

## The 14 remaining failures

| group | tests | measured cause |
|---|---|---|
| `Array` structural comparison | 2 | `Eq Array` carries one slot for two methods, above |
| `instance_selection` | 1 | `Array head-keyed Eq` verdict |
| `defaulting_requires_numeric` | 1 | names the container, not the index |
| `Arrow`/`Ratio` | 2 | value-track fault; a class-method demand in a kernel argument |
| assorted | 8 | user `data Tuple2` vs builtin constructors (2), β-reduction not taken, nested region reaching an outer cell, `Multiple declarations of probe`, three run-time value-track faults |

No regression occurred at any point in this session: each gate run was compared by
the failing-name SET against the previous baseline (`comm -13`).

## Third pass — the operand's expectation, and the ambiguity message

Two more closed, both from OD-156: a container or a DEFAULT chosen where the
context already determines the value.

### An expected result fixes a bare-class-var method's OPERANDS

`(+) :: a -> a -> a` has the class variable AS its result, so an expected
`Double` fixes every operand. Measured at one site:
`rec=None expected=Some(Double)` — the expectation was there, but with no recorded
selection the operand fell through to `lower_value`, so `g 0`
(`g :: Num b => Int -> b`) was compiled with `b := Integer`. The sum then became
`Integer + Double` and faulted at RUN time where GHC answers `3.5`.

Fixed by deriving the selector's expectation from the call's own result before any
operand is lowered. Both `g 0 + 2.5` and `2.5 + g 0` answer (`3491dcb`).

### The ambiguity message names the definition and prints its SCHEME

`at a i = a ! i; g = at` now says which definition and shows the shape, as GHC
does (`Ambiguous type variable 'i0' arising from a use of 'at'` plus
`Relevant bindings include g :: Array i0 e -> i0 -> e`).

Two measured mistakes on the way, both recorded in the code:

* the lookup read `ctx.residual`, which the stage had already EMPTIED into
  `classes` — it answered `None` while the demand carried `Some("at")`;
* seeding the printing with the ambiguous id seeded the FRESH instantiation
  (`Var(13)`), which occurs nowhere in `at`'s scheme; the seed must be the
  scheme's own constrained variable (`at`'s `[("Ix", 8)]`).

And the finding that redirected the fix: `Subst::rigid_name` — where a SIGNATURE
records its letters — is EMPTY for `at`, which has no `::`. Its `a`/`i` are TERM
parameters, so no source letter exists to preserve; a lone variable always prints
as `a` because the generator starts there for a one-element map.

A TEST WAS WRONG here too: it compiled `at a i = a ! i;` as the declarations and
asked for the expression `g` (`unknown identifier g`). The program GHC refuses is
the DECLARATION `g = at` (`3f99fe3`).

### OD-156 status

| part | state |
|---|---|
| (a) `g 0 + 2.5` → `Num Integer` | **closed**, `3491dcb` |
| (b) `Eq (Array i e)` — one slot for two methods | open — §3.7 stages 4–5 |
| (c) `g = at` naming/`from` | **closed**, `3f99fe3` |
| (d) defaulting taken by inference | **closed**, `906f205` |

## The 12 remaining failures

| group | tests | measured cause |
|---|---|---|
| `Array` structural comparison | 2 | `Eq Array` carries one slot for two methods (OD-154, the `Array` instance) |
| `instance_selection` | 1 | `Array head-keyed Eq` verdict |
| `Arrow` / `Ratio` | 2 | value-track fault; a class-method demand in a kernel argument |
| `Tuple2` as a name | 2 | a user `data Tuple2` collides with the builtin constructors |
| assorted | 5 | `unconstrained_defs_do_not_register_as_constrained`; β-reduction not taken; a nested region reaching an outer cell; `Multiple declarations of probe` (the TEST is malformed); one run-time value-track fault |

Every gate run in the session was compared by the failing-name SET (`comm -13`)
against the previous baseline; no regression was introduced at any point.
