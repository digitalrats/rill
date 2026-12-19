# rill-lang: full rank-N polymorphism

Date: 2026-12-19
Status: accepted and implemented (Tasks 1-4 committed; see `docs/superpowers/plans/2026-12-19-rank-n.md`)
Branch: `feature/rill-lang-haskell2010-conformance`

## Context

The Haskell 2010 Report is normative for `rill-lang`; GHC 9.10.3 with
`RankNTypes` (and `NoImpredicativeTypes`, the default) is the measurement
reference. Rank-N polymorphism is the one extension the language needs so
that `runST :: (forall s. ST s a) -> a` is an ordinary function type rather
than a compiler special case, and so that user-written higher-rank
signatures (`(forall a. a -> a) -> ...`, `Int -> forall a. a -> a`) and
polymorphic values passed as arguments (`id`, `const 1`, lambdas, named
functions) all go through the same type-system rule.

Today `forall` parses and renders (`TypeExpr::TForall`), but the type
system does not represent it:

* `ValueTy` has no `Forall` variant. `conv` and the other `TypeExpr -> ValueTy`
  converters strip `TForall` without alpha-renaming, so nested foralls alias
  their outer variables and no higher-rank type survives into a scheme.
* `infer_apply_impl_scoped` contains a hand-written ST-only rank-2 branch:
  it detects a `TForall`-headed first parameter, binds a fresh `TyConVar` for
  `s`, clears `method_lifting`, checks `escapes_the_region` by looking for
  `STRef`/`STArray` heads, and uses `Ctx::region_runs` to refuse a region run
  by an enclosing `runST`. It rejects the lambda form specially and gives
  three ST-specific diagnostics.
* `Subst::rigid_name` records provenance for signature variables only to stop
  two *different* signature variables from being unified with each other.
  A signature variable may still be bound to a concrete type, so
  `f :: a -> a; f x = True` is ACCEPTED today (measured probe) and even
  rewrites the scheme to `Bool -> Bool`. GHC 9.10.3 rejects it: "`a` is a
  rigid type variable bound by the type signature for `f`".
* Passing `(forall a. a -> a) -> (Int, Double)` to `id` or `\x -> x` fails
  today ("cannot unify Int with Double"), and rank mismatch between
  `(forall a. a -> a) -> Int` and `(Int -> Int) -> Int` is not checked
  through a single rule.

The full design replaces the ST special case with a general representation,
rigidity rule, subsumption rule, and lowering erasure. `ST` is its first
client.

## Goals

- `ValueTy` represents polytypes: bound variables, per-binder class
  constraints, and a body (`ValueTy::Forall(Box<PolyTy>)`).
- General subsumption at every position where an expression is checked
  against a type: function arguments, lambda bodies, definition bodies,
  expression annotations, constructor fields, and `let`/signature checks.
  `forall` in result positions, nested arrows, data/newtype direct fields,
  and class contexts on nested foralls work through this one rule.
- Skolem (rigid) variables: a type variable bound by a signature or by a
  checked `forall` cannot be unified with a concrete type or another rigid
  variable. A variable bound by a skolemized `forall` cannot escape into a
  type variable created outside that `forall` (level/scope discipline), which
  subsumes the `ST` region-escape and nested-region checks.
- `runST` and `runSTArray` keep ordinary signatures
  (`(forall s. ST s a) -> a` and
  `(forall i e. (forall s. ST s (STArray s i e)) -> Array i e`) and are typed
  by the ordinary builtin-signature/application path. The ST-specific
  inference branch, `Ctx::region_runs`, and `escapes_the_region` are removed.
- Class constraints in nested foralls are checked by entailment
  (`forall a. Ord a => ...` satisfies `forall a. Eq a => ...`; the converse
  is rejected), with method calls inside a checked lambda resolved against
  the forall's given constraints.
