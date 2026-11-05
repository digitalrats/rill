# `Thunk` as a Binary Arrow

**Status:** design note for
`docs/superpowers/plans/2026-11-05-thunk-as-binary-arrow.md`.
**Measured on:** rill `feature/rill-lang-haskell2010-conformance`, GHC 9.10.3.

## The claim

`ValueTy::Thunk` is the TYPE-LEVEL encoding of a function type. It is currently
spelled `Thunk(Vec<ValueTy>, Vec<ValueTy>)` — an argument vector and a result
vector — and that spelling encodes four different things in one variant. It
should be `Thunk(Box<ValueTy>, Box<ValueTy>)`, i.e. exactly GHC's `* -> *`: one
argument type, one result type.

`Thunk` is not "a function in the program". It is how a function TYPE is spelled
in the type checker and in lowering's type records. The IR has its own, separate
representation of arity, and this change does not touch it (see §8).

## What the vector form actually encodes

| Meaning | Spelling | Where |
|---|---|---|
| an arrow | `Thunk([a], [r])` | everywhere |
| a FLAT n-ary function | `Thunk([a, b], [r])` | one site: `lower.rs:6760` |
| a constant | `Thunk([], [t])` | `ty.rs:152` (`const_ty`, dead) |
| "not known yet" | `Thunk([], [])` | never constructed (§4) |

Four meanings, one variant, and nothing in the variant says which one it is.

## The measurements

### 1. The result vector is not arity — it is ignored

`Ty::arity_out()` (`ty.rs:214`) returns `1` unconditionally. If the result vector
expressed arity, this would have to read it. The vector is decorative: every
reader takes `.first()` or `.is_empty()`.

### 2. The flat form is produced by exactly one site

`lower.rs:6760`:

```rust
let fexp = ValueTy::Thunk(vec![zt.clone(), elem], vec![zt.clone()]);
```

Every other construction is nested unary. So the "flat n-ary" spelling is one
site's local habit, not a representation the codebase relies on.

### 3. No site ever builds more than one result

Measured: the only matches for a multi-element result vector are the same single
line. `Thunk`'s second component is, in practice, always exactly one type.

### 4. "Not known yet" is already `Var`, and the empty form is never built

`is_unknown_thunk` (`infer.rs:10688`) looks for `Thunk([], [])` and is documented
as "the empty `Thunk` a bare named definition reference carries". Measured:

- `grep -rn 'Thunk(vec![], vec![])' rill-lang/src/` → **no construction**;
- a bare reference to `double x = x * 2.0` types as
  `Thunk([Var(7)], [Var(7)])` — a REAL arrow over unresolved variables;
- a constant `c = 1.5` types as plain `Double`.

So "the type is not known yet" is `ValueTy::Var`, exactly GHC's `a` in
`id :: a -> a`. No sentinel is needed, and the empty-argument form — which a
binary variant cannot express at all — is dead.

Note on the analogy: Scala's `Nothing` is a BOTTOM type (Haskell's `Void`), not
an "unknown" marker, so it is not the right model for this state.

### 5. Three flatten copies reconcile two spellings of one thing

| Copy | Location |
|---|---|
| `flatten_thunk` | `types/ty.rs:5245` |
| `flatten_thunk` | `types/infer.rs:1059` |
| `flatten_value_thunk` | `lower.rs:586` |

The lowering copy's doc comment says it "mirrors `types::infer::flatten_thunk`",
and `lower.rs:607` adds `is_curried_thunk` — a predicate that exists only because
a flat `Thunk` and a curried nest are two spellings of one concept. With a binary
variant there is nothing to flatten: nesting IS the arity.

### 6. `lam_count` is a fourth arity, and it diverges from the type

`Scheme::lam_count` has 45 mentions (42 in `infer.rs`, 3 in `ty.rs`). It counts
the λs of a definition's HEAD, which is not its type's arity. Measured on GHC
9.10.3:

```haskell
f :: Double -> (Double -> Double)
f x = \y -> x + y
g :: Double
g = f 1.0 2.0     -- ACCEPTED
```

