# Open conformance defects — `rill-lang`

Every row here is a **bug**, not a design choice. The standard is
**Haskell 2010 + the GHC Prelude**, measured on GHC 9.10.3 with the single flag
`-XHaskell2010` and nothing else. A row is closed only by a measurement that
shows the behaviour now matches; "documented" is not a status.

Owner: `rill-lang`. Reference implementation check:

```bash
ghc -XHaskell2010 -fno-code FILE.hs      # the ONLY flag set
ghc -XHaskell2010 -fno-code -ddump-deriv -dsuppress-all FILE.hs
```

## §4.3.2 — instance heads that the standard forbids

Haskell 2010 requires an instance head to be

```text
    (T a1 … an)
```

where `T` is a type constructor that is **not a synonym**, and `a1 … an` are
**distinct type variables**. Measured, `-XHaskell2010` only:

| head | standard | error GHC gives |
|---|---|---|
| `M0 Int`, `M0 ()`, `M0 [a]`, `M0 (a, b)`, `M0 (a -> b)`, `M0 (Maybe a)` | accept | — |
| `M1 Maybe`, `M1 (ST s)`, `M1 (Either a)` | accept | — |
| `M0 (a, b, c)`, `M0 (Ratio a)` | accept | — |
| `M0 [Int]`, `M0 (Maybe Int)`, `M0 (FixedBuffer Double)` | **reject** | `All instance types must be of the form (T a1 ... an) where a1 ... an are distinct type variables` (`FlexibleInstances`) |
| `M1 ((,) Int)` | **reject** | same |
| `M0 String` | **reject** | `All instance types must be of the form (T t1 ... tn) where T is not a synonym` (`TypeSynonymInstances`) |
| `M0 (a, a)`, `M0 (a -> a)`, `M0 (Int -> b)` | **reject** | variables must be distinct |
| `M0 a`, `M0 (f a)` | **reject** | `All instance types must be of the form (T a1 ... an)` |

`TypeEnv::check_instance_head` now enforces all of the above. The defects below
are the **consequences**: code and tests that still rely on the forbidden forms.
None of them may be closed by relaxing the checker.

### D-1 — dispatch relies on CONCRETE arguments in a head

`instance Ix (Tuple2 Int Int)`, `instance Pick (Int, Int)`,
`instance C (Int, Int)`, `instance Size (Int, Int)`,
`instance ProbeIx (Int, Int)`, `instance KindsF Tuple2 Int`.

Reproduction:

```
> typeclass Size a where { size :: a -> Int; }
> instance Size (Int, Int) where { size _ = 0; }
type error: illegal instance declaration for `Size (Int, Int)`: `Int` is not a
type variable, and a head must have the form `T a1 … an` with distinct variable
arguments (Haskell 2010 §4.3.2)
```

GHC rejects the same source. The legal form is a head over variables —
`instance Size (a, b)` — with the element choice made by the *call site*, or a
`newtype`/`data` wrapper declared for the specialisation. Note the standard's own
`Ix` for pairs is `instance (Ix a, Ix b) => Ix (a, b)`, which rill already had
(`61220a9`) before the monomorphic form returned.

Failing tests: `dispatch_still_uses_the_head_name_for_bare_constructor_instances`,
`dispatch_selects_the_class_var_argument_when_it_is_not_first`,
`dispatch_solves_class_var_from_pair_shaped_index`,
`dispatch_nullary_method_ref_with_applied_head`,
`instance_heads_register_under_distinct_full_type_keys`,
`resolve_method_uses_the_full_applied_type_as_key`,
`a_dictionary_and_its_instance_agree_on_the_type`,
`call_site_specializes_the_body_to_the_index_instance`,
`q1_user_ix_instances_keep_reads_working_but_array_construction_faults`,
`tuple_constructor_syntax_is_available`,
`method_values::fold_with_a_method_value`,
`constrained_def_can_call_another_constrained_def`,
`constrained_def_registers_without_eager_body_inference`,
`every_call_site_specializes_independently`,
`non_instanced_index_type_is_a_compile_error`,
`partial_application_specializes_and_applies_later`,
`recursive_constrained_def_is_a_compile_error`,
`self_recursion_through_a_where_binding_is_a_compile_error`,
`specialized_body_result_must_match_the_signature`,
`where_block_of_a_constrained_def_is_in_scope`.

### D-2 — a head headed by a VARIABLE

`instance Probe f`, `instance C a`, `instance C (f a)`.