- Lowering erases `Forall` at compile time. Rank-N applications are
  specialized by existing per-call-site inlining/monomorphization, so no
  runtime dictionary representation is introduced (see
  `docs/superpowers/GAPS.md` "Runtime typeclass dictionaries — NOT NEEDED").
- Every real divergence gets a RED test. Existing ST-specific diagnostic
  tests are updated intentionally to the general rigid-variable diagnostics
  (see Diagnostics).

## Non-goals

- No ImpredicativeTypes: a `forall` is rejected under a type constructor
  application (`[forall a. a -> a]`, `Maybe (forall a. a -> a)`,
  `(Int, forall a. a -> a)`, `[Int -> forall a. a -> a]`). See the
  Impredicativity rule.
- No runtime dictionary values or dictionary-passing IR. Static dispatch
  stays; constrained rank-N values must be statically specialized where they
  are used at concrete types (see Lowering). A constrained polymorphic value
  that escapes all static specialization is a compile-time error rather than
  a silently wrong code path.
- No change to Haskell 2010's `#` lexing rules; no source text gains `#`
  names or forall syntax beyond the `forall` TypeExpr that already exists.
- No change to the execution backend/machine instruction set; no arrays
  redesign in this task (the GHC-representation `Array`/`STArray` work and
  the `runSTArray` wrapper over `runST` + `unsafeFreezeSTArray` land with
  that task; until then `runSTArray` keeps its primitive lowering effect but
  loses its inference special case).
- No change to the Report's rank-1 type system for API-only constructors
  (ordinary ties and contexts stay rank-1 unless a `forall` is written).

## Design

### 1. Type representation

Add a boxed polytype variant to `ValueTy`:

```rust
pub struct PolyTy {
    pub vars: Vec<(TypeVarId, String)>,       // bound vars and their source names
    pub constraints: Vec<(String, TypeVarId)>, // class constraints over bound vars
    pub body: ValueTy,
}
// inside ValueTy:
Forall(Box<PolyTy>),
```

`Box<PolyTy>` keeps `size_of::<ValueTy>()` bounded (no AST size-ceiling test
applies to `ValueTy`, but the box avoids widening every `ValueTy` slot). The
binder list and constraints preserve the source binder names for diagnostics
(`s`, `a`, …).

Outer signature quantification remains `Scheme.vars` + `Scheme.constraints`
(`forall a b. C a => T` at the top of a definition/method signature, with
implicit free variables treated as outer binders exactly as today). A
`ValueTy::Forall` node is produced only for a `forall` that appears *inside*
a type: in an argument or result position, directly under an arrow, as a
data/newtype field type, in an expression annotation, or in a type synonym
target that is used in one of those positions. Example:
`f :: (forall a. a -> a) -> (Int, Double)` gives
`Scheme.vars = []`, `ty = Thunk(Forall([(a,"a")], [], Thunk(Var a, Var a)), Thunk(Int, Double))`.
`runST :: (forall s. ST s a) -> a` gives a scheme with outer `a` (implicit)
and a parameter `Forall([(s,"s")], [], ST s a)`.

Conversion rules (one shared rule for every `TypeExpr -> ValueTy`
converter):

- `TForall(vars, inner)` inside a type allocates fresh `TypeVarId`s from the
  converter's supply, binds the names in a lexical overlay (saving and
  restoring any outer binding of the same spelling), converts `inner`, and
  wraps it in `Forall`. A `TConstrained(cs, body)` directly under that
  `TForall` produces the polytype's `constraints` (only constraints whose
  variable is one of this binder's own variables); the body is converted
  under the overlay. Outer constraints stay the scheme's context.
- The outer `TForall` prefix of a declaration/method signature is handler
  logic, not a `ValueTy::Forall`: `sig_func_parts` strips the prefix and the
  binder names are ordinary scheme variables (existing `vars` map), so a
  `forall a b. ...` signature can still be instantiated at a call site.
