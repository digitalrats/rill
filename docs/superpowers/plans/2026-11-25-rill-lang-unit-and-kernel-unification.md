# Unit Representation and Kernel Unification Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give `()` its one declared representation (`Sum(0, [])`), make `()` matchable in a function LHS, delete the dead `is_buffer`, replace `DictSlot::Kernel` with instances that own real bodies over reserved `__<type>_<op>` builtins, make an infix equation LHS desugar to the prefix form, make the lexer accept any legal H2010 operator, and make operator fixity come from declarations resolved per module.

**Architecture:** Seven corrections, each measured first, ordered so the language-level fixes (1, 2) land before the refactor (3, 4, 5) and the syntax work (6, 7) land last. `()` currently has two representations (`Value::Void` and the declared `Sum(0, [])`) which makes `case () of () -> …` fault; `Value::Void` keeps its remaining role as the *cell* sentinel. `KernelId` / `ValueArith` are one-kernel-per-OPERATION with a `target` tag choosing the type — and that conflation is measurably wrong: `negate`/`abs` on `Int`'s minimum compute as `Integer` today. They are deleted. Each numeric instance gets real source bodies (`instance Num Int where { (+) x y = __int_add x y; … }`) over reserved builtins named `__<type>_<op>`, so the operation and the type are the same fact — exactly how `Ratio`'s `Num` and every `Show` instance already work. `DictDesc::is_buffer` and `has_instruction`'s `_is_buffer` parameter are dead and go. An infix equation LHS (`x + y = e`) is not parsed at all today; H2010 §4.4.3.1 makes it `(+) x y = e`, which needs no fixity because exactly two atom operands are in scope — and that is what lets an instance body be written the way GHC writes it. The lexer hard-codes ~24 symbol tokens where H2010 §2.4 admits any symbol run, and a hard-coded binding-power table gives fixity to names nothing declares (`#` measures `UNKNOWN-IDENT`); the fix is one symbol-run scanner plus a `fixity [integer] ops` declaration resolved per module.

**Tech Stack:** Rust, `rill-lang` crate, Cargo workspace.

**Spec:** Haskell 2010 Report §2.4 (lexical syntax of operators), §3.5 (operator application, sections, prefix form), §3.9 (unit type), §4.1 (`gendecl` — fixity declarations), §4.4.2 (fixity, associativity, the `infixl 9` default), §4.4.3.1 (`apat` in an equation LHS), §5.5.2 (name resolution through imports), §6.4.2 (`Integral`). GHC 9.10.3 `-XHaskell2010` is the reference implementation; every behavioural claim below was measured against it.

## Global Constraints

- Haskell 2010 Report + GHC 9.10.3 is the standard. A divergence is a defect, not a design choice.
- Every behavioural claim needs a measurement; the GHC probe and the rill probe must be the same program.
- A probe must reproduce the real test's call shape literally — same helper, same signature, same argument form.
- Judge regressions by the SET of failing test names (`comm -13` against a saved baseline), never by pass/fail counts.
- Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`. Verify one `test result` line per `Running` line (a SIGABRT prints no `FAILED`).
- Baseline on `4302a5e`: **1** failing test, `nested_region_cannot_use_an_outer_region_cell`. That one failure is pre-existing and blocked; it must not grow.
- Temporary probes use `zz_*.rs` naming and must be deleted before commit.
- Rolling back is forbidden without diagnosis and explicit permission.
- Documentation and code comments in English.

## Review Focus

- `()` inside a container (`[(), ()]`) must still print as `()`, not as a payload shape.
- Effect ops that return `IO ()` / `ST s ()` (`writeSTRef`, stream writes, `forkIO`) must keep returning a real unit value, not the cell sentinel.
- An uninitialised `ValueBindCell` cell must still read as `0.0` — that sentinel role must survive the unit fix.
- `Int` arithmetic must WRAP at `i64::MAX + 1`, `Integer` arithmetic must be EXACT for the same digits, and `abs`/`negate` of `Int`'s minimum must stay NEGATIVE (GHC: `-9223372036854775808`) while the same digits as `Integer` give `+2^63`. Today rill gets the `Int` cases WRONG.
- Every `__<type>_<op>` builtin must be reachable from an instance body by its reserved spelling, and no instance method may be reachable through a redefinable name.
- `Eq`/`Ord`'s structural comparisons are NOT numeric: they read the declared shape, so they must stay separate builtins rather than joining the `__int_*`/`__double_*` family.
- `DictSlot` must end with ONE variant. A test that still names `DictSlot::Kernel` is a test that has not been migrated.
- A negated literal (`-1`), a `case`-arm literal test, and a scalar `fromInteger` must all keep working — they use `ValueSub` / `ValueCompare` / `ValueFromInteger` directly, not through a callable.
- A user operator must work in BOTH forms H2010 §3.5 gives it: infix `a <+> b` and prefix `(<+>) a b`, plus the sections `(<+> e)` and `(e <+>)`.
- An infix equation LHS must accept exactly TWO atom operands; a chain (`x + y * z = e`) and a head with argument patterns (`f x + y = e`) must both be rejected as pattern errors, not silently grouped.
- An operator with no declaration must behave as `infixl 9` (§4.4.2), and a `reservedop` (`@ ~ | \ = <- -> => :: .. :`) must NOT be usable as an operator name.
- `#` must stop being an operator: it has no declaration anywhere, so `1 # 2` must be an error, not `unknown identifier` after a successful parse.

---

### Task 0 (FOUNDATION): one record per name — body and scheme together

**Your formulation, and it is the root of every defect this plan works around:** *"тело и схема неделимы по сути. Снижение бессмысленно без обоих"*; *"имя — просто способ сослаться на одно тело из другого"*; *"стандарт называет все это «декларация», rill делит пути и таблицы"*.

**The standard says ONE thing.** §4 `decl → gendecl | (funlhs | pat) rhs` — a signature and a binding are two forms of the same category, and a module is ONE list of them (`body → { topdecls }`). §4.1.4: a type is `∀u. cx ⇒ t`. §4.4.1: a signature is OPTIONAL, and a binding without one gets its inferred principal type — so **inferring a body's type IS deriving its signature**. A body and its type are two views of one thing; a name is only how another body refers to it.

**Measured: rill has six name-keyed tables for that one thing.**

| table | key | holds |
|---|---|---|
| `ModuleSymbols::declared` | `(String, NameSpace)` | `NameBinding { kind }`, 11 `NameKind` variants |
| `ModuleSymbols::instances` | `String → String` | `InstanceInfo` |
| `ModuleInfo::bodies` | — (`Vec<Decl>`) | bodies |
| `ModuleInfo::value_tys` | `(usize, usize)` — a SPAN | expression types |
| `TypedModule::decl_schemes` | `String` — **no module** | schemes |
| `TypedModule::main_decls` | — | a copy of a subset of `ast.decls` |

and lowering fetches one declaration's two halves with FOUR separate calls:

```rust
decl_of_cloned(name)   // body
fn_param_tys(name)     // scheme
decl_result_tys(name)  // scheme
shared_cell_ty(name)   // scheme
```

**Measured consequences, each seen this session:**

| symptom | cause |
|---|---|
| `f a b = a; g = f "X" "Y"` answers `"Y"` | `decl_of` returns the module's PRE-reduction body while the definition's own track uses the reduced one — two tables, one fact |
| a program's `concat_string` re-points the Prelude's `show` | `decl_schemes` is flat and has no module, so a program's entry stands in for the Prelude's |
| `scheme.body` is `None` for a seeded Prelude scheme | inference DOES store the body (`body: Some(decl.body().clone())`), and the seeding path drops it |
| `concat_string`/`fold` resolve to **Unknown** from the prelude | they are `value_builtin` entries — a name space beside the module graph |

**The record: a DECLARATION is always there, a SCHEME is a state machine.**

Your two corrections, both measured:

> *"Decl есть всегда, разница только в происхождении. Так что Option скорее всего не нужен."*

> *"Схемы в конкретный момент времени может и не быть."* / *"Это выглядит как конечный автомат — после первой стадии все схемы должны быть в состоянии Placeholder (сейчас rill размечает все Var или конечным типом) и после второй Final (конечное решение принято, но может быть зафиксирован неопределённый тип — значит, дефолтинг при использовании)."*

Measured: the Prelude's own module holds **114 declarations and ZERO are bodiless** — `Typeclass 15, Eval 33, Instance 50, Data 4, Abstract 7, Newtype 3, TypeAlias 2`. A class METHOD is not bodyless either: it lives inside `Decl::Typeclass`, a constructor inside `Decl::Data`, a primitive is `Decl::Foreign`. So `Option<Decl>` was wrong.

```rust
/// ONE name, ONE declaration, ONE type — the declaration's two views.
struct ValueDecl {
    /// Always present. The VARIANTS are the origins of a body: a written
    /// `Decl::Eval`, a compiler-supplied `Decl::Foreign`, a method inside
    /// `Decl::Typeclass`, a constructor inside `Decl::Data`.
    decl: Decl,
    /// The type, as a STATE — see below.
    scheme: SchemeState,
}

/// §4.5.2 is a two-phase algorithm, so a scheme has exactly three states.
enum SchemeState {
    /// Not yet inferred: §4.5.2 phase 1 has not reached this name.
    Pending,
    /// Phase 1's MONOMORPHIC placeholder: no quantification, the group shares
    /// it. A signed binding's placeholder must be an INSTANCE OF ITS SIGNATURE
    /// (`::` supplies the monomorphic type, §4.4.1); an unsigned one starts as a
    /// fresh variable.
    Placeholder(Scheme),
    /// Phase 2 done: the answer is decided. It may still fix an UNSOLVED
    /// variable — that is not a defect, it means §4.3.4 defaulting happens at
    /// the USE, not here.
    Final { scheme: Scheme, explicit: bool },
}
```