`lam_count` is `1` here (one λ in the head); the type has two arrows; GHC accepts
the two-argument call. Any code that treats `lam_count` as the call's arity
therefore rejects a valid program. Arity belongs to the TYPE.

### 7. Target

```rust
Thunk(Box<ValueTy>, Box<ValueTy>)
```

- an arrow is `Thunk(a, r)`;
- n-arity is NESTING (`\x -> \y -> r` is `Thunk(a, Thunk(b, r))`);
- a constant is not a function at all (see §9);
- "not known yet" is `Var`, and the empty form is inexpressible.

### 8. The IR is a separate level and is not touched

`FuncSig { value_ins: usize }` is a FRAME SIZE, not a type, and `run_call`
(`interp.rs:7119`) reads it. Measured: inside a program `value_ins` is ALWAYS `0`
or `1`, because the parser curries every application — `f x y z; f 1.0 2.0 3.0`,
`(f 1.0) 2.0 3.0` and `compose f g = \x -> f (g x)` each lower to ONE fragment
with `value_ins == 1`. It is the redundant bit "is the type a `Thunk`": one bit,
stored twice.

It is NOT dead: `run_call` splits the lazy env record by it
(`fields.len() - value_ins`) and bounds the argument copy (`take(value_ins)`).

The measurement above says what the field IS, not what it should be. `emit_call`
(`lower.rs:1158`) decomposes a multi-argument call into nested unary dispatches,
because `apply_callable` takes one argument; `run_call` then reads
`value_ins` as a COUNT. So the field counts arguments while every dispatch is a
chain of unary applications, and inside a program the count can only be `0` or
`1`. `build_ffi_arrow` (`lower.rs:8999`) is the one writer that computes it from
a SIGNATURE instead of a call shape, so it is where the mismatch becomes
writeable. FFI is the symptom, not the evidence: an operation over two buffers
exists (`lerp a b = a + b`) and lowers to `ValueBufferBin { dst, op, a, b }`, an
instruction over two registers with every fragment at `value_ins == 0`. See the
gap row for the full argument.
Two neighbouring fields ARE dead:

- `ValueFunc { arity: usize }` — `Ir::value_funcs` is `Vec::new()` at every one
  of its 12 construction sites and has no `.push` anywhere;
- `FragmentIr::output_value_regs` is a `Vec<usize>` read only as `.first()` /
  `.is_empty()` (`interp.rs:7202, 7209`).

All three are recorded as gaps, not fixed here: the first needs an explicit FFI
decision (all 24 `foreign` declarations take at most ONE `FixedBuffer`
argument, so `n_buf_args ∈ {0, 1}` today, but that is a property of the current
catalog, not of the design).

### 9. A constant is not `Thunk[Void, a]`

A constant IS the degenerate arrow: `Void -> a` and `a` are isomorphic
(`to x _ = x`; `from f = f undefined`), so "you can get an `a` out of it, but it
can be applied to nothing" describes it correctly. GHC nevertheless types a
constant as `a`. Measured on GHC 9.10.3, both sides typecheck in one module
(`c :: Double`, `d :: Void -> Double`), and `:t c` still says `Double`.

The reason is the direction of the isomorphism: `from` needs
`undefined :: Void` — a lie, since `Void` is uninhabited. Choosing the right-hand
side costs FORCEABILITY: a `Double` thunk can be forced; a `Void -> Double`
function is forced only when applied, and it can never be applied.

rill matches GHC: `c = 1.5` evaluates to `Value::Double(1.5)` with
`is_callable == false`, and `apply_callable` is unary, so a nullary callable is
inexpressible at run time. Encoding a constant as `Thunk[Void, a]` would
therefore be a lossy spelling of something already represented correctly.

`ValueTy::const_ty` (`ty.rs:152`) returns the nullary `Thunk([], [t])` and has
zero callers — measured, its only occurrence is its own definition.

## Consequence

`Thunk` becomes a total, faithful encoding of `* -> *`. The change deletes:
one flat construction site, three flatten copies, `is_curried_thunk`,
`is_unknown_thunk`, `const_ty`, and `Scheme::lam_count`. Call arity is read from
the type, which is the only place it can be read correctly.