- All converters handle nested foralls and alpha-renaming:
  `conv`, `decl_sig_tys_conv`, `sig_ty_to_vty`, `builtin_sig_vty`,
  `type_expr_to_vty`, `instantiate_builtin_sig_vty` (replaced by the general
  scheme path), `data_field_vty_scoped`, `substitute_tyvars_in`,
  `freshen_placeholders`, `vty_of_expr_at_in`, and the FFI signature path
  (FFI signatures refuse forall types as today's FFI boundary cannot carry
  them). Alias expansion expands a synonym before conversion; expansion of a
  forall synonym in a type-constructor-argument position is rejected by the
  impredicativity rule below.
- **Constraints under nested foralls.** A `TConstrained(cs, body)` directly
  under `TForall(vars, ...)` contributes every constraint to that polytype's
  `PolyTy.constraints`, whether the constrained variable is one of this
  binder's own variables or an outer binder/scheme variable. When such a
  constraint names an outer variable, the dependent binder comes first in
  `PolyTy.vars` (dependency order: `forall a b. Eq a => ...` is already
  ordered; a source spelling that constrains an outer `a` under an inner
  `forall b` normalizes to `forall a b. Eq a => ...`, matching GHC's
  scoping). A `TConstrained` directly under an arrow or type application with
  no enclosing `forall` is not newly legalized; the parser already only
  produces contexts under `forall` or at a signature root.
- **Synonyms that expand to a forall at a definition-signature root.**
  `sig_func_parts` and the scheme builder expand a bare-name synonym before
  extracting the outer `forall` prefix, so `type Id = forall a. a -> a;
  f :: Id; f x = x` gives the same scheme (`vars = [a]`, `ty = a -> a`) as
  the spelled-out signature, and a constrained synonym (`type N = forall a.
  Num a => a -> a`) produces the same `Scheme.constraints` and given context
  (`is_constrained`). In argument/result/field/annotation/arrow positions the
  synonym still converts to `ValueTy::Forall` as a polytype (the expanded
  form is what validation sees).
- `ValueTy::Forall` arms are added to all structural operations:
  `Subst::resolve_value`, `value_instantiate`, `value_free_vars` (excludes
  bound variables), `contains_unresolved`, `value_contains_var`,
  `kind_rank` (new rank, documented), `is_concrete_vty` (`false`),
  `value_type_key` (`None`), `type_spelling_named` (`forall a. C a => …`),
  `is_comparable_vty` (`false`), `dicts.rs` type-identity helpers,
  `boundary::{BoundTy, export_ty, import_ty}` (new `Forall` boundary
  variant), and every `lower.rs`/`infer.rs`/`ty.rs` match that handles the
  data-type forms.

### 2. Rigidity, levels, and escape

`Subst` gains a scope ledger and rigid-variable metadata:

```rust
pub struct SkolemScope {
    pub mark: TypeVarId,                 // first id allocated inside this scope
    pub skolems: Vec<(TypeVarId, String, String)>, // id, name, context label
}
// inside Subst:
pub skolem_scopes: Vec<SkolemScope>,      // active checked-foralls, outermost first
pub skolem_name: HashMap<TypeVarId, (String, String)>, // id -> (name, context label)
```

`rigid_name` stays for signature variables `(definition, letter)`; a variable
is **rigid** if it is in `rigid_name` or `skolem_name`.

Level of a type variable id `v` is the number of active skolem scopes whose
`mark <= v`. Because ids are monotonic, this gives every meta variable its
creation depth: a meta created before a skolemization has a lower level than
the skolems created in it, and a meta created while checking a forall's body
has the same level as that scope's skolems. A signature rigid variable
created before any skolemization has level 0.

Unification rules (`unify_value` and every `value_map` insertion site):

- A rigid variable unifies only with itself (same id). A rigid
  `Var(v)` against a concrete or compound type is an error naming `v` as a
  rigid type variable and its provenance (signature definition or the
  checked `forall` context). Two distinct signature variables in the same
  signature keep the existing "cannot unify signature type variable …"
  wording so `signature_rigid_vars.rs` stays pinned. Two distinct rigid
  variables (e.g. nested `runST` regions) report a rigid-vs-rigid mismatch
  naming both and their forall contexts.