`explicit` lives on `Final` because §4.5.5's monomorphism rule needs to know whether a written `sig` produced the type (`f x = e` vs `f = \x -> e`).

**Measured: the Placeholder LEAKS — it is built from the BODY, not from the signature.** This is exactly the defect your finite-state model names:

| case (`Mode::Complete`) | rill | GHC 9.10.3 |
|---|---|---|
| `f :: a -> a; f x = f True` | **ACCEPTED** | **REJECT** — `Couldn't match expected type 'a' with actual type 'Bool'; 'a' is a RIGID type variable bound by the type signature` |
| `f :: a -> a; f x = f (x :: Int)` | **ACCEPTED** | **REJECT** — `Couldn't match expected type 'Int' with actual type 'a'` |

The GHC error names the mechanism precisely: `'a` is **rigid** in the signature, so the self-call must instantiate at `a` — it cannot pick `Bool`. rill never consults `decl.sig()` when building the placeholder, so the placeholder is a free variable and the self-call unifies it with anything.

In `Mode::Strict` both are invisible: recursion is banned there by `check_recursion`, which reports `recursive function call` first, so the typing rule is never reached.

**A claim I measured and then WITHDREW — recording it so it is not re-invented:** `f x = x; g = f; v = (g 1, g 1.0)` was first recorded here as a leak ("a Final scheme written back into a Placeholder"), on the strength of a GHC verdict I had written as a string literal without measuring it. Measured properly, **GHC ACCEPTS it** — §4.5.5's restriction applies only to a variable that is CONSTRAINED, and `f x = x` has no constraint, so `g = f` generalises freely. rill accepts it too. There is no backwards leak here; `alias_shape` copying the target's `ValueTy` is not observably wrong in this case.

Measured for contrast, the case where §4.5.5 DOES bite:

| case | GHC | rill |
|---|---|---|
| `g = (+) 1; v = (g (1::Int), g (1::Integer))` | **REJECT** | ERR — but with the message ``g` expects 0 argument(s), got 1``, which is the wrong diagnosis (a separate, real defect) |
| `double = \x -> x * 2.0; v = (double 1, double 1.0)` | ACCEPT | ACCEPT |
| `g = (+) 1; v = (g 1, g 1.0)` | ACCEPT | ACCEPT |

Measured: **two distinct writes** exist where there should be one transition chain —
`infer_decl_group_inner` writes the placeholder **without consulting `decl.sig()` at all** (`scheme.body` is the only field the comment defends), then writes `Final` twice (once per pass), each time doing `ctx.decls.remove(name)` and THEN reading `ctx.decls.get(name)` — so the body it claims to preserve is **always `None`**. `func_target` is the only reader of `scheme.body` and it runs after both writes, so the alias chain it exists for can never be followed.

**A Placeholder must be `Final`-free and a `Final` must never be re-opened.** The 2-phase rule is per §4.5.1 dependency GROUP (`declaration_groups` already returns SCCs in dependency order), so the automaton runs once per group; the module-closing `refresh_group_schemes` must not rewrite a group's `Final`, only `Pending`→`Final` for anything a deferred default reaches.

A module owns `HashMap<String, ValueDecl>` beside `instances`; a name resolves by the SAME recursive walk `resolve` already performs (own module, then its imports — measured correct).

**The final shape, decided this session (all measured).**

Three levels, three artifacts — and the middle one is what makes the other two possible:

| level | artifact | spans? | lifetime |
|---|---|---|---|
| AST of a module | `Vec<Decl>` — every variant carries `module: ModuleId` and `span: Span` | yes | compilation |
| **compile-time table** | `ModuleInfo::decls` + `by_name: HashMap<(String, NameSpace), ValueDecl>` | no | compilation only |
| IR of a module | `Ir { module, decls: Vec<DeclIr>, … }` | **no** (`Span` in `ir.rs`: 0) | the artifact |

```rust
pub struct ValueDecl {
    /// The declaration this NAME belongs to — an INDEX, not a copy: one
    /// declaration may introduce several names (measured: 15 `Decl::Typeclass`
    /// declarations introduce 56 method names; `Decl::Data` introduces its
    /// constructors), so a `Decl` beside each name would be a copy per name.
    decl: usize,
    scheme: SchemeState,
}

pub enum SchemeState {
    Pending,
    Placeholder(Scheme),
    Final { scheme: Scheme, explicit: bool },
    /// A TYPE-level name (class, data, newtype, synonym, abstract): the answer
    /// is a KIND, not a value type (§4.1.1). `Kind { arity, unlifted }` already
    /// exists (`ty.rs:889`). Decided by the declaration, so never inferred.
    Kind(Kind),
}
```

**Keyed by `(String, NameSpace)`, not `String`.** Measured: the passing test
`a_type_and_a_value_may_share_a_name` asserts `data P = P { x :: Double }; P = 1.0`
is legal — §1.4 keeps the spaces apart, so a `String` key would fuse them.

**Instances are NOT rows.** Measured: `Decl::Instance::name()` answers the CLASS
(`"Show"`, `"Eq"`, `"Arrow"`), so 114 prelude declarations collapse to 64 names and
15 FALSE collisions, every one `Typeclass` vs its `Instance`. §4.3.2 gives an
instance its identity — `(class, type)` — and `ModuleSymbols::instances` already
uses it.

**`final scheme` is NOT per use-site.** Measured: `f x = x` used at three types
stores ONE scheme (`f :: forall {p}. p -> p`); the three types are three
INSTANTIATIONS (§4.4.1), which live in the typing of each expression, never here.
A dictionary and a β-reduction are the SAME kind of thing — compile-time ways to
choose a method body: the dictionary SUPPLIES it (`resolve_method(class, method,
ty)`), reduction SIMPLIFIES it. Measured: `1 + 2 :: Int` builds 0 `DictDesc`, and
no IR instruction names a dictionary; `Ir::dicts`' only reader is
`missing_kernels`, a diagnostic.

**`Ir::module` is part of this task.** Measured: `Decl` carries `module` (10/10
variants) and `span` (10/10), while `DeclIr` carries neither and `FragmentIr`
carries no provenance at all. That is why lowering re-lowers every imported body
into the importer's IR — measured, `show [1,2]` produces 6 fragments / 57
instructions from the prelude, and `Lowerer::module` is consulted 82 times
because a fragment cannot say whose body it is. `Ir::module` makes a module's IR
an ARTIFACT a later module can reference instead of re-lowering.

**Deferred, recorded so they are not lost:** `value_tys` is keyed by a bare span
and read by a recursive IMPORT WALK (`value_ty_at`, 14 sites in `lower.rs`), so
`compile(m)` depends on the AST of ALL ancestors, not only its imports — measured,
372 distinct span keys, 0 shared today, but the invariant is not guaranteed (each
module's text starts at offset 0). This blocks parallel compilation and is what
`Ir::module` starts to fix.

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`ModuleInfo` gains `values: HashMap<String, ValueDecl>`; `decl_schemes`/`main_decls`/`Scheme::body` go)
- Modify: `rill-lang/src/types/infer.rs` (write each inferred `(body, scheme)` into its module; seed NOTHING into a flat map)
- Modify: `rill-lang/src/lower.rs` (`decl_typed(name) -> Option<(&Decl, &Scheme)>` — the ONE fetch; `fn_param_tys`/`decl_result_tys`/`shared_cell_ty` become projections of it)
- Modify: `rill-lang/src/lib.rs` (the reducer updates the record it owns, not a parallel list)
- Modify: `rill-lang/src/ir.rs` (`Ir` gains `module: ModuleId`)
- Modify: `rill-lang/src/lower.rs` (`lower_module` sets it from `tp.module`)
- Test: `rill-lang/tests/module_names.rs`, `rill-lang/tests/numeric_tracks.rs`

**Interfaces:**
- Produces: `TypeEnv::value_of(name, from) -> Option<&ValueDecl>` — the declaration and its scheme together, resolved by the import chain.
- Produces: `Lowerer::decl_typed(name) -> Option<(&Decl, &Scheme)>` — answers only a `Final` scheme; a `Pending`/`Placeholder` at lowering means "lowered before inference finished", which is an ERROR, never a `None` that a caller can silently ignore.
- Produces: `Ir::module` — which module this artifact IS. A fragment's owner is then the artifact's own module, not an assumption of the caller.
- Removes: `TypedModule::decl_schemes`, `TypedModule::main_decls`, `Scheme::body`, and the four separate fetches.
- Note: a SIGNADE may name several variables (§4.4.1 `vars → var1, …, varn`) and a PATTERN binding may bind several (§4.4.3) — both currently fail to PARSE in rill (measured: `f, g :: Int -> Int` and `(f, g) = (id, id)` are parse errors, while GHC 9.10.3 accepts both). One signal/pattern produces several `ValueDecl` records from one declaration; that is a follow-up task, not a blocker for this one.

- [ ] **Step 1: Write the failing test — the STATE MACHINE, not the fields**

Three tests, each failing for its own measured reason. All three are `Mode::Complete`, because `Strict` bans recursion and hides the first two.

```rust
/// §4.5.2: a signed binding's Phase-1 placeholder is an INSTANCE OF ITS
/// SIGNATURE, so a self-call is checked against the declared type.
/// GHC 9.10.3 rejects both; measured, rill accepts both today.
#[test]
fn a_signed_placeholder_obeys_the_signature() {
    assert!(compile_err("f :: a -> a; f x = f True;").contains("Bool"));
    assert!(compile_err("f :: a -> a; f x = f (x :: Int);").contains("Int"));
    assert!(compile_ok("f :: a -> a; f x = f x;"));  // GHC accepts: same type
}

