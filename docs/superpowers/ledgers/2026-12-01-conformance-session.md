# Haskell 2010 conformance — session ledger, 2026-12-01

Branch: `feature/rill-lang-haskell2010-conformance`
Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --tests`

## Result

| | before | after |
|---|---|---|
| failing tests | 21 | **20** |
| regressions | — | **0** |
| completeness (`Running` == `test result:`) | 56/56 | 56/56 |
| tree | — | clean |

The one fixed test: `array_immutable::q1_user_ix_instances_drive_both_reads_and_construction`.

Regressions are judged by the failing-name SET (`comm -13` against a saved
baseline), never by counts. The final state was re-run a second time and was
identical.

## Commits in this session

The gate started this session at 25 failing and ended at 20.

```
8b2a6ff feat(rill-lang): FragmentBody::Builtin — a body can be a compiler primitive
90d7527 fix(rill-lang): the class variable is solved from the SIGNATURE at every arity
4bdb92c fix(rill-lang): an inlined constrained definition supplies the dictionary contract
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

## Still open in this area — NOT OD-154

**Slots are built ahead of every body, which is a cycle.** A slot is how a method
body is CHOSEN, so it cannot be built before the bodies it chooses between.
GHC never does this: `$fIxTuple2 = \@a @b $dC_a $dC1 -> …` is a FUNCTION of its
element dictionaries, computed where it is demanded. rill materialises the whole
table first. In practice this is survivable while the cascade above is fixed, but
it remains the structural divergence and is the next thing to look at.