Reproduction:

```
> class Probe f
> instance Probe f
type error: illegal instance declaration for `Probe f`: a head's type
constructor may not be a type variable (Haskell 2010 §4.3.2)
```

GHC: `All instance types must be of the form (T a1 ... an)`. Two tests currently
assert that these forms are **legal** (`a_variable_headed_instance_kind_checks`,
`a_variable_head_bound_by_the_class_kind_passes`); those assertions encode
GHC2021 behaviour and must be inverted, not the checker relaxed.

### D-3 — a SYNONYM in the head

`instance A String` and `instance C Slf`.

Reproduction: GHC answers `All instance types must be of the form (T t1 ... tn)
where T is not a synonym` with the hint `Perhaps you intended to use
TypeSynonymInstances`. Failing test: `a_synonym_is_transparent_in_an_instance_head`.

### D-4 — a head left PARTIALLY APPLIED

`instance KindsF Tuple2 Int` / an applied head that still leaves arguments.

Reproduction: `illegal instance declaration for `KindsF Tuple2 Int`: `Int` is not
a type variable`. Failing test: `a_partially_applied_head_has_the_remaining_kind`.
(The kind arithmetic itself — `Kind::of_arity` minus the applied count — is
correct; only the syntactic legality of the head is in question.)

### D-5 — a POLYMORPHIC head is not found by a concrete query

This is a real dispatch defect, not a test that encodes the wrong thing.

Reproduction:

```
TypeEnv::with_builtins()
  .instance_of("Buffer", "FixedBuffer Double", prelude)  ==  None
```

The prelude now declares the standard's legal form
`instance Buffer (FixedBuffer a)`, registered under the key `FixedBuffer`
(a partial head keys by its constructor). A query for the concrete
`FixedBuffer Double` must reach it by unification — the same step that currently
finds `instance Num (FixedBuffer a)` for a `FixedBuffer Double` expression only
through a head-name fallback. Failing tests:
`signal_prelude_registers_fixedbuffer_and_buffer`,
`the_prelude_instances_name_the_legal_element`,
`buffer_is_a_numeric_subclass_and_reuses_the_operators`,
`a_nullary_method_inside_a_buffer_operand_still_resolves`,
`scalar_and_buffer_abs_both_have_an_instruction_now`,
`a_constrained_instance_is_reported_as_a_gap_not_a_broken_dictionary`.

## §4.1.2 — the arrow is a type constructor

### D-6 — **`(->)` does not exist as a type constructor** (deepest defect here)

Haskell 2010 §4.1.2 makes the arrow an ORDINARY type constructor, with `a -> b`
nothing but its infix spelling:

```text
gtycon → qtycon | () | [] | (->) | (,{,})
```

> A function type has the form `t1 -> t2`, which is **equivalent to the type
> `(->) t1 t2`**. Function arrows associate to the right.

Measured on GHC 9.10.3 with `-XHaskell2010` alone:

```text
:kind (->)   →  (->) :: * -> * -> *
:kind (,)    →  (,)  :: * -> * -> *
:kind ()     →  ()   :: *
f :: (->) Int Bool ; f x = True   →  compiles
```

So `(->)` has kind `* -> * -> *` exactly like `(,)`, is a legal head, and must be
nameable, importable and printable.

rill today has `TFunc(args, ret)` as a dedicated `TypeExpr`/`ValueTy` variant and
`(->)` is **not a name at all**:

```text
TypeEnv::with_builtins().is_type_name("(->)")   ==  false
TypeEnv::with_builtins().vty_of_name("(->)")    ==  None
TypeEnv::with_builtins().kind_of("(->)")        ==  None
```

Reproduction (fails at PARSE, before any typing):

```
> f :: (->) Int Bool; f x = True; main = 1.0;
parse error: expected type expression, found ThinArrow
```

Defects that follow:

* the prefix form cannot be written, so `(->)` cannot appear in a signature, an
  instance head, or an export list — §4.1.2 allows all three;
* `check_instance_head` sees a function head as a RENDERED STRING, not a
  constructor, which is why the distinctness rule for `(a -> a)` needs a separate
  `is_function_head` branch instead of falling out of the general rule;
* `render_builtin_type_sugar` special-cases `[]` and `Tuple2` only — the arrow is
  absent because it has no `TApp` form to render.

### The fix, and the trap it hides