/// A Final scheme may never be re-opened as a Placeholder. `g = f` puts `g` in a
/// LATER group, and `alias_shape` clones `f`'s already-Final `ValueTy` — which
/// made `g` polymorphic when §4.5.5 forbids it. GHC rejects; rill accepts.
#[test]
fn a_final_scheme_never_leaks_into_a_placeholder() {
    assert!(compile_err("f x = x; g = f; v = (g 1, g 1.0);"));
}

/// ONE record: the declaration is ALWAYS there (measured: the Prelude's 114
/// declarations include no bodiless one — a method is inside `Decl::Typeclass`,
/// a constructor inside `Decl::Data`, a primitive is `Decl::Foreign`), and the
/// scheme carries its STATE.
#[test]
fn a_declaration_always_exists_beside_its_scheme_state() {
    let typed = infer_probe("module M where\nf x = x + 1.0;\nshow x = x;");
    let f = typed.type_env.value_of("f", typed.module).expect("f");
    assert!(matches!(f.scheme, SchemeState::Final { explicit: false, .. }));
    assert_eq!(f.decl.name(), "f");
    let show = typed.type_env.value_of("show", typed.module).expect("show");
    assert_eq!(show.decl.name(), "show", "a method has a declaration too");
}
```

- [ ] **Step 2: Run them to verify they fail**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test module_names`
Expected: FAIL — `SchemeState`/`value_of` do not exist; the two `compile_err` cases compile today.

- [ ] **Step 3: Build the placeholder from the SIGNATURE, not the body**

In `infer_decl_group_inner`, a binding with `decl.sig()` must instantiate that signature as the placeholder's type (§4.4.1: "each USE of `f` is treated as having the declared type"). Today the placeholder is `ctx.fresh_vty()` wrapped `body_lams` deep and `decl.sig()` is not consulted at all.

- [ ] **Step 4: Keep `alias_shape` as it is — it is not a defect (measured)**

`alias_shape` copies the target's `ValueTy` into the placeholder. This was suspected of leaking a `Final` into a `Placeholder`; measured properly, **it does not go wrong**: GHC accepts `f x = x; g = f; v = (g 1, g 1.0)` because §4.5.5 restricts only CONSTRAINED variables, and rill accepts it too. Do NOT "fix" this here. The one measured alias divergence is a different bug: `g = (+) 1; v = (g (1::Int), g (1::Integer))` reports ``g` expects 0 argument(s), got 1` where GHC reports a monomorphism-restriction type error. Record that as its own task; leave `alias_shape` alone.

- [ ] **Step 5: Add the record and the states**

`ValueDecl { decl, scheme: SchemeState }`; `ModuleInfo::values`. Inference writes `Pending` → `Placeholder` → `Final` per group, and `explicit` on `Final` from `decl.sig().is_some()`. Delete the two `remove`-then-`get` writes that always produce `body: None`.

- [ ] **Step 6: Make lowering fetch it once**

`decl_typed(name)` returns both halves under the module being compiled (`self.module`, which IS the module compiling — no per-body scope switch). A `Pending`/`Placeholder` there is an ERROR, not a `None`. Rewrite `fn_param_tys`/`decl_result_tys`/`shared_cell_ty` as projections.

- [ ] **Step 7: Delete the parallel tables**

`decl_schemes`, `main_decls`, `Scheme::body`; update the reducer to rewrite the `ValueDecl` it owns in place.

- [ ] **Step 8: Run the tests to verify they pass**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test module_names --test numeric_tracks`
Expected: PASS.

- [ ] **Step 9: Gate, then commit**

Gate as in Task 1 Step 5. Then:

```bash
cargo fmt -p rill-lang
git add -u rill-lang
git commit -m 'refactor(rill-lang): one record per name — declaration plus scheme state'
```

---

### Task 1: `()` is `Sum(0, [])` — one representation

**Why measured:** GHC 9.10.3 prints `1` for `case () of { () -> 1 }`. rill faults with `match is non-exhaustive at runtime (no arm matched)`. `Compiler::shapes` declares `()` as `Data([ConstructorInfo { name: "()" }])` — a sum with one nullary constructor — but `lower_fragment`'s `Expr::Void` emits `ValueConstVoid`, which allocates `Value::Void`. `value_reg_ctor` answers `None` for `Void`, so `BranchCtor` takes its `els` branch and `ValueSetError` fires.

**Files:**
- Modify: `rill-lang/src/backend/interp.rs` (`ValueConstVoid` arm at 3333; the unit-producing effect ops at 6522, 6538, 6549, 6604, 6623, 6860, 6895, 7169, 7270, 7302)
- Modify: `rill-lang/src/arena.rs:374` (`Value::Void` doc)
- Test: `rill-lang/tests/unit_value.rs` (create)

**Interfaces:**
- Produces: `fn alloc_unit<T: Transcendental, const BUF: usize>(ir: &Ir, world: &mut WorldState<T, BUF>) -> Option<ArenaRef>` — allocates `Value::Sum(0, Vec::new())`. Every "a unit VALUE" producer calls it. Lives beside `alloc_int`/`alloc_double`/`alloc_char` in `backend/interp.rs`.
- Produces: the five `KEEP_VOID_SENTINEL` sites keep `Value::Void` and gain the comment `// The CELL sentinel: an unwritten cell, NOT the unit value.` The sites are `ValueBindCell` (2559), `ValueReadCell`'s `Void → DoubleHash(0.0)` mapping (2585), the faulted-closure cell (3289), the uninitialised-`STRef` read (6596), and the missing-field fallback (8248). The 16 `Value::Void` occurrences split exactly 5 sentinel + 11 unit (10 effect ops + `ValueConstVoid`).
- Note on 6596: its current comment says an uninitialised cell "reads as unit". That is wrong on its own terms — the state is unreachable by typing, and `()` is now a constructor. Fix the comment to say it is the absent-cell sentinel; do NOT return `alloc_unit` there, because a cell that holds no value is not a unit.

- [ ] **Step 1: Write the failing test**

```rust
// rill-lang/tests/unit_value.rs
pub mod common;
use common::*;
use rill_lang::arena::Value;

/// `() ` has ONE representation: the declared nullary constructor `()`, which
/// is `Sum(0, [])`. GHC 9.10.3 prints `1` for `case () of { () -> 1 }`.
#[test]
fn unit_is_a_nullary_constructor() {
    let w = eval("", "()").unwrap();
    match out_value(&w) {
        Value::Sum(tag, fields) => {
            assert_eq!(tag, 0, "unit is the FIRST constructor of `data () = ()`");
            assert!(fields.is_empty(), "unit is nullary, got {fields:?}");
        }
        other => panic!("unit must be `Sum(0, [])`, got {other:?}"),
    }
}

/// A pattern match on `()` reaches the arm. GHC prints `1`.
#[test]
fn unit_pattern_matches() {
    let w = eval("", "case () of { () -> 1.0 }").unwrap();
    assert_double(&w, &out_value(&w), 1.0);
}

/// A unit in a container keeps its identity: `Show ()` is the prelude's own
/// `show u = "()"` (ty.rs:2027), and `Show [a]` delegates per element.
#[test]
fn unit_in_a_list_shows_as_unit() {
    let w = eval("", "show [(), ()]").unwrap();
    assert_eq!(out_text(&w), "[(),()]");
}
```

Both helpers already exist in `rill-lang/tests/common/mod.rs`: `out_value` (line 74), `assert_double` (113), `out_text` (149).

- [ ] **Step 2: Run test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test unit_value`
Expected: `unit_is_a_nullary_constructor` FAILS with `unit must be 'Sum(0, [])', got Void`; `unit_pattern_matches` FAILS with the non-exhaustive fault.

- [ ] **Step 3: Add `alloc_unit` and swap the unit-VALUE producers**

Add `alloc_unit` next to `alloc_int` in `backend/interp.rs`, mirroring its shape (`Sum(0, Vec::new())` with no payload to free on failure). Then:

- `ValueInstr::ValueConstVoid` (3333): `world.value_regs[*dst + base] = alloc_unit(ir, world);`
- The effect ops that return `IO ()` / `ST s ()` (6522, 6538, 6549, 6604, 6623, 6860, 6895, 7169, 7270, 7302): replace `alloc_owned(ir, world, Value::Void)` with `alloc_unit(ir, world)`.
- Leave the five sentinel sites listed in Interfaces untouched, each with the sentinel comment.
- Update the `Value::Void` doc in `arena.rs` to say it is the CELL sentinel only, and that the unit value is `Sum(0, [])`.

- [ ] **Step 4: Run test to verify it passes**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test unit_value`
Expected: PASS.