- A flexible meta variable `Var(v)` may bind to a type `T` only if `T`
  contains no free variable whose level exceeds level(`v`). A violation is
  the general **skolem escape** error: the rigid variable `s` bound by the
  expected `forall` would escape into the type of a variable from an outer
  scope. This one rule rejects `runST (do { r <- newSTRef 0; return r })`
  (the result meta gets bound to `STRef s0 Double`) while accepting `f id`
  (the meta created while instantiating `id`'s scheme is created inside the
  skolem scope, so level(`?x`) >= level(`a'`) and binding `?x := a'` is
  allowed) and `runST esc` for `esc :: ST s Int` (the instantiated scheme
  variable is created inside the scope; the result is `Int`).
- Higher-kinded rigid variables (`forall f. ...`, `TyConVar`/`TyConApp`
  heads) follow the same rules: binding a rigid head to a constructor or to
  another head variable is rejected; a flexible head binds to a rigid head
  only when the level check permits it.
- Union-find chains always keep the lower-id representative, so an outer
  meta representative can never be silently replaced by an inner one; the
  level check is applied on every binding (including compound `Con`/`Thunk`/
  `TyConApp` insertions), so nested escapes through later resolutions are
  caught at the binding that introduces the skolem.

Rigid signature variables must also be rejected when they bind to concrete
types inside a body: `f :: a -> a; f x = True` becomes a compile error
("`a` is a rigid type variable bound by the type signature for `f`"), and
`f x = 1` / `f x = x + 1.0` fail because the literal/operator demand a class
that the signature context does not supply. The `decl_scheme` of a signed
definition is built from the declared signature, never from a rigid variable
that got overwritten.

### 3. Skolemization, instantiation, and subsumption

One pair of operations, used by typing and type-level checks:

- **Skolemize** a resolved `Forall { vars, constraints, body }`:
  1. Record `mark` (next fresh id) and create one fresh rigid variable per
     binder, storing its source name and context label (the spelled type
     `forall a. ...` or `the type expected by the context: ...`).
  2. Substitute bound ids -> skolem ids in `body` and in constraints.
  3. Push a `SkolemScope` onto `Subst` and push `GivenVar`s for the
     substituted constraints onto `Ctx::given` (`id = Some(skolem_id)`,
     `ty = Var(skolem_id)`), saving the previous given list; record the
     current `ctx.residual.len()` as the scope's residual mark.
  4. Check the inner expression/type under this context.
  5. After checking, inspect the residuals created since the scope's mark
     (residuals from outer scopes are untouched):
     * a residual whose resolved class variable is a skolem of THIS scope
       (bare `Var`/`TyConVar`/`TyConApp` head) is checked for entailment by
       the givens currently active (this scope's constraints and any inner
       ones still open; superclass entailment through `env.entails`). If
       entailed, the residual is removed (the given discharges it);
       otherwise report the missing class at the rigid variable (same "no
       witness for `Class`" prefix, naming the rigid variable and adding
       "add `(Class a)` to the context of the expected polymorphic type").
     * a residual on a flexible meta is left in the store for the normal
       stages: the meta may be solved by a concrete type or defaulted (this
       is what makes `f g = (g 1, g 2.0)` at a rank-2 `Eq` parameter accept
       and default `g 1`'s instantiated class variable), and the level check
       still forbids binding it to an escaping skolem.
     * a residual on an outer rigid/skolem variable is left for the outer
       scope's own pop or the signed-declaration residual filtering.
     * a residual whose class variable resolved to a compound type
       mentioning a skolem of this scope is left to normal discharge, where
       stage 2 reports the rigid variable instead of choosing an instance.
  6. Pop the scope and restore givens. The level check has already rejected
     any escape; the inner expression's type is reported as the original
     `Forall` (so a checked lambda/value keeps its polymorphic type for
     later uses and for `value_tys`).

  This per-scope check supplements the existing residual machinery
  (`ctx.residual`, `saved_residual` filtering in `infer_decl_body`,
  `discharge_residuals`, `default_residuals`, `require_context_witness`,
  instance givens): outer signature/instance givens keep working unchanged,
  and skolem residuals never reach stage-2/3 defaulting. Method calls inside
  the body already consult `ctx.given` through `given_for_method_call`, so
  they dispatch under the forall's givens and record `ValueTy::Dict(class)`
  as today.
- **Instantiate** a `Forall` at a *use* (a polymorphic local/parameter,
  data-field projection, or a nested forall reached as a callee's result or
  instantiated actual type): allocate fresh flexible metas at the current
  level for the binders, substitute them into the body, and push the
  instantiated constraints as residuals for the normal discharge stages.
  Instantiating a nested forall creates metas created inside the active
  skolem scope, which is what allows `f id` and `runST esc` while the level
  check still rejects real escapes.

Application rules (`infer_expr_expected`, `apply_args_curried`,
`apply_one`, `check_def_call_args`, `infer_apply_expr`,
`infer_apply_impl_scoped`, constructors, annotations, body checks):

1. **Expected type is `Forall`**: type the expression by skolemizing the
   expected forall and calling `infer_expr_expected(expr, Some(body'))`.
   After inference, check the resulting type against `body'` (type-level
   `check_type_against`, which instantiates a resulting `Forall` before
   unifying), then run the residual-entailment check. Return
   `ArrowTy::value(Forall(original))`. This single hook covers lambda
   arguments to rank-2 parameters, `(e :: forall a. ...)`, result-position
   forall bodies, constructor fields, and builtin `runST`/`runSTArray`
   arguments.
2. **Callee type is `Forall`** (a local `g : forall a. a -> a`, a field
   projection, or a curried result): instantiate it with fresh metas before
   reading the arrow spine; repeat if the result is again `Forall`.
   `g 1`, `g 2.0`, `(f 1) 2`, and `f 1 2` where
   `f :: Int -> forall a. a -> a` therefore instantiate per use.
3. **Actual type is `Forall`, expected is not**: instantiate the actual
   forall with fresh metas and discharge its constraints before unifying
   (`check_type_against`).
4. **Both `Forall`**: `unify_value`'s `Forall` arm performs alpha-equivalence
   (binder count, constraint sets, bodies unified with bound variables
   renamed to paired placeholders); directional subsumption goes through
   skolemization instead.
5. **Class contexts on foralls**: when checking actual `forall a. Ord a =>
   ...` against expected `forall a. Eq a => ...`, the expected skolem gives
   `Eq a'`; the actual is instantiated and its `Ord a'` residual is checked
   for entailment against `Eq a'` and fails ("no witness for `Ord`"). The
   reverse (`Eq` actual against `Ord` expected) succeeds because `Ord`
   entails `Eq`.
6. **Rigid body**: inside a signed definition body, signature variables are
   rigid. A body unifying a signature variable with a concrete type is
   rejected; the existing two-different-signature-variable wording is kept.
   The scheme of a signed definition is built from the signature, not from a
   mutated substitution.

`forall` contexts are allowed where GHC `RankNTypes` allows them:
`(forall a. Eq a => a -> Bool) -> ...`, class method signatures with
`forall b.`, and nested foralls in arrows. A context without a surrounding
`forall` in an argument (`(Eq a => a -> Bool) -> ...`) is not newly added by
this design; the parser already handles contexts under `forall` and at the
signature root.

### 4. Impredicativity rule

Match GHC 9.10.3 under `-XRankNTypes -XNoImpredicativeTypes` (default):
a `forall` is permitted only at the root of a signature/annotation/field
type, in any position along an arrow spine (`(forall a. ...) -> Int`,
`Int -> forall a. ...`), and in a type synonym's right-hand side; it is
**rejected** anywhere inside a type constructor application's arguments
(`[forall a. a -> a]`, `Maybe (forall a. a -> a)`, `(Int, forall a. ...)`,
`[Int -> forall a. ...]`, `[(forall a. ...) -> Int]`), after synonym
expansion (`type Id = forall a. a -> a; xs :: [Id]` is rejected, while
`f :: Id -> Int` is accepted). Data/newtype direct field types are root
positions (`data T = T (forall a. a -> a)` and `newtype N = N (forall a.
a -> a)` accepted; tuple/list/Maybe fields rejected).

Implementation: a validation pass over every validated `TypeExpr` (after
alias expansion) with an `allow_forall` flag: root/arrow-spine/synonym-target
= allowed; `TApp` argument recursion sets it to false (and preserves false
through nested arrows inside that argument); `TForall` when disallowed
produces "illegal polymorphic type: forall …; perhaps you intended
ImpredicativeTypes". Builtin compiler signatures (`runST`, `runSTArray`)
satisfy the rule naturally (foralls at arrow positions/root). Inferred types
never synthesize `[forall ...]`: `xs = [id]` instantiates `id` with a fresh
meta and generalizes to `[a -> a]`, as today.

### 5. Signatures, schemes, and ST

- Replace the ST-specific rank-2 branch in `infer_apply_impl_scoped`
  (`is_rank2`, `region_runs`, `escapes_the_region`, `for_region`, the
  STRef/STArray escape scan) with the ordinary signature path. Remove
  `Ctx::region_runs` and its clearing/reset sites. `runST` and `runSTArray`
  remain entries in the compiler's signature table, typed by the same
  application/subsumption rule as every other function:
  `runST :: (forall s. ST s a) -> a` and
  `runSTArray :: (forall i e. (forall s. ST s (STArray s i e)) -> Array i e)`.
- Builtin signature instantiation (`builtin_sig`, `hoist_forall_binders`,
  `collect_forall_binders`, `instantiate_builtin_sig_vty`) is replaced by
  the general signature-scheme path: outer implicit/free variables and the
  signature's outermost `forall` prefix become the per-call instantiation
  (fresh metas), while nested `TForall` nodes convert to `ValueTy::Forall`
  and stay polymorphic. The old hoisting of nested `s` binders is deleted —
  it was the ST-shaped mechanism this design replaces.
- Class-constrained definitions (`is_constrained`) and method signatures
  keep their existing specialization machinery for outer contexts; nested
  forall contexts are part of the type (`PolyTy.constraints`) and are not
  added to the definition's top-level `Scheme.constraints`.
- `runST`'s lowering remains the runtime region primitive
  (`ValueEffectOp::RunST`); it still reads the payload type recorded at the
  application span. `runSTArray` keeps `ValueEffectOp::RunSTArray` until the
  array task replaces it with a library wrapper over `runST` and
  `unsafeFreezeSTArray`; only its inference special case is removed now.
- Remove the ST-specific checks in `st_real.rs`/`st_array.rs` expectations
  per Diagnostics.

### 6. Diagnostics

- New general messages:
  * rigid variable mismatch: ``cannot unify rigid type variable `a`
    (bound by the type signature for `f`) with `Bool` `` or
    ``couldn't match rigid type variable `s1` (bound by the expected type
    `forall s1. ST s1 ()`) with rigid type variable `s` (bound by the
    expected type `forall s. ST s a`)``;
  * skolem escape: ``the rigid type variable `s` bound by the expected type
    `forall s. ST s a` escapes its scope: it cannot appear in `STRef s
    Double` ``;
  * missing class at a rigid/skolem variable keeps the existing
    "no witness for `Class`" prefix (so existing context tests stay pinned)
    and adds the rigid variable/context hint ("add `(Num a)` to the context
    of the type signature" / "of the expected polymorphic type");
  * illegal polymorphic type for a forall under a type-constructor
    application.
- Existing tests pinned to the old three ST messages are updated
  intentionally:
  `st_real.rs::stref_escaping_region_is_compile_error` and
  `st_array.rs::escaping_starray_is_a_compile_error` assert the general
  rigid/escape diagnostic; `st_real.rs::nested_region_cannot_use_an_outer_region_cell`
  asserts the rigid-vs-rigid diagnostic; `st_array.rs::runst_array_rejects_a_non_starray_result`
  asserts the ordinary type mismatch (`ST s (STArray s i e)` expected,
  actual non-array computation).
- `f :: a -> a; f x = True` changes from accepted to rejected (new RED test).

### 7. Lowering

`Forall` is compile-time only and erased at lowering:

- `is_concrete_ty`/`contains_unresolved_vty` treat `Forall` as open;
  `subst_value_vars`, `bind_pattern_vars`, `placeholders_resolved`,
  `substitute_field_params`, `freshen_placeholders`, `is_concrete_ty`, and
  `sig_ty_is_concrete` gain `Forall` arms, recursing into the body where a
  structural substitution applies (bound ids are preserved and shadow
  outer substitutions).
- Lowering an expression whose expected type is `Forall`:
  * erase the expected to the body with its bound variables mapped to fresh
    lowering type variables (constraints ignored for the erased skeleton) and
    lower against that; a lambda gets parameter/result types from the
    erased body, falling back to the recorded `value_tys` when concrete;
  * `lower_value_ref`/`lower_apply_value`/`lower_apply_one_to_value` that
    encounter a `Forall`-typed callee instantiate it (fresh lowering vars)
    before reading the arrow spine, exactly like inference's use rule.
- **Static specialization of rank-2 calls.** Because there are no runtime
  dictionaries, a class-constrained polymorphic argument (e.g.
  `\x -> x == x` checked against `forall a. Eq a => a -> Bool`) cannot be
  compiled as a generic closure: its method call requires a concrete
  instance. When a call supplies an expression to a parameter whose scheme
  type is `Forall`, lowering specializes the receiving definition at that
  application by inlining its body with the argument expression substituted
  (the existing constrained-definition/inline mechanism: non-recursive
  `Decl::Eval`, no bang/cycle refusal). Each occurrence of the parameter in
  the body then lowers the argument at its concrete instantiated type, so
  method dispatch (`==` at `Int`/`Double`) and numeric literal conversion
  are static. This applies to user rank-2 functions such as
  `f :: (forall a. Eq a => a -> Bool) -> ...`; unconstrained rank-2 lambdas
  (`\x -> x`) also lower correctly without specialization because their
  runtime closure is type-agnostic.
  * **Accepted lowering surface for constrained nested foralls**
    (class context inside the `Forall`): (a) an argument expression passed
    directly to a non-recursive, inlinable receiver definition at a rank-N
    parameter whose class context is supplied by the expected forall (the
    direct-inlining specializer above); (b) signatures whose class context is
    on an *outer* quantifier (`f :: Num a => (forall b. ... b ...) -> ...`),
    which the existing class-constrained-definition inlining already
    specializes; (c) signature-only use (accept/reject at inference) for any
    other GHC-legal shape. The first two are fully implemented and evaluated
    by tests.
  * **Deliberately unsupported lowering shapes for constrained nested
    foralls** (compile error naming the constrained polymorphic value, not
    wrong dispatch): a constrained polymorphic value passed to a recursive or
    otherwise non-inlinable receiver (`inline_refusal` fires), a constrained
    `forall` in *result* position (`f :: Int -> forall a. Num a => a -> a`),
    a constrained polymorphic value stored in a data/newtype/container and
    later applied, and a `let`/`where`-bound constrained polymorphic value.
    In each case the type checker still accepts the programs GHC accepts;
    lowering reports `cannot specialize class-constrained polymorphic value
    … without runtime dictionaries`. These shapes get type-level RED tests
    that compile at inference, and lowering tests that assert the explicit
    error.
  * `runST`/`runSTArray` are primitive effect operations and keep their
    dedicated lowering arms (argument lowered as the erased ST computation;
    region entry and freeze unchanged). Their nested `forall s.` carries no
    class context, so they are always within the supported surface.
- `value_ty_at` at a rank-2 application span records the application's
  concrete result type (e.g. `(Int, Double)` or `Double`), so existing
  lowering consumers (literal conversion, `runST` payload, constructor
  typing) continue to read concrete types.

### 8. Testing

Add a unit-test module (`rill-lang/src/tests/rank_n.rs`, registered in
`tests/mod.rs`) with RED tests before implementation:

- Passing `\x -> x` and `id` to `f :: (forall a. a -> a) -> (Int, Double)`
  evaluates `(1, 2.0)`; `f :: (forall a. a -> a) -> Int; f g = g 1` works for
  `id`, a lambda, and a named `myid`.
- Rigidity: `f :: a -> a; f x = True` rejects; `f :: forall a. a -> a; f x =
  True` rejects; `f x = x + 1.0` rejects naming `Num`; `f x = 1` rejects.
- Rank mismatch both directions between `(forall a. a -> a) -> Int` and
  `(Int -> Int) -> Int`.
- Result-position forall: `f :: Int -> forall a. a -> a; f n = id` applied at
  `Int` and `Double`; `f n x = x` compiles.
- Annotations: `(id :: forall a. a -> a)` and `(\x -> x) :: forall a. a -> a`
  used at two types.
- Data/newtype fields: direct `forall` fields (positional and record) parse,
  construct, pattern-match and apply at two types; `newtype N = N (forall a.
  a -> a)`.
- Impredicativity: `[forall a. a -> a]`, `Maybe (forall a. ...)`, tuple
  fields, and `type Id = forall a. a -> a; xs :: [Id]` rejected; top-level
  `Id` argument and inferred `xs = [id]` accepted.
- Constrained rank-2: `(forall a. Eq a => a -> Bool)` with `\x -> x == x`
  accepts and computes; `\x -> x == 1` rejects naming `Num`; `Ord` actual
  subsumes into `Eq` expected, `Eq` actual does not subsume into `Ord`
  expected; constrained lambda `\x -> x + 1` at
  `(forall a. Num a => a -> a)` compiles.
- `forall` shadowing/alpha-renaming:
  `forall a. (forall a. a -> a) -> a -> a`.
- `runST`/`runSTArray` through the general path: normal regions still run;
  non-ST and lambda arguments reject with ordinary type mismatches; escaping
  STRef/STArray and nested regions reject with the general rigid/skolem
  diagnostics; `runST esc` with `esc :: ST s Int` is accepted.

Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp
--no-fail-fast --lib`; compare failing-name SET with `comm -13` against the
last green gate; `cargo test -p rill-core --lib`; `cargo fmt`.

## Constraints

- Report normative; GHC 9.10.3 measurement only.
- No `unsafe`; no blanket `#[allow(...)]`; comments/docs in English.
- No `#` in source text; no new machine instructions or specialized array
  ops; `Forall` is compile-time only.
- No runtime dictionaries; static dispatch stays.
- Preserve the existing `#` lexer rejection and AST size ceilings.
- Every real divergence is a RED test; never `#[ignore]`.
- Gate judged by failing-name SET (`comm -13`), never counts.
- Never `git checkout/restore <file>`; restore via `git show HEAD:<file>` or
  `/tmp/opencode` copies.

## Resolved decisions

1. **ST diagnostic migration.** General skolem-escape / rigid-vs-rigid
   diagnostics replace the four ST-specific test assertions
   (`st_real.rs` escaping + nested, `st_array.rs` escaping + non-array), and
   those tests are updated intentionally. The old "ST region result escapes
   the phantom type s" wording is not preserved as a special case.
2. **Impredicativity scope.** GHC default `NoImpredicativeTypes` behaviour:
   foralls rejected under type-constructor applications, allowed at
   signature/arrow/field roots and synonym targets. No `ImpredicativeTypes`
   support.