`(->)` must be a registered type constructor of kind `* -> * -> *`, and
`a -> b` must desugar **in the parser** to its application — the same place
`[t]` becomes the list application and `(a, b)` becomes a tuple application.

**The trap, measured on GHC 9.10.3 (`:m +GHC.Core.TyCo.Rep; :i Type`):** GHC
does NOT represent a function as `TyConApp (->) [a, b]`. Its `Type` has a
SEPARATE, strictly BINARY constructor:

```text
data Type
  = TyVarTy Var
  | AppTy Type Type
  | TyConApp TyCon [KindOrType]                  -- n-ary, for type constructors
  | ForAllTy ForAllTyBinder Type
  | FunTy { ft_af, ft_mult, ft_arg :: Type, ft_res :: Type }   -- BINARY
  | LitTy TyLit | CastTy Type KindCoercion | CoercionTy Coercion
```

`FunTy arg res` has exactly two fields and can never hold a list. So `= Con(_, Vec)`
would DESTROY the invariant that a function type has exactly one argument and one
result: `Con` takes a `Vec`, and nothing stops `Con("->", [a])` or
`Con("->", [a, b, c])` from existing. rill's current `ValueTy::Thunk(Box, Box)`
holds that invariant by CONSTRUCTION, and replacing it with a `Con` would be a
regression disguised as uniformity.

The requirement therefore stands as: **`TFunc`/`Thunk` stay as the binary shape**
(the type-level twin of `FunTy`), while the PREFIX SPELLING `(->)` must be
nameable as a type constructor so that `f :: (->) Int Bool` parses, and the
parser must produce the binary shape from both spellings. The application-form
idea above was attempted on this branch and reverted after this measurement.

Also note what is NOT affected: the EVALUATION side already enforces unarity —
`ValueInstr::ValueApply` carries ONE `arg: Option<usize>` and one `closure_slot`,
so `f a b` is two applications. The IR was never part of this defect.

### D-7 — `String` is a primitive leaf, not `type String = [Char]`

Haskell 2010 §6.1.2: `type String = [Char]`. rill has `ValueTy::String` as a
built-in leaf and no `Char` at all, so `String` is not a synonym — hence the
synonym rule above is tested with a user-declared alias instead.

### D-8 — `class` is not a keyword; `typeclass` is

Haskell 2010 §2.4 lists `class` as a reserved identifier and §4.3.1 gives the
declaration form. Measured: `class Size0 a where { size0 :: a -> Int }` is a
parse error in rill (`expected Eq, found KwWhere`) because the lexer knows only
`typeclass`. `typeclass` is not a Haskell 2010 word at all.

## Current gate state (measured, this branch)

`cargo test -r -p rill-lang --features dsp --no-fail-fast`, failing sets compared
with `comm`, never counts:

| | count |
|---|---|
| baseline (`/tmp/opencode/base_now.txt`, before this work) | 25 |
| now | 53 |
| **closed by this work** | `the_prelude_loads_with_every_head_kind_checked` |
| **opened by this work** (all rows D-1 … D-5 above) | 29 |

Every one of the 29 is a consequence of enforcing §4.3.2: the checker now rejects
heads the standard rejects, and code/tests that relied on those heads surfaced.
That is the intended direction — the list above is the work queue, not a
regression report.

Also fixed and green:

* `rill-lang/tests/instance_head_haskell2010.rs` — 9 assertions, one per measured
  row of the §4.3.2 table (legal forms accepted, illegal forms rejected with the
  rule named);
* the parser now reads `Num a =>` without parentheses (§4.1.3: "The outer
  parentheses may be omitted when n = 1") and a full type expression as an
  instance head, so `(a, b)` is a legal pair head;
* the prelude's own heads are the standard's legal spellings:
  `instance Monoid [a]` (saturated) and `instance Functor []` (bare), plus
  `instance Num a => Num (FixedBuffer a)` instead of the
  `FlexibleInstances`-only `instance Num (FixedBuffer Double)`.

## How this list is kept honest

* Set comparison, never counts:
  `cargo test -r -p rill-lang --features dsp --no-fail-fast 2>&1 | grep -oE "^test [A-Za-z0-9_:]+ \.\.\. FAILED" | sed 's/^test //;s/ \.\.\. FAILED//' | sort -u`
  and `comm -13` against the baseline commit's list.
* Every claim above is a measurement on GHC 9.10.3 with `-XHaskell2010` alone.
  A "working form" found with any other flag set is not evidence.