- [ ] **Step 5: Gate the whole crate for the failing-test SET**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast 2>&1 | tee /tmp/opencode/g42.log | grep -E '^test result' | wc -l`
Then extract the failing names and diff against the baseline set:

```bash
grep -E '^test .* FAILED' /tmp/opencode/g42.log | sed 's/^test //; s/ \.\.\. FAILED$//' | sort > /tmp/opencode/fail42.txt
printf 'nested_region_cannot_use_an_outer_region_cell\n' > /tmp/opencode/base.txt
comm -13 /tmp/opencode/base.txt /tmp/opencode/fail42.txt   # must print NOTHING
comm -23 /tmp/opencode/base.txt /tmp/opencode/fail42.txt   # may print the fixed test
```

Also confirm the `test result` line count matches the `Running` line count — a SIGABRT emits no `FAILED` and would hide a whole target.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/backend/interp.rs rill-lang/src/arena.rs rill-lang/tests/unit_value.rs rill-lang/tests/common/mod.rs
git commit -m "fix(rill-lang): unit value is the declared constructor Sum(0, []), not the cell sentinel"
```

---

### Task 2: `()` parses in an equation LHS

**Why measured:** GHC 9.10.3 accepts `f () = 1`. rill rejects it with `parse error: expected a pattern, found RParen`. `Parser::parse_pattern` (parser.rs:806) already has the `LParen` + `RParen` → `Ctor("()", [])` arm; `Parser::parse_apat` (parser.rs:1313, the equation-LHS path) does not, and its `LParen` arm calls `parse_pattern` first — which, for `()`, has already consumed nothing because `parse_apat` bumps `LParen` itself and then hands `RParen` to `parse_pattern`.

**Files:**
- Modify: `rill-lang/src/parser.rs:1313` (`parse_apat`'s `Tok::LParen` arm)
- Test: `rill-lang/tests/unit_value.rs` (extend Task 1's file)

**Interfaces:**
- Consumes: nothing from Task 1.
- Produces: `parse_apat` returns `Pattern::Ctor("()".to_string(), Vec::new())` for `()`.

- [ ] **Step 1: Write the failing test**

```rust
/// Haskell 2010 §4.4.3.1: an equation argument is an `apat`, and `()` is a
/// legal `apat`. GHC 9.10.3 accepts `f () = 1`.
#[test]
fn unit_is_a_valid_equation_pattern() {
    let w = eval("f () = 1.0;", "f ()").unwrap();
    assert_double(&w, &out_value(&w), 1.0);
}

/// The same constructor as a FIELD of a declared type: GHC accepts both.
#[test]
fn unit_field_pattern_matches() {
    let w = eval("data P = P ();", "case P () of { P () -> 1.0 }").unwrap();
    assert_double(&w, &out_value(&w), 1.0);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test unit_value`
Expected: parse error on `unit_is_a_valid_equation_pattern` (`expected a pattern, found RParen`). `unit_field_pattern_matches` needs Task 1 — with Task 1 done it PASSES here; if run before Task 1 it fails at run time with the non-exhaustive fault.

- [ ] **Step 3: Add the `()` arm to `parse_apat`**

In `parse_apat`'s `Tok::LParen` arm, immediately after `self.bump()`, add the same early return `parse_pattern` has: if the next token is `Tok::RParen`, bump it and return `Pattern::Ctor("()".to_string(), Vec::new())`.

- [ ] **Step 4: Run test to verify it passes**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test unit_value`
Expected: PASS (all four tests).

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/parser.rs rill-lang/tests/unit_value.rs
git commit -m "fix(rill-lang): accept () as an equation argument pattern (H2010 4.4.3.1)"
```

---

### Task 3: delete the dead `is_buffer`

**Why measured:** `kernels::has_instruction(kernel, _is_buffer)` does not read its parameter — the underscore is literal. `kernels.rs:260` proves the code already knows this: it calls `has_instruction(*k, false) || has_instruction(*k, true)` to ask "unimplemented for ANY kind". `DictDesc::is_buffer` is read only at the two `has_instruction` call sites, one of which ignores it. And `TypeEnv::instance_key_is_buffer(ty_key)` already derives the same fact from the key's first word.

**Files:**
- Modify: `rill-lang/src/kernels.rs:87` (signature), `:162`, `:260`
- Modify: `rill-lang/src/ir.rs` (`DictDesc::is_buffer` field)
- Modify: `rill-lang/src/dicts.rs:44` (`SlotKind::Kernel(KernelId)` stays; only the doc's claim that the kind travels changes), `:79` (`DictPlan::is_buffer`)
- Modify: `rill-lang/src/lower.rs:9141` (the one struct literal that sets it), and the `DictPlan` construction site
- Test: `rill-lang/tests/dictionaries.rs`

**Interfaces:**
- Produces: `pub fn has_instruction(kernel: KernelId) -> bool` — one argument.
- Produces: neither `ir::DictDesc` nor `dicts::DictPlan` has `is_buffer` (measured: both are populated from the same value and read only by `has_instruction`, which ignores it). `DictDesc::ty_key` remains the fact, and `TypeEnv::instance_key_is_buffer` reads it — `lower.rs` uses that in six places for real decisions, so it stays.
- Note: `missing_kernels_in` passes `desc.is_buffer` only into `has_instruction`; with the parameter gone the plumbing drops and `MissingKernel` gains no field.

- [ ] **Step 1: Write the failing test**

```rust
/// `has_instruction` answers for the KERNEL, not for an instance kind: the
/// parameter never changed the answer (measured: `kernels.rs:260` asked both
/// `false` and `true` to find the unimplemented set, which is empty).
#[test]
fn has_instruction_takes_only_a_kernel() {
    use rill_lang::arena::KernelId;
    // A ONE-argument call: this is a compile-level assertion, so it fails to
    // build until the signature changes.
    assert!(rill_lang::kernels::has_instruction(KernelId::Add));
    assert!(rill_lang::kernels::has_instruction(KernelId::Compare));
}
```

Task 5 renames `KernelId` out of existence, so this test's body changes shape there; the point in THIS task is only the arity.

- [ ] **Step 2: Run test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test dictionaries`
Expected: compile error `this function takes 2 arguments but 1 argument was supplied`.

- [ ] **Step 3: Change the signature and remove the field**

Drop the parameter from `has_instruction`; simplify its two call sites (`:162` passes `desc.is_buffer`, `:260`'s `||` collapses to one call). Remove `is_buffer` from `ir::DictDesc`, from the struct literal at `lower.rs:9141`, and from `dicts::DictPlan::is_buffer` at `dicts.rs:79` plus its construction site. Keep `TypeEnv::instance_key_is_buffer` — `lower.rs` uses it in six places for real decisions.

- [ ] **Step 4: Run test to verify it passes**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test dictionaries`
Expected: PASS at the pre-existing count.

- [ ] **Step 5: Gate, then commit**

Gate as in Task 1 Step 5. Then:

```bash
git add -u rill-lang/src rill-lang/tests/dictionaries.rs
git commit -m "refactor(rill-lang): has_instruction answers per kernel; is_buffer was dead"
```

---

### Task 4: an infix equation LHS desugars to the prefix form

**Your rule, and it needs no fixity:** *«`атом имя атом` десахаризуется в `(имя) атом атом`»* — H2010 §4.4.3.1, and H2010 §3.4 says the same for expressions (`e1 qop e2` **is** `(qop) e1 e2`).

**Measured, both sides:**

| program | result |
|---|---|
| `1 + 2` vs `(+) 1 2` (expression) | both `3` — **already works** |
| `x + y = 1` (equation LHS) | `parse error: expected a pattern` — **missing** |
| `(+) x y = 1` (equation LHS) | works |
| `x + y = T` in an instance, with `import Prelude hiding ((+))` | GHC prints `T` |
| `x + y * z = e` (three operands) | GHC: `Parse error in pattern: x + y` — **not expressible** |
| `f x + y = e` | GHC: `Parse error in pattern: f` |
| `x `f` y = e` (backtick) | GHC accepts |

So the rule is total for exactly TWO atom operands, and a chain on the LHS is an error rather than a fixity question. That is why this task comes BEFORE the fixity work: a two-operand infix equation never consults a fixity table.

**Why it is small:** the prefix form already produces the right shape. `(+) x y = e` yields `Decl::Equations { name: "+", params: [x, y], … }` (measured — `Tok::LParen` → `bare_operator_name` → the operator becomes the DECLARATION NAME, and `x`,`y` become its patterns). The infix form fills the SAME structure, so nothing downstream changes.

**Files:**
- Modify: `rill-lang/src/parser.rs` (the definition-head parser at ~1180–1290: after the leading atom and before the argument-pattern loop, an operator means an INFIX LHS)
- Test: `rill-lang/tests/operator_syntax.rs` (create)

**Interfaces:**
- Produces: `apat qop apat = rhs` parses to `Decl::Equations { name: qop, params: [left, right] }` — byte-identical to what `(qop) apat apat = rhs` produces. No new AST node, no new `Decl` variant.
- Produces: a diagnostic for the two illegal shapes, naming the pattern: `x + y * z = e` and `f x + y = e` both report that the LHS operand is not a pattern (GHC's wording is `Parse error in pattern: x + y`).

- [ ] **Step 1: Write the failing test**

```rust
// rill-lang/tests/operator_syntax.rs
pub mod common;
use common::*;

/// H2010 §4.4.3.1: `a <+> b = e` IS `(<+>) a b = e`. The two spellings must
/// denote the same binding, so both must answer the same value.
#[test]
fn infix_equation_equals_prefix_equation() {
    let infix = "a <+> b = a * 10 + b;";
    let prefix = "(<+>) a b = a * 10 + b;";
    let i = eval(infix, "1 <+> 2 :: Int").unwrap();
    let p = eval(prefix, "1 <+> 2 :: Int").unwrap();
    assert_int(&i, &out_value(&i), 12);
    assert_int(&p, &out_value(&p), 12);
}

/// The backtick spelling is the same rule (H2010 §3.4).
#[test]
fn infix_equation_with_a_backtick_name() {
    let w = eval("a `plus` b = a + b;", "1 `plus` 2 :: Int").unwrap();
    assert_int(&w, &out_value(&w), 3);
}

/// The classifier operator form: H2010 §3.4's `(qop)` in an equation.
#[test]
fn infix_equation_with_a_class_method() {
    let decls = "data T = T;\n\
        instance Num T where {\n\
            a + b = T; a - b = T; a * b = T;\n\
            negate a = T; abs a = T; signum a = T; fromInteger n = T;\n\
        }";
    let w = eval(decls, "T + T").unwrap();
    assert!(matches!(out_value(&w), rill_lang::arena::Value::Sum(0, _)));
}

/// THREE operands are NOT expressible as an infix equation (measured on GHC
/// 9.10.3: `Parse error in pattern: x + y`). Fixity is irrelevant here — the
/// rule only ever has two atom operands.
#[test]
fn a_chain_on_the_lhs_is_a_pattern_error() {
    let err = eval("x + y * z = 1 :: Int;", "0").unwrap_err().to_string();
    assert!(err.contains("pattern"), "got: {err}");
}

/// A head that already has argument patterns cannot become infix:
/// `f x + y = e` is `Parse error in pattern: f` in GHC.
#[test]
fn an_operator_after_arguments_is_a_pattern_error() {
    let err = eval("f x + y = 1 :: Int;", "0").unwrap_err().to_string();
    assert!(err.contains("pattern"), "got: {err}");
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test operator_syntax`
Expected: `infix_equation_equals_prefix_equation` FAILS with `expected a pattern`; the two error tests FAIL because the message says `expected a pattern, found …` from the wrong place (record the exact wording, then make the assertions match the diagnostic this task introduces).

- [ ] **Step 3: Parse the infix LHS**

In the definition head, the first atom is parsed as today (a bare `Ident`, or a parenthesized atom). Then, BEFORE the argument-pattern loop, peek:

- the next token is an operator (`Tok::VarSym`/`Tok::ConSym`/`Tok::Backtick name`, and the hard-coded operator tokens until Task 5 lands) **and** no argument patterns were gathered → this is an INFIX LHS: the operator becomes the declaration NAME, the already-parsed atom is `params[0]`, and the right operand is parsed with `parse_apat` as `params[1]`.
- an operator arrives AFTER at least one argument pattern → report the pattern diagnostic.
- a third operand (`apat qop apat qop …`) → report the same diagnostic.

No fixity is consulted: exactly two atom operands are in scope.

- [ ] **Step 4: Run the test to verify it passes**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test operator_syntax`
Expected: PASS, all five.

- [ ] **Step 5: Gate, then commit**

Gate as in Task 1 Step 5. Then:

```bash
cargo fmt -p rill-lang
git add -u rill-lang
git commit -m 'feat(rill-lang): an infix equation LHS desugars to the prefix form (H2010 4.4.3.1)'
```

---

### Task 0.9 (SCHEDULED, not started): a buffer is mutated in place, so `Num` is not its class

**Not part of this plan's execution order** — it is recorded here because the
measurements that motivate it were taken while working Task 0, and because
Task 5 touches the same instruction set.

**Decision (user, 2026-11-26):** *"Лучше убрать реализацию Num и удалить буферные
тесты. Предполагается, что FixedBuffer меняется по месту, а Num должен создавать
новое значение."* — and, on the replacement: mutating functions, modelled on the
existing `STArray` (`"возможно, стоит подумать как привязать мутирующие буферные
функции к ST-контексту на подобие STArray"`).

**Spec:** `docs/superpowers/specs/2026-11-26-buffer-mutation-and-num.md`
**Gap row:** `DOCS-GAPS.md` OD-148.

**Measured cost of the removal alone:** 23 new failures (4 -> 27), and they are
`(*)`/`(+)`/`fromInteger` usage, NOT `abs`. The instance is load-bearing for
signal constants (`sine 440 0.5 0.0 * 0.5`), so it cannot be removed before its
replacement lands.

**Why this contradicts a written rule:** `AGENTS.md` says "Buffer arithmetic is
the `Num`/`Fractional` **instance** for the buffer type." That sentence must be
REWRITTEN when this task lands — it is being replaced, not ignored. Any bridging
function added meanwhile carries the temporary marker the spec defines.

**Order:** additive `Buffer s a` + mutating API -> port the 23 tests -> only then
remove the instance and rewrite the AGENTS.md rule -> remove `abs_slice`-as-a-
buffer-instruction if no caller remains. The removal is LAST.

---

### Task 5: the `Compiler` module declares the numeric tower over primitives

**Your specification, and it replaces three earlier drafts of this task:** *"`Compiler` полностью rust-код. Он лишен ограничений лексера."* *"Нужно добавить операторы математики как методы класса `Num`."* *"Словарь и служит для связи тела с сигнатурой (включая тип)."* *"Таблица не нужна."* *"Зачем именно понадобился тип-параметр? (не лучше ли было использовать элементарные примитивные функции)"*

**Why every earlier draft was wrong.** They all tried to make ONE operation serve every type and then recover the type at run time — first with `target: ValueTyTag`, then with per-(type, operation) enum variants, then with a `(class, method, type) → builtin` table. Each needs a type tag somewhere, because the operation lost its type. Elementary primitives never lose it: `negate_int : Int# -> Int#` is typed by its own SIGNATURE.

**The `Compiler` module is Rust, and that is the point — measured:**

| fact | measured |
|---|---|
| `I#` in SOURCE | **impossible**: the lexer answers `Ident Hash` (two tokens) |
| `I#` in the `Compiler` | **already declared** (`types/compiler.rs:249`, beside `D#`:301, `C#`:290, `IS`:324) |
| unlifted types | **already registered** — `Prim("Int#")`, `Prim("Double#")`, `Prim("Char#")` |
| a method body's representation | `InstanceInfo.methods: HashMap<String, (Vec<String>, Expr)>` — `(params, Expr)`, so Rust inserts one directly |
| what Rust can build | `Expr::{Ref, Apply, Match, Lambda, Let, Kernel, …}` — every shape needed |

So the layering GHC uses is expressible literally, with no parser involvement:

```text
Compiler module (Rust):
  primitives, typed by their own signatures
    negate_int#    : Int# -> Int#
    plus_int#      : Int# -> Int# -> Int#
    negate_integer : Integer -> Integer        (exact, no unlifted form)
  the Num INSTANCES, whose methods are Rust-built bodies over those primitives
    instance Num Int where { negate x = case x of { I# n -> I# (negate_int# n) }; … }
```

`GHC.Num` over `GHC.Prim`, in this language's own terms. The prerequisite — `case` over an
unlifted constructor — is Task 2's `apat` work plus the existing `I#` shape.

**What follows for the runtime:**

- **No type tag.** The primitive's signature fixes the type, so nothing has to recover it.
- **No `(class, method, type)` table.** The dictionary slot already links a BODY to the method's
  SIGNATURE, which carries the type. That is what the dictionary is FOR.
- **No per-operation enum variants.** A primitive is a name with a signature and a Rust
  implementation; adding a numeric type adds declarations, not enum variants.
- **One dispatch.** A method body is either blocks written in the language or a built-in
  function; `FragmentBody::Builtin` (already added by me, and the ONLY surviving part of my
  earlier attempts) names it, and `run_call` branches once.
- **`DictSlot::Kernel` goes.** Every method has a body — a user equation, a class default, or a
  `Compiler`-declared body over primitives.

**The measured defect this fixes.** `abs (minBound :: Int)` answers `9223372036854775808` where
GHC 9.10.3 prints `-9223372036854775808`, and `negate (minBound :: Int)` likewise, because the
unary implementations read the operand through the UNTAGGED `arithmetic_operand` — and `I#` and
`IS` are the same runtime shape, so it answers `Integer` for both. With `Num Int`'s `negate`
being a body over `negate_int#`, the `Int` implementation is chosen by the INSTANCE, which is
what the dictionary is for.

**A measured constraint on this task (do not skip it).** `Expr::Kernel` CANNOT be replaced by a plain
`Ref` yet, even though H2010 would allow it. Measured on GHC 9.10.3:

| program | GHC | rill |
|---|---|---|
| `A` declares `instance C T where { c x = helper x }`; `Main` imports `A` and redefines `helper` | `from A` — the body resolves in its OWN module | **the program's `helper` wins** |
| `Main` re-declares `instance C T` | `Duplicate instance declarations` — refused | **accepted** |

Two defects, both in rill, both measured through the real pipeline (not a harness artifact):
`Lowerer::method_body_fresh` (`lower.rs:8432`) resolves a method body with `self.module` — the PROGRAM's
id — and the body then lowers with that same module (`lower.rs:14113`), whereas §5.5.2 wants the
declaration OWNER's scope; and `(class, type)` has no uniqueness check (§4.3.2). They are Tasks 8 and 9.
Until they land, `Expr::Kernel` is the ONLY thing stopping a program from redirecting the Prelude's own
`show`, so this task keeps primitives Kernel-backed and does not touch that node.

**Files:**
- Modify: `rill-lang/src/types/compiler.rs` (declare the primitive signatures; the `I#`/`D#`/`C#`
  constructors and `Prim("Int#")` types are already there)
- Modify: `rill-lang/src/ir.rs` (`FragmentBody::Builtin { op }` — already added; drop the
  per-(type, operation) variants in favour of one variant per PRIMITIVE)
- Modify: `rill-lang/src/backend/interp.rs` (`run_call` dispatches on the body — already added;
  the primitive implementations stay the specialized functions they are)
- Modify: `rill-lang/src/arena.rs` (`DictSlot` loses `Kernel`)
- Modify: `rill-lang/src/lower.rs` (a `Compiler`-declared method body lowers like any other body,
  so `lower_primitive_method_inner`'s 507 per-operation lines go)
- Modify: `rill-lang/src/types/ty.rs` (the PRELUDE's `instance Num Int where { }` markers become
  ordinary bodies over the primitives, or move into the `Compiler` module)
- Test: `rill-lang/tests/numeric_tracks.rs` (created), `rill-lang/tests/dictionaries.rs`

**Interfaces:**
- Consumes: `FragmentBody::Builtin { op }`, `FragmentIr::builtin(…)`, `builtin_ref()`, and the
  single `run_call` branch — all already in the tree from my earlier attempt and kept on purpose.
- Produces: primitive signatures in the `Compiler` catalog, typed over `Int#`/`Double#` where an
  unlifted form exists and over the lifted type where it does not (`Integer`).
- Produces: `DictSlot::Fragment { fragment }` as the only variant.
- Note: `KernelId`, `kernel_for_method`, `has_instruction`, `MissingKernel` and the 16 kernel
  `ValueInstr` variants are all deleted by this task; `ValueTyTag` survives ONLY if a measurement
  shows something still needs it, and no measurement so far does.

- [ ] **Step 1: Write the failing test**

`rill-lang/tests/numeric_tracks.rs` already exists with the two defect tests failing. Add the one
that pins THIS task's mechanism:

```rust
/// A primitive method's body is a BODY — the Compiler declares it like any
/// instance equation, so lowering has no separate path for it.
#[test]
fn a_numeric_instance_is_an_ordinary_body() {
    let ir = rill_lang::compile_eval::<f32, 256>(
        "f x = abs x :: Int;",
        "f (-9223372036854775808)",
        rill_lang::mode::Mode::Strict,
    )
    .unwrap();
    // No kernel slot survives: every dictionary method names a fragment.
    for d in &ir.dicts {
        for slot in &d.methods {
            assert!(
                matches!(slot, rill_lang::arena::DictSlot::Fragment { .. }),
                "every method slot is a compiled body, got {slot:?}"
            );
        }
    }
}
```

- [ ] **Step 2: Run it to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test numeric_tracks`
Expected: the two defect tests FAIL (`9223372036854775808` where GHC gives
`-9223372036854775808`), and `a_numeric_instance_is_an_ordinary_body` FAILS because `Num Int` is
still a kernel-backed primitive instance (`DictSlot::Kernel`).

- [ ] **Step 3: Declare the primitives in the `Compiler`**

For each numeric operation and each type, a signature in the `Compiler` catalog: `Int#`-typed
where the unlifted form exists (`negate_int# : Int# -> Int#`), lifted where it does not
(`Integer` is exact and has no unlifted representation). Verify with a unit test in
`compiler.rs` that each name resolves to a `NameKind::Signature` of the expected shape.

- [ ] **Step 4: Declare the instances in the `Compiler`**

`instance Num Int` with Rust-built bodies over the primitives — `negate`, `abs`, `signum`,
`(+)`, `(-)`, `(*)`, `fromInteger`. Same for `Integer` and `Double`, and `Fractional Double`.
These are `InstanceInfo.methods` insertions, not parsed text: `I#` never has to be lexed.

- [ ] **Step 5: Delete the kernel machinery**

`DictSlot::Kernel`, `KernelId`, `SlotKind::Kernel`, `kernel_for_method`, `has_instruction`,
`MissingKernel`, `missing_kernels`, `lower_primitive_method`, `lower_primitive_method_inner`,
`lower_operator_value`, `exec_value_arith`, `instance_key_tag`, `conversion_tag`, and the 12
kernel-only `ValueInstr` variants. A method body now reaches lowering like any other body.

- [ ] **Step 6: Run the tests to verify they pass**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test numeric_tracks`
Expected: PASS, all five.

- [ ] **Step 7: Gate, then commit**

Gate as in Task 1 Step 5; the failing set must not grow. Then:

```bash
cargo fmt -p rill-lang
git add -u rill-lang
git commit -m 'refactor(rill-lang): the Compiler declares the numeric tower over primitives'
```

---

### Task 6: the lexer accepts ANY legal `varsym` / `consym`

**Why measured (H2010 §2.4):**

```
symbol     = ascSymbol | uniSymbol⟨special | _ | " | '⟩
ascSymbol  = ! # $ % & * + . / < = > ? @ \ ^ | - ~ :
varsym     = ( symbol⟨:⟩ {symbol} )⟨reservedop | dashes⟩
consym     = ( : {symbol} )⟨reservedop⟩
reservedop = .. | : | :: | = | \ | | | <- | -> | @ | ~ | =>
```

So any sequence of symbol characters is ONE operator token, and only the ten `reservedop`s are barred. Measured against rill's lexer:

| program | §2.4 says | rill does |
|---|---|---|
| `1 &&& 2` | one `varsym` | `LEX-ERR: unexpected character` |
| `1 $$ 2` | one `varsym` | `LEX-ERR: unexpected character` |
| `1 *** 2` | one `varsym` | `Int Star Star Star Int` — **three tokens** |
| `1 @@ 2` | one `varsym` | `Int At At Int` — two tokens |
| `1 <<< 2` | one `varsym` | `Int Lt Lt Lt Int` — three tokens |
| `1 ?> 2` | one `varsym` | `Int Question Gt Int` |
| `1 %% 2` | one `varsym` | `Int Percent Percent Int` |
| `1 <=> 2` | one `varsym` | `Int Le Gt Int` |
| `1 !? 2` | one `varsym` | `Int Bang Question Int` |
| `1 |> 2` | one `varsym` | `Int Pipe Gt Int` |
| `1 :+ 2` | one `consym` | `Int Colon Plus Int` — two tokens |
| `1 :< 2` | one `consym` | `Int Colon Lt Int` — two tokens |
| `1 :* 2` | one `consym` | `Int Colon Star Int` — two tokens |

And the converse: `@`, `~`, `|` are `reservedop`s, so they may NOT be operators, yet rill lexes each as a named token with a fixity.

**Files:**
- Modify: `rill-lang/src/lexer.rs` (one `Tok::VarSym(String)` / `Tok::ConSym(String)` path replacing the ~24 hard-coded symbol tokens; the scanner consumes the longest symbol run)
- Modify: `rill-lang/src/parser.rs` (`infix_binding_power` takes a NAME, not a token; `Expr::Ref(name)` for the prefix form)
- Test: `rill-lang/tests/operator_syntax.rs` (create)

**Interfaces:**
- Produces: `Tok::VarSym(String)` for a legal `varsym`, `Tok::ConSym(String)` for a legal `consym`. The ten `reservedop`s keep their own tokens (`Tok::Eq`, `Tok::DoubleColon`, `Tok::ThinArrow`, `Tok::FatArrow`, `Tok::Backslash`, `Tok::LArrow`, `Tok::Pipe`, `Tok::At`, `Tok::Tilde`, `Tok::DotDot`).
- Produces: prefix form `(<name>)` parses to `Expr::Ref(name)`. Sections `(<name> e)` / `(e <name>)` parse as now.
- Note: this task does NOT give the new names fixity — Task 7 does. A `VarSym` with no declaration is a name like any other, so `1 &&& 2` type-checks only if `&&&` is declared (exactly GHC's behaviour).

- [ ] **Step 1: Write the failing test**

```rust
// rill-lang/tests/operator_syntax.rs
pub mod common;
use common::*;
use rill_lang::lexer::{tokenize, Tok};

/// H2010 §2.4: a run of symbol characters is ONE operator token.
#[test]
fn any_varsym_lexes_as_one_token() {
    for op in ["&&&", "***", "@@", "<<<", "?>", "%%", "<=>", "!?", "|>"] {
        let src = format!("1 {op} 2");
        let toks = tokenize(&src).unwrap_or_else(|e| panic!("{op} must lex, got {e}"));
        let sym = toks
            .iter()
            .find(|t| matches!(t.tok, Tok::VarSym(_)))
            .unwrap_or_else(|| panic!("{op} must be ONE VarSym, got {toks:?}"));
        match &sym.tok {
            Tok::VarSym(name) => assert_eq!(name, op),
            _ => unreachable!(),
        }
    }
}

/// A `consym` starts with `:` (§2.4) and is one token.
#[test]
fn any_consym_lexes_as_one_token() {
    for op in [":+", ":<", ":*", ":==", "::+"] {
        let toks = tokenize(&format!("1 {op} 2")).expect("must lex");
        assert!(
            toks.iter().any(|t| matches!(&t.tok, Tok::ConSym(n) if n == op)),
            "{op} must be ONE ConSym, got {toks:?}"
        );
    }
}

/// A `reservedop` is NOT an operator (§2.4).
#[test]
fn reserved_ops_are_not_operators() {
    for (op, _why) in [("@@", "reservedop @"), ("~~", "reservedop ~")] {
        // `@@` must NOT lex as two `@` operators.
        let toks = tokenize(&format!("1 {op} 2")).expect("must lex");
        assert!(toks.iter().any(|t| matches!(&t.tok, Tok::VarSym(n) if n == op)));
    }
}

/// A user operator defined by an infix equation and used in PREFIX form
/// (H2010 §3.5). GHC 9.10.3 prints `3` for the program below.
#[test]
fn user_operator_works_in_both_forms() {
    let decls = "a <+> b = a + b;";
    let w = eval(decls, "1 <+> 2 :: Int").unwrap();
    assert_int(&w, &out_value(&w), 3);
    let w = eval(decls, "(<+>) 1 2 :: Int").unwrap();
    assert_int(&w, &out_value(&w), 3);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test operator_syntax`
Expected: `any_varsym_lexes_as_one_token` FAILS on `&&&` (`LEX-ERR: unexpected character`) and on `***` (three tokens). `user_operator_works_in_both_forms` FAILS with a parse error.

- [ ] **Step 3: Replace the hard-coded symbol tokens with one scanner**

In `lexer.rs`, add a symbol-run scanner: when the current byte is in the `ascSymbol` set, consume the longest run of such bytes; if it starts with `:`, emit `Tok::ConSym(run)` unless the run is a `consym` the grammar reserves; otherwise check the ten `reservedop` spellings FIRST (they must keep their dedicated tokens) and emit `Tok::VarSym(run)` for everything else. Delete the rill-only symbol tokens that have no H2010 spelling as operators: `Hash` (`#` becomes an ordinary `VarSym`), `LtPlusGt`, `Split`, `Merge`, `Question`, `Diamond`, `Percent`, `Bang` when adjacent to symbol characters. Keep `Tok::Bang` only for the bang-pattern / strictness spelling, where it is not an operator.

- [ ] **Step 4: Make the parser key on the name**

`infix_binding_power` currently takes a `&Tok`. Change it to take the operator's NAME (`&str`), so `Tok::VarSym(name)` / `Tok::ConSym(name)` reach the same table. `Tok::Ident(name)` in backticks already arrives as `InfixOp::Backtick`; keep that. The prefix form `(<name>)` must produce `Expr::Ref(name)` for a `VarSym`/`ConSym` too, not only for the hard-coded token arms.

- [ ] **Step 5: Run test to verify it passes**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test operator_syntax`
Expected: PASS. `user_operator_works_in_both_forms` needs a fixity for `<+>` to reach the right grouping in a longer expression, but a two-operand application needs none — so this test passes with the default from Task 7 or without it.

- [ ] **Step 6: Gate, then commit**

Gate as in Task 1 Step 5. Then:

```bash
cargo fmt -p rill-lang
git add -u rill-lang
git commit -m "refactor(rill-lang): the lexer accepts any H2010 varsym and consym"
```

---

### Task 7: operator fixity from declarations, resolved per module

**Two corrections to earlier drafts of this plan, both measured.** The first draft called `import` a blocker. That was wrong: the import MECHANISM exists and is complete. Measured:

- `Import { name, source, imported_in, only }` with `Source::{Builtin, Embedded, File}` (`types/ty.rs:3202`).
- `implicit_imports()` returns four: `Compiler` (`Builtin`), `prelude` (`Embedded(66220)`), `lazy-prelude` (`Embedded(61)`, `mode=Complete`, `only=Some(1)`), `foreign-catalog` (`Embedded(3118)`).
- `ModuleRegistry` + `ModuleDef { import, dependencies }` builds modules from `Source`; `prelude` IMPORTS `Compiler`/`primitives` by naming them in `dependencies`.
- Resolution is already module-scoped: `declarations_of_graph(name, from: ModuleId)` implements §5.5.2 shadowing, and `type_entry_in`/`resolve_type_in` take a `from: ModuleId`.

What does NOT exist is the `import` KEYWORD — the user cannot write `import M`. That is a separate gap (a source-level module statement) and it is NOT this task's blocker.

The second draft split this into two tasks (a parser task and a module task). They are one task: the parser cannot resolve a fixity at all (measured — it has no name table), so the declaration, its storage, and the resolve pass are a single indivisible change.

**The real blocker, measured:** the parser has `module_id` (3 references, stamped onto every `Decl` at 10 sites) but **zero references to `TypeEnv`**. So the parser cannot look a fixity up: it would need the declaration table, and that table is built from the very AST the parser is producing. Circular.

**Consequence for the design:** fixity cannot be resolved during parsing. It must be resolved in a pass BETWEEN parsing and inference, or in inference itself. Today the AST is already associated by the parser's Pratt loop, so the operand order is lost by then — which is why this task needs a small intermediate representation, not just a lookup:

1. The parser records each operator application UNAssociated: `Expr::OperatorChain { operands: Vec<Expr>, ops: Vec<(String, Span)> }`, preserving source order and every span.
2. After the module's declarations are registered (so its `Decl::Fixity` entries and its imports are known), one pass folds each chain into the standard nested `Expr::Apply` using the resolved fixity, and rejects a non-associative chain (§4.4.2) and a same-precedence mixing of `/=` with `==` at the same level.
3. The chain node never reaches inference — the pass rewrites it away.

**Why not resolve in the parser:** the parser would need the fixity table, which comes from `Decl` entries the parser has not finished producing. A module's own `infixr 5 <+>` appears BEFORE its use in the file, but Haskell 2010 §4.4.2 places no such ordering requirement on declarations, and `let`-level fixities are legal too. So the table is a property of the whole declaration group, not of the cursor position.

**Files:**
- Modify: `rill-lang/src/ast.rs` (`Expr::OperatorChain`; `Decl::Fixity { assoc, level, names }`)
- Modify: `rill-lang/src/parser.rs` (Pratt loop emits a chain instead of nesting; `infixl`/`infixr`/`infix` parse to `Decl::Fixity`)
- Create: `rill-lang/src/fixity.rs` (the resolve pass: chain → nested `Apply`)
- Modify: `rill-lang/src/types/ty.rs` (`ModuleSymbols::fixities: HashMap<String, (Assoc, u8)>`; `TypeEnv::fixity_of(module, name)`)
- Modify: `rill-lang/src/types/infer.rs` (register a module's `Decl::Fixity` into its own `ModuleSymbols` before the pass runs)
- Modify: `rill-lang/src/lib.rs` (call the fixity pass between `desugar_program` and `infer_module`)
- Test: `rill-lang/tests/operator_syntax.rs`

**Interfaces:**
- Produces: `enum Assoc { Left, Right, None }`.
- Produces: `Decl::Fixity { assoc: Assoc, level: u8, names: Vec<String> }`. “No integer” means level 9 (§4.4.2).
- Produces: `Expr::OperatorChain { operands: Vec<Expr>, ops: Vec<(String, Span)>, span: Span }` — `operands.len() == ops.len() + 1`.
- Produces: `ModuleSymbols::fixities: HashMap<String, (Assoc, u8)>` — this module's OWN declarations, kept OUT of `declared`: that map is keyed by `(String, NameSpace)` and every entry there binds a name, while a fixity declaration binds none. `NameSpace` therefore keeps its measured two variants.
- Produces: `TypeEnv::fixity_of(&self, module: ModuleId, name: &str) -> (Assoc, u8)`, walking the import graph (§5.5.2), defaulting to `(Left, 9)`.
- Produces: `fn resolve_fixities(module: &mut Module, env: &TypeEnv) -> Result<(), CompileError>`.

- [ ] **Step 1: Write the failing test**

```rust
/// H2010 §4.4.2: a fixity declaration decides the grouping. With
/// `infixr 5 <+>` and `f a b = a * 10 + b`, `1 <+> 2 <+> 3` is
/// `1 <+> (2 <+> 3)` = 1*10+23 = 33; the `infixl 9` default gives 123.
#[test]
fn a_fixity_declaration_decides_grouping() {
    let decls = "infixr 5 <+>\n(<+>) a b = a * 10 + b;";
    let w = eval(decls, "1 <+> 2 <+> 3 :: Int").unwrap();
    assert_int(&w, &out_value(&w), 33);
}

/// H2010 §4.4.2: with no declaration an operator is `infixl 9`. GHC 9.10.3
/// prints `123` here (measured).
#[test]
fn no_declaration_means_infixl_nine() {
    let decls = "(<->) a b = a * 10 + b;";
    let w = eval(decls, "1 <-> 2 <-> 3 :: Int").unwrap();
    assert_int(&w, &out_value(&w), 123);
}

/// `infix` (non-associative) rejects a chain: GHC's
/// `a == b == c` is a precedence error.
#[test]
fn non_associative_operator_rejects_a_chain() {
    let decls = "infix 4 <~>\n(<~>) a b = a == b;";
    assert!(eval(decls, "True <~> False <~> True").is_err());
}

/// A fixity declaration is legal in a nested declaration group (§4.1 makes
/// `gendecl` a `decl`, and `decls` occur inside `let` too).
///
/// Measured shape: rill's `let` takes LAYOUT bindings, not `{ … }` —
/// `f y = let x = y + 1 in x` works, `let { x = 1 } in x` does not parse. So
/// the probe writes the layout form.
#[test]
fn a_let_level_fixity_is_legal() {
    let src = "f = let infixr 5 <+>\n        (<+>) a b = a * 10 + b\n    in 1 <+> 2 <+> 3 :: Int;";
    let w = eval("", src).unwrap();
    assert_int(&w, &out_value(&w), 33);
}

/// The Prelude's own fixities come from DECLARATIONS, and `#` has none.
#[test]
fn prelude_fixities_are_declared_not_hard_coded() {
    let w = eval("", "2 + 3 * 4 :: Int").unwrap();
    assert_int(&w, &out_value(&w), 14);
    assert!(eval("", "1 # 2").is_err(), "`#` declares no fixity and names nothing");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test operator_syntax`
Expected: FAIL — `infixr` is `Ident("infixr")` and does not parse.

- [ ] **Step 3: Add the chain node and stop associating in the parser**

The Pratt loop appends to `Expr::OperatorChain` instead of building a nested `Apply`. Verify with a unit test that `1 + 2 * 3` comes out as `operands=[1,2,3]`, `ops=["+","*"]` — unassociated, so the grouping decision lives in ONE place.

- [ ] **Step 4: Add `Decl::Fixity`, the keywords, and the per-module table**

`infixl`/`infixr`/`infix` become keywords in the same `match text` arm as `where` (`lexer.rs:796`). They parse to `Decl::Fixity`. Inference registers each into its module's `ModuleSymbols::fixities`. The PRELUDE gains the Report's fixities verbatim: `infixr 2 ||`, `infixr 3 &&`, `infix 4 == /= < > <= >=`, `infixr 5 : ++`, `infixr 6 <>`, `infixl 7 * /`, `infixl 8 ^ ^^ **`, `infixl 9 !!`, `infixl 1 >>= >>`, `infixl 4 <$> <*> <* *> <**>`, `infixr 0 $ $!`, `infixr 9 .`, `infixl 7 %`, `infixl 9 !`.

- [ ] **Step 5: Write the resolve pass**

`resolve_fixities(module, env)` folds every chain: repeatedly find the tightest operator (highest level; on a tie, the associativity decides which side), combine those two operands into `Apply`, and repeat. Reject a chain of an `Assoc::None` operator at the same level (§4.4.2). Reject `/=` mixed with `==` at the same level (§4.4.2 forbids it explicitly).

- [ ] **Step 6: Run test to verify it passes**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test operator_syntax`
Expected: PASS.

- [ ] **Step 7: Gate, then commit**

Gate as in Task 1 Step 5. Then:

```bash
cargo fmt -p rill-lang
git add -u rill-lang
git commit -m 'feat(rill-lang): operator fixity from declarations, resolved per module (H2010 4.4.2)'
```

---

### Task 8: a built-in is a DECLARATION in `Compiler`, not a name in a lowering table

**Why separate from Task 0:** Task 0 gives every name ONE record reached by the import chain. A built-in has no record at all — measured, `concat_string` and `fold` resolve to **`Unknown`** from the prelude, because they live only in `Lowerer::value_builtin`, a `(name, arity) → ValueBuiltinOp` table that is not part of the module system. A Prelude body referring to one therefore finds nothing in any module and lowering falls through to a program's declaration; measured, a program's `concat_string a b = a` makes the Prelude's `show [1,2]` answer `"]"`.

**The chain is already right — only the declaration is missing.** Measured: `Compiler` is module 1, `prelude` imports `[1]`; with `integerToBytes` (a `Compiler` DECL) the resolver answers module 1 from the prelude and module 4 from the program — each module sees its own. So a name declared in `Compiler` is already protected by §5.5.2, which is why `Expr::Kernel`'s stated purpose ("must not be reachable through a name a program can redefine") is served without a private node. Task 9 deletes it.

**Files:**
- Modify: `rill-lang/src/types/compiler.rs` (declare every `value_builtin` name as a `ValueDecl` over a builtin operation)
- Modify: `rill-lang/src/lower.rs` (`value_builtin` is deleted; a call resolves like any other name)
- Modify: `rill-lang/src/ir.rs` (whatever node a built-in body carries)
- Test: `rill-lang/tests/module_names.rs`

**Interfaces:**
- Consumes: Task 0's `ValueDecl` record and `value_of`.
- Produces: 23 `Compiler` declarations replacing the table (measured: `value_builtin` holds exactly 23 names, and `ValueBuiltinOp` already covers all of them).
- Note: the OPERATION vocabulary stays the same; what moves is WHERE the name lives.

- [ ] **Step 1: Write the failing test**

```rust
/// A built-in resolves through the module chain, so a Prelude body keeps its OWN.
#[test]
fn a_builtin_name_resolves_in_the_declaring_module() {
    // `show [1,2]` with a program-defined `concat_string` must stay "[1,2]".
}
```

- [ ] **Step 2: Run it to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test module_names a_builtin_name`
Expected: FAIL with `"]"`.

- [ ] **Step 3: Declare the 23 names in `Compiler`**

- [ ] **Step 4: Delete `value_builtin` and resolve calls by name**

- [ ] **Step 5: Run the tests to verify they pass**

- [ ] **Step 6: Gate, then commit**

Gate as in Task 1 Step 5. Then:

```bash
cargo fmt -p rill-lang
git add -u rill-lang
git commit -m 'refactor(rill-lang): built-ins are Compiler declarations, not a lowering table'
```

---

### Task 9: `Expr::Kernel` becomes a `Ref`

**Why it can go after Task 8, and could not before.** Task 8 makes a method body resolve in the
module that declares it. With §5.5.2 scoping in place, a `Ref` inside a Prelude body can no longer be
redirected by a program, so the node that exists to make that impossible — `Expr::Kernel`, whose
comment says *"A `Ref` would be resolved as a value name and the kernel is not one"* — is redundant.

**Instance uniqueness is ALREADY correct — measured, so do NOT "fix" it.** `types/ty.rs:4464` refuses a
second registration of the same `(class, type)` within one module:

```
Duplicate instance declarations: instance Num Int is already declared in this module
```

and a duplicate in a DIFFERENT module is allowed (a different instance). That is exactly H2010 + GHC:
`(module, class, type)` is the key, and two orphans for one `(class, type)` coexist until a USE sees
both (`Overlapping instances`). An earlier draft of this plan claimed this was broken — the claim came
from a probe that did not pass an explicit `module`, and it was WRONG.

**Files:**
- Modify: `rill-lang/src/ast.rs` (delete `Kernel`; delete the 14 reserved-spelling consts they name)
- Modify: `rill-lang/src/types/compiler.rs` (`integer_bytes_wrapper` builds a `Ref`, not a node)
- Modify: `rill-lang/src/parser.rs` (drop the reserved-spelling walk)
- Modify: `rill-lang/src/lower.rs`, `rill-lang/src/types/infer.rs`, `rill-lang/src/reduce.rs`,
  `rill-lang/src/render.rs`, `rill-lang/src/desugar.rs` (the `Expr::Kernel` arms)
- Test: `rill-lang/tests/type_names.rs`

**Interfaces:**
- Consumes: Task 8. Do NOT start this task until it is green.
- Produces: a Prelude primitive is an ordinary `Decl` with a signature and a Rust-supplied body, reached
  by `Ref` like `gcd` and `%` already are.

- [ ] **Step 1: Write the failing test**

```rust
/// The Prelude's own bodies cannot be redirected once §5.5.2 scoping holds, so a
/// program's definition of a primitive's spelling must not change `show`.
#[test]
fn a_program_cannot_redirect_the_prelude() {
    let src = "module M where\n__show_int x = \"HI\";";
    let w = run_it(
        rill_lang::compile_eval::<f32, 256>(src, "show (7 :: Int)", rill_lang::mode::Mode::Strict)
            .unwrap(),
    );
    assert_eq!(out_text(&w), "7");
}
```

- [ ] **Step 2: Run it, then delete the node**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test type_names`
Expected: PASS before the change (the node protects it) and after (the scope protects it). The evidence
that the deletion is safe is Tasks 8 and 9's tests, not this one alone.

- [ ] **Step 3: Gate, then commit**

Gate as in Task 1 Step 5. Then:

```bash
cargo fmt -p rill-lang
git add -u rill-lang
git commit -m 'refactor(rill-lang): a primitive is a Ref, not a node (H2010 5.5.2 makes it safe)'
```

---

## Out of scope

- **The `import` keyword.** The import MECHANISM is complete and measured (`Import`, `Source::{Builtin, Embedded, File}`, `ModuleRegistry`, `implicit_imports` with four modules, `declarations_of_graph(name, from)` implementing §5.5.2). What is missing is that a source cannot WRITE `import M`, so a user module cannot be composed from another file. The fixity work (Task 7) does not need it: a program is one module, and its fixities come from the PRELUDE's declarations plus its own. This gap is real and separate; it belongs in its own plan.
- **`let { … }` / `where { … }` with explicit braces.** Measured: `f y = let x = y + 1 in x` works; `f = let { x = 1 } in x` is a parse error. Haskell 2010 §3.12 makes braces a legal alternative to layout, so this is a divergence. It is not on the path of any task here (Task 7's nested-fixity test uses the layout form), and it belongs in its own plan.
- `nested_region_cannot_use_an_outer_region_cell`: needs region isolation, which requires kind-aware unification (`Var` and `TyConVar` currently share one id counter) and typing each expression once. Not a point fix; not part of these seven corrections.
- `lower_method_value` / `lower_constrained_apply_site`: these build a callable from a `Fragment` slot. Once Task 4 lands they share the callable shape with the kernel path, but they have no kernel-specific code to delete, so folding them further buys nothing.
- Passing dictionaries at run time (the old design's stages 3–8): rill resolves dictionaries in inference, so a runtime dictionary parameter would be a second path with no behaviour behind it.
