# Numeric literal constructors — `IS`/`IP`/`IN`, `I#`, `D#`

> **Status:** design, awaiting approval.
> **Supersedes:** §2.1 of `2026-10-28-rill-lang-literal-markers-design.md` — the
> "a literal is a strict exact value, then `fromInteger`" model. That model left
> the literal as a node with its own typing rule and its own lowering path; this
> one makes a literal **a transformer applied to a constructor-produced value**
> (`fromInteger (IS 42#)`), so the value half is fully typed and only the
> transformer half is class-polymorphic.
> **Terminology (binding on the plan and the code — see §2.1a):**
> `IS`/`IP`/`IN`/`I#`/`D#` are **constructors**; `fromInteger`/`fromRational`
> are **transformers** (ordinary class methods). They are never the same role.
> **Tracked defects this closes or touches:** OD-39 (buffer half), OD-46, OD-57,
> OD-58, and the open `fromInteger` transform reported in this session.

---

## 0. Why (the user's constraint, restated)

The user's diagnosis, twice stated and now the design's premise:

> Trying to keep the old approach to literals is exactly what forced us to
> maintain a multiplicity of typing and evaluation paths. Unifying to
> "either a value (created by its constructor) or a function" simplifies the
> core and removes a whole class of defects.

> `fromInteger` is not a constructor, `IS` (and the others) is.

**Vocabulary, fixed for the whole document, the plan, and the code:**

| Word | Applies to | Never applies to |
|---|---|---|
| **constructor** | `IS`, `IP`, `IN`, `I#`, `D#` | `fromInteger`, `fromRational`, `negate`, `fromIntegral` |
| **transformer** | `fromInteger`, `fromRational` | any data constructor |
| **function / method** | `negate`, `+`, `%`, `fromIntegral`, and the transformers themselves (they are `Num`/`Fractional` methods) | the data constructors |

So: **a literal is sugar over a transformer applied to a constructor-produced
value.** The constructor produces a fully-typed value; `fromInteger`/
`fromRational` are ordinary class methods that widen it. Nothing about a literal
is a special typing path.

---

## 1. Measured facts the design rests on

Every fact below was measured in this session; GHC facts are GHC 9.10.3 on this
machine, rill facts are the current `f83aa50` tree.

### 1.1 How GHC spells a literal in Core (`-ddump-ds`)

```
a = 42                         →  IS 42#
d = 2      :: Int              →  I# 2#
frac = 0.1 :: Double           →  D# 0.1##         (the fromRational FOLDED away)
rat  = 0.1 :: Rational         →  fromRational ($fFractionalRatio $fIntegralInteger) (:% (IS 1#) (IS 10#))
small = 9223372036854775807    →  IS 9223372036854775807#
tick  = 9223372036854775808    →  IP 9223372036854775808
negS  = -42 :: Integer         →  negate $fNumInteger (IS 42#)
negD  = -42.5 :: Double        →  negate $fNumDouble (D# 42.5##)
```

Three consequences, each load-bearing:

1. **A literal is a constructor applied to a payload** — `IS 42#`, not a node
   with a type. The constructor application already HAS a fully determined type.
2. **`IS` does not wrap every integer.** It only holds a machine-word payload;
   `9223372036854775808` is `IP`. The constructor is chosen by the VALUE.
3. **The minus is a separate `negate` call** over the constructed value, not a
   negative literal — so `-42` = `negate (IS 42#)`.

A FOURTH fact, and it is the one that constrains the fractional literal's
payload (measured, `-ddump-ds`):

```
d :: Double;   d = 0.1  →  D# 0.1##      -- `fromRational` FOLDED into the constant
r :: Rational; r = 0.1  →  fromRational … (:% (IS 1#) (IS 10#))
```

So **the fractional literal's payload is an exact ratio, not an `f64`.** `D#`
appears only when the target type is `Double`, and only because GHC's
`Fractional Double` instance folds the conversion. rill already depends on this:
`tests/ratio.rs::a_fractional_literal_in_a_ratio_position_is_an_exact_rational`
pins `0.1 :: Ratio Integer = 1/10`, `lower_fractional_literal` builds the ratio
fields from the exact `BigRational`, and `tests/exact_literals.rs` pins
`1e-99998` as a 99 999-digit denominator — which no `f64` can carry. A `D#`-payload
fractional literal would silently re-baseline all three, so the design forbids it:
the payload is `Ratio` over the integer constructors.


### 1.2 `IS`/`IP`/`IN` are observable, and their payload is not printable

```
5                                →  IS 5
9223372036854775807              →  IS 9223372036854775807
9223372036854775808              →  IP
123456789012345678901234567890   →  IP
-123456789012345678901234567890  →  IN
```

So a constructor choice is part of observable behaviour and is testable, while
`IP`/`IN` carry a payload that only the runtime reads.

**The exact boundary**, measured on both sides:

```
 9223372036854775807  →  IS        (2^63 - 1)
 9223372036854775808  →  IP        (2^63)
-9223372036854775807  →  IS
-9223372036854775808  →  IS        (-2^63 — fits Int# as two's complement)
-9223372036854775809  →  IN
```

So the rule is **"fits in `Int#`"**, not "magnitude below 64 bits": `-2^63`
is `IS` even though its magnitude needs 64 bits. Everything else is `IP` (positive)
or `IN` (negative) over the exact magnitude.

**The `ByteArray#` payload is a magnitude in 8-byte limbs**, measured:

```
2^63                     → IP  8 bytes
2^64                     → IP 16 bytes
2^128                    → IP 24 bytes
123456789012345678901234567890  → IP 16 bytes
-123456789012345678901234567890 → IN 16 bytes
```

i.e. the payload is `ceil(magnitude_bits / 64)` words — the same shape as a
`BigInt`'s limb vector, which is what makes §2.6 possible.

### 1.3 The language has no `#` and no unboxed types today

- `tokenize` accepts identifiers as `[A-Za-z_][A-Za-z0-9_]*` (measured:
  `identifier start = ascii alphabetic or '_'`), so `Int#`/`ByteArray#` are
  a LEX ERROR, and `2#` is a lex error too.
- `data Q = Q Int#;` → `lex error … unexpected character '#'`.
- There is no `newtype` support (`newtype B = B Int;` → parse error
  `expected Eq, found Semi`), so every wrapper here is `data`.
- A record needs no constructor name: `data Ratio a = { num: a, den: a }`. The
  form `data R = R { … }` does not parse. A constructor with positional fields
  does: `data Box a = Box a`.
- A DATA FIELD may name an opaque type (measured: `data P; data B = B P;` →
  ACCEPT). That is the mechanism `IS` needs for its payload.

### 1.4 Opaque values are produced only by the runtime

`data World;` and `ValueConstOpaque` establish the precedent: a type with no
constructors, whose values only the runtime creates. `Int#`/`ByteArray#` are
that kind of type — no program text can spell one; the runtime produces them as
literal payloads.

### 1.5 The current literal path, and why it is the multiplicity

```
IntegerLit   → infer_literal (own typing rule, own Residual)
             → lower_integer_literal  → ValueConstInteger → Value::Integer(BigInt)
FractionalLit→ infer_literal (own typing rule, own Residual)
             → lower_fractional_literal → ValueConstRational/ValueFromRational
```

Supporting maps that exist only because a literal is special: `literal_vars`,
`literal_tys`, `literal_instances`, plus the `literal: bool` on `Residual`.

### 1.6 `fromInteger` works when written by hand, and has ONE defect

```
fromInteger 1 + fromInteger 2                     → ACCEPT
explicit at Integer/Int/Double/Ratio Int          → ACCEPT (GHC agrees: 5, 5, 5.0, 5 % 1)
numerator ((1::Integer) % fromInteger 2)          → REJECT
   "cannot resolve method `fromInteger` of `Num`: the expected type is not concrete"
```

GHC accepts the last one (`1`). The mechanism is NOT "take the type from the
argument": `fromInteger`'s argument is ALWAYS `Integer`, so doing that would pin
`a := Integer` and break `fromInteger 3 :: Double`. What GHC does is leave `a`
as a wanted constraint on the **enclosing position** (`%`'s second operand shares
`%`'s `a`), and default it at the end of the module if nothing settles it.

In rill the abort happens at the method site (`infer.rs:6453-6458`): when
`exp` is unresolved and `method_dispatch_key` cannot pick an instance, the site
ERRORS instead of emitting a residual. The fix is therefore "defer, do not
abort" — emit the `C a` demand and let `discharge_residuals` /
`default_residuals` spend it. That is the same three-stage machinery the rest of
the design leans on, and it is the riskiest code in the crate (declaration
groups, placeholders, parking), which is why §2.2 puts it in **step 2** — the
only step that routes every literal through it.

It must still be MERELY reported in step 1 as a known-red measurement, because
step 1's gate is "no change to the existing failure set" (§8).


---

## 2. Design

### 2.1 The target invariant

> Every expression is either a value — produced by applying a constructor — or a
> function. There is no third kind.

A literal is therefore not a third kind; it is the first, spelled with the
constructor GHC uses.

### 2.1a Three roles, never interchangeable

A recurring misreading — including by a reviewer of this document — is to file
`fromInteger`/`fromRational` under "constructors". They are not. The three roles
are distinct, and only the first produces a value of a numeric type:

| Role | Names | Kind | What it does | Can a program forge one? |
|---|---|---|---|---|
| **Literal constructor** | `IS`, `IP`, `IN`, `I#`, `D#` | data constructors | produce the VALUE of a primitive-carrying representation (in the target state, `Integer`/`Int`/`Double` as ADTs) | `IS`/`IP`/`IN`/`I#`/`D#`: **no** — only a literal payload the runtime builds (§1.4); the types are opaque so no text can spell a payload |
| **Transformer** | `fromInteger`, `fromRational` | ordinary class METHODS (`Num`/`Fractional`) | take a constructor-built value of the exact type and produce a value of the TARGET type by a class instance | yes — they are ordinary functions (§1.6 measures calling them by hand) |
| **Operator / function** | `negate`, `+`, `%`, `fromIntegral` | ordinary functions and class methods | consume values, produce values | yes |

The distinction is not cosmetic; it decides the typing rule:

- A **constructor application** has a type that is FULLY DETERMINED before any
  class question is asked — `IS 42#` is `Integer`, period. That is precisely
  why routing literals through constructors removes the "expected type is not
  concrete" class of defect.
- A **transformer application** is class-polymorphic: `fromInteger :: Integer ->
  a` has an `a` that unification (or defaulting) must settle. That is why it
  cannot be the thing a literal "is" — a literal whose type is still open is
  the defect this design exists to remove.

So the shape of a literal is **transformer applied to constructor**:

```
42  ≙  fromInteger (IS 42#)      -- `IS 42#` is a determined value; `fromInteger` widens it
0.1 ≙  fromRational (:% 1# 10#)  -- the payload is an EXACT ratio, not an f64
-42 ≙  negate (fromInteger (IS 42#))
```

`fromInteger (IS 42#)` is a FUNCTION APPLICATION whose argument is a
constructor-produced value. Calling the whole thing "a constructor" is exactly
the dual-role confusion that produces the multiple typing paths.

**Review check.** Any sentence in the plan or the code that says `fromInteger`
"constructs" a value, or that a literal "is" `fromInteger`, is wrong: the
constructor constructs, the transformer converts.


### 2.2 The three steps (the user's order, kept)

| Step | Content | Gate |
|---|---|---|
| **1** | Primitive structure exists and is provable **in parallel** with the current literal path: new syntax `2#`/`2.5##`, the opaque primitives, the `unbox*`/`box*` transforms, and the two functions that PROVE the constructor-choice rule. No ADT, nothing old removed. | New test files only; the failing-name set must not grow. |
| **2** | Computation and typing move onto the constructors: a literal desugars to a **transformer applied to a constructor application** (`fromInteger (IS 42#)`), `negate` handles the sign. | The 6 declaration-group invariants stay green; the gate does not grow. |
| **3** | The old literal infrastructure is deleted: `infer_literal`, `literal_vars`, `literal_tys`, `literal_instances`, `literal: bool`. | The gate does not grow; the deleted names have no remaining reference. |

Step 1 is deliberately a PARALLEL structure — a new representation that nothing
old depends on — so it can be proven by its own tests before anything is
rewired. That is the user's requirement, and it is also the only way to keep the
gate honest while the representation is in flux.

### 2.3 Step 1, concretely

**No ADT in step 1.** An earlier draft introduced an `IntegerRep` ADT to keep
step 1 parallel, because a second `data Integer` today silently denotes a
different type (measured: `Con("Integer", [])` does not unify with the scalar
leaf `ValueTy::Integer`). That layer is unnecessary: what step 1 must prove is
the CONSTRUCTOR-CHOICE RULE, and a rule can be proven by a function over the
existing `Integer`. Dropping the ADT also removes a rename that step 2 would
have to undo.

So step 1 adds primitives, syntax and transformations — no wrapper types:

```
data Int#;          -- opaque
data ByteArray#;    -- opaque, a real byte container (arithmetic is BigInt's)
data Double#;       -- opaque
```

**Primitives.** The three opaque types go in the prelude beside `World`. They are
opaque in the established sense: no program text constructs one; the runtime
produces them (as a literal payload) and the `unbox*` transforms consume them.
No FFI scalar-ness, no buffer element-ness.

**Two lexical rules, both new and both measured as absent today.** The lexer
accepts identifiers as `[A-Za-z_][A-Za-z0-9_]*`, so `#` is currently a lex error
everywhere (`unexpected character`), which means neither `Int#` nor `2#` can be
written at all:

1. **A trailing `#` on an identifier** makes it a PRIMITIVE type name (`Int#`,
   `ByteArray#`, `Double#`). Interior `#` stays illegal, so the only new
   identifier shape is `<name>#`, which is GHC's convention.
2. **A `#` suffix on a numeric literal** makes it a primitive payload (`2#`,
   `2.5##`). This is handled in the digit branch, before identifiers are
   considered, so the two rules cannot collide.

Block comments (`{-# … #-}`) are recognised before both and are unaffected.

### 2.6 `ByteArray#`'s mathematics is `BigInt`

The user's refinement, and it removes both the encoding question and a whole
class of divergence. `ByteArray#` is not given independent arithmetic: its
mathematics IS `BigInt`'s, so the two representations cannot disagree.

| GHC concept | rill implementation | Why it is exact |
|---|---|---|
| `IP`/`IN` payload: magnitude in 8-byte limbs | `Vec<u8>` of the magnitude, big-endian, **padded to a multiple of 8 bytes** (`BigInt::magnitude().to_bytes_be()` zero-extended) | the byte string IS the magnitude; no arithmetic is ever performed on it |
| `magnitude bits` (GHC's `integerSizeInBase#`) | `BigInt::bits()` | `num-bigint` exposes the same quantity directly |
| `sizeofByteArray#` | `bytes.len()` | `ceil(bits / 64) * 8`, matching the limb lengths measured in §1.2 |

**The padding is normative, and measured.** `to_bytes_be()` alone gives the
MINIMAL byte string (`2^64` → 9 bytes, `2^128` → 17, the 97-bit value → 13),
which does not match GHC, whose `IP` is `ceil(bits/64)` 8-byte limbs
(→ 16, 24, 16). So the conversion zero-extends to the word boundary:

```
BigInt  --to_bytes_be, pad to ceil(len/8)*8-->  ByteArray#
```

| "does it fit `Int#`?" (the `IS` test) | `BigInt::to_i64().is_some()` | measured boundary is exactly `i64`'s range, `-2^63` included |

So `ByteArray#` is a **physically real byte container** (as the user asked),
while everything mathematical about it — comparison, arithmetic, the `IS`→`IP`
promotion, the round trip back to a boxed `Integer` — is a `BigInt` operation on
a value decoded from those bytes. One arithmetic implementation, two
representations of the same magnitude, and the bytes are the container rather
than a second source of truth.

Concretely, the only conversion sites are:

```
BigInt      --to_bytes_be-->  ByteArray#     (IP/IN construction)
ByteArray#  --from_bytes_be->  BigInt        (any arithmetic, or to show it)
BigInt      --to_i64------->  Int#           (IS construction; None → IP/IN)
int64       --as i64------->  Int#           (Int# construction)
```

`BigInt` owns the mathematics; `ByteArray#` owns the bytes. Neither can drift
from the other, because the byte form carries no arithmetic of its own.

**Syntax.** Two new lexical forms, exactly GHC's:

- `<digits>#` — an `Int#` literal (`2#`, `123456789012345678901234567890#`);
  out of `i64` range is a lex-time error naming the primitive's width, because
  an `Int#` payload that does not fit is not a value of the type at all.
- `<digits>.<digits>##` — a `Double#` literal (`2.5##`, `0.1##`); it is the
  primitive payload a `Double`-targeted conversion consumes. It is NOT what a
  fractional literal carries: that payload is an exact ratio (§1.1).

**Constructor selection is by VALUE**, and the rule is "fits `Int#`", not
"magnitude below 64 bits" (§1.2): `Int#` fits → `IS Int#` (`-2^63` included);
positive and too large → `IP ByteArray#`; negative and too small →
`IN ByteArray#`. Sign is NOT part of `IS`; `-42` is `negate (IS 42#)`.

`Int#` is the 64-bit machine integer, and `BigInt::to_i64()` is its ONE test and
its ONE producer. So `IS`'s payload is unboxed in exactly GHC's sense — a
short-circuit from the exact `BigInt` the lexer read to the machine word, not a
boxed value in disguise.

**Transforms**, ordinary prelude functions (this is what the user asked for —
the transformers participate in step 1):

```
unboxInt    : Int -> Int#            boxInt    : Int# -> Int
unboxDouble : Double -> Double#      boxDouble : Double# -> Double
```

**The constructor-choice rule is proven by a FUNCTION, because step 1 has no
ADT.** Two ordinary prelude functions make the rule observable and testable
against the existing `Integer` leaf, so the boundary is pinned before any ADT
exists:

```
integerTag            : Integer -> Int     -- 0 = fits Int# (would be IS), 1 = IP, 2 = IN
integerMagnitudeBytes : Integer -> Int     -- the ByteArray# length: ceil(bits/64)*8
```

`integerTag` is the whole rule in one place: `to_i64().is_some()` → `0`, else
`sign()` → `1`/`2`. `integerMagnitudeBytes` pins the limb length GHC's `IP`
has (§1.2), so the padding rule (§2.6) is tested before any constructor can
carry a payload.

This is why step 1 needs no `IntegerRep`: the thing worth proving is the RULE,
and a rule is a function. The constructors themselves (`IS`/`IP`/`IN`) are born
in step 2 with their real name, at the same moment the scalar leaf is removed —
so the name `Integer` never denotes two types at once.

**Spellability, decided and measured.** In the TARGET state `IS`/`IP`/`IN`/
`I#`/`D#` are ordinary `data` constructors over the primitives, so they will be
resolvable names in the value namespace — measured on an equivalent declaration:
`data R = IS Int; f :: R; f = IS 5;` → ACCEPT (a constructor application is
`Expr::Apply{name}` like any other). Step 1 declares none of them, so nothing is
spellable yet; the measurement fixes what step 2 will get.

What no program can spell is a **payload**: `Int#`, `ByteArray#`, `Double#` are
OPAQUE (§1.4), so there is no source text that produces one. That gives step 1 a
clean partition, and it is what makes the parallel structure honest:

| Spelled in source | Allowed? | Why |
|---|---|---|
| `IS 5` (payload `Int`, boxed) | yes, but it is a DIFFERENT constructor from the literal's | it is an ordinary user constructor over `Int` |
| the literal's `IS <Int#>` | no — only the literal payload builder produces it | `Int#` is opaque |
| `IS` applied to an out-of-range word | unreachable from source; the check is a runtime/lowering invariant | an out-of-`i64` `2#` is already a LEX error |

So step 2 does NOT need a new AST node to keep the literal's constructor
unforgeable; it needs the constructor to take the OPAQUE primitive, which no
source can spell. That removes the "new core node" claim of an earlier draft.

`fromInteger`/`fromRational` remain fully spellable — they are methods, and §1.6
measures calling them by hand.


**What step 1 does NOT do.** No literal is rewritten, no inference rule changes,
no lowering change for the existing nodes, and `Integer`/`Int`/`Double` keep
their current representation. The new structure is reachable only through the
new syntax, the new names, and the `unbox*`/`box*` transforms.

### 2.4 Step 2, concretely

- `Expr::IntegerLit(BigInt, Span)` desugars (in `desugar`, the one pass that owns
  surface-to-core rewrites) to a **transformer application over a constructor
  application**:
  `Apply { name: "fromInteger", args: [<IS/IP/IN carrying an opaque payload>] }`.
  The inner node is an ordinary constructor application; what makes it
  unforgeable is that its payload type is OPAQUE (§2.3), not a hidden AST node.
  The outer node is the ordinary `Num` method.
- `Expr::FractionalLit(..)` desugars to `fromRational (… )` where the payload is
  the exact ratio `:% num den` built from the integer constructors (measured
  Core in §1.1), the `Fractional` method outside.
- `Expr::Neg(IntegerLit)` desugars to `negate (…)` over the transformer
  application, matching Core's `negate $fNumInteger (IS 42#)`.
- `infer_literal` disappears. The literal no longer has a type of its own to
  infer: the CONSTRUCTOR application is fully typed (`Integer`), and the
  only open question left is the transformer's `a`, which unification or
  defaulting settles like any other method call. `Integer` becomes
  `Con("Integer", [])`, and the scalar leaf is removed in the same change.

**`Int` and `Double`: measured, and the answer is NARROW.** Only `Integer`'s
representation changes in step 2. `Int` and `Double` literals keep their current
scalar leaves and merely route through `fromInteger`, because `Double` carries
two system-wide roles that a `Con` would have to re-earn:

- `Double` is the ONLY buffer element (`types/ty.rs:3576`, `buffer_element_ty`) —
  the runtime materialises every sample as `Value::Double`.
- `Double` is an FFI scalar (`types/ty.rs:2011`), and the primitives are
  explicitly neither (§2.3).

Measured: `data Double = D Double;` still ACCEPTS `FixedBuffer Double` and a
`foreign sine : Double -> …` signature — but NOT because the ADT is a buffer
element: the registry still resolves the NAME `Double` to the scalar leaf, so the
name denotes two types. That is the dual-representation trap §2.3 avoids for
`Integer` by removing the leaf and introducing the ADT in ONE change. Making
`Double` a real ADT is therefore a SEPARATE, larger change (~227
`ValueTy::Double` sites, ~40 `Value::Double`), owned by its own design. Step 1
declares no `D#` either; the `Double#` primitive and `unboxDouble`/`boxDouble`
are enough.

**Pattern literals are in step 2 too.** `Pattern::IntegerLit` /
`Pattern::FractionalLit` have their own typing rule
(`check_scalar_pattern`; fractional patterns are pinned to `Double`, measured:
`f :: Ratio Integer -> Bool; f 0.5 = True` → `cannot unify Ratio [Integer] with
Double`, a divergence) and their own lowering (`lower_pattern_test`). If they are
left alone, a second literal path survives step 3 — which contradicts §3's "one
typing rule". They are re-routed through the same constructors in step 2.

- The `fromInteger`-with-unknown-expectation defect (§1.6) must be fixed here at
  the latest, because this step routes every literal through that transformer.

### 2.5 Step 3, concretely

Delete `infer_literal`, `ctx.literal_vars`, `ctx.literal_tys`,
`ctx.literal_instances`, `Residual.literal`, `lower_integer_literal`,
`lower_fractional_literal`, `literal_instance`, and `literal_types`. The
`ValueConstInteger`/`ValueFromInteger`/`ValueConstRational`/`ValueFromRational`
instructions go with them, replaced by the constructor instructions
(`ValueConstructSum` with the payload, plus the primitives' own construction).

---

## 3. What this buys, stated as acceptance

- A literal has ONE typing rule: the constructor application's. There is no site
  that must "guess an expected type" for a literal.
- A literal has ONE lowering path: construct, then widen by a function.
- `Integer`'s internal representation becomes observable and testable (`IS` vs
  `IP` vs `IN`), exactly as in GHC, while its VALUE semantics are unchanged
  (`BigInt` precision: the suite's 30-digit literals stay exact — 107 test
  sites).
- `negate` and the sign stop being a special case of literals.

---

## 4. Non-goals

- No performance work. `IP`/`IN` payloads stay a runtime detail.
- No `ByteArray#` surface beyond what `IP`/`IN` need: no `indexIntArray#`, no
  mutable arrays, no `newtype`.
- No rewrite of `String`/`Char` (OD-20) and no `[t]` instance head (OD-19).
- No other literal kinds (string, char) in these three steps.

---

## 5. Risks, each with its measurement

| Risk | Measurement |
|---|---|
| `Int#`/`ByteArray#` collide with existing parsing or a name in the prelude | `grep` for the names + a lexer/parse test; a `data Int#;` declaration must be the only definition |
| The constructor choice diverges from GHC's boundary | `integerTag` is pinned by a test: `9223372036854775807` → `0` (IS), `9223372036854775808` → `1` (IP), `-2^63` → `0` (IS), `-2^63-1` → `2` (IN) (§1.2) |
| The new primitives drift from the old leaf (two truths) | `boxInt (unboxInt x) == x` and `boxDouble (unboxDouble x) == x`, plus `integerTag`/`integerMagnitudeBytes` agreeing with the existing literal value for small, `i64`-boundary and 30-digit values |
| `ByteArray#` and `BigInt` disagree about a magnitude | they cannot: the bytes are produced from `BigInt` and only ever decoded back into one (§2.6). The test is `BigInt → bytes → BigInt` identity over the boundary values |
| `IP`'s byte length diverges from GHC's limb count | the measured lengths in §1.2 (`2^63→8`, `2^64→16`, `2^128→24`) are pinned as expected values |
| Step 2 changes numeric results | every existing numeric test must keep its exact expected value; a change is a failure, not a new baseline |
| The `fromInteger` defect hides until step 2 | it is reproduced in step 1 as a test (`numerator ((1::Integer) % fromInteger 2)` → `1`) |

---

## 6. Decisions taken, and what is left

**Settled by the conversation, recorded here as the author's calls:**

1. **`ByteArray#` is physically a real byte container** whose mathematics is
   `BigInt` (§2.6). The bytes are the magnitude; arithmetic decodes to `BigInt`
   and never operates on the bytes directly. This answers what was open
   question 1 — and it is the user's own refinement.
2. **`IS`'s payload is `Int#`**, produced by `BigInt::to_i64()` and consumed by
   the same test. What was open question 2.
3. **Step 1 declares NO wrapper ADT.** An earlier draft named one `IntegerRep`
   to keep step 1 parallel; it is dropped. What step 1 must prove is the
   constructor-choice RULE, and a rule is provable by a function over the
   existing `Integer` (`integerTag`, `integerMagnitudeBytes`). This also removes
   a rename step 2 would have had to undo. Measured reason the ADT could not
   simply be called `Integer` in step 1: a second `data Integer` today silently
   denotes a DIFFERENT type (`Con("Integer", [])` does not unify with the scalar
   leaf `ValueTy::Integer`) — so the ADT is introduced in step 2 in the same
   change that removes the leaf, and the name never denotes two types.

**Still open — needs a decision before step 2 planning:**

4. **`D#`'s introduction.** `D#` exists in GHC and the `Double`-targeted
   conversion uses it, but step 1 needs only the `Double#` primitive and
   `unboxDouble`/`boxDouble`. Introduce `D#` with the other constructors in
   step 2, or earlier?

6. **`Int`/`Double` as ADTs — explicitly OUT of these three steps.** They keep
   their scalar leaves; only `Integer` becomes a `Con`. Measured reason in §2.4:
   `Double` is the only buffer element and an FFI scalar, and a `data Double`
   today silently denotes two types. Making them real ADTs is a separate design
   (~227 sites).


---

## 7. Sizing

| Step | Files touched | Rough size |
|---|---|---|
| 1 | `lexer.rs` (two literal forms), `types/ty.rs` (three opaque declarations + the transform signatures), `ast.rs`/`lower.rs`/`ir.rs` (the four kernels), `backend/interp.rs`, `arena.rs` (an `Int#`/`ByteArray#`/`Double#` payload) | new surface ~250–400 lines, no deletions, no ADT |
| 2 | `desugar.rs`, `types/infer.rs` (the `fromInteger` deferral, `infer_literal` removal, pattern literals), `lower.rs`, `ir.rs`, `backend/interp.rs`, `types/ty.rs`, `ast.rs`/`render.rs` if the core node needs spelling | a rewrite of ~600–900 lines, net negative |
| 3 | deletions only | −400 to −700 lines |

`arena.rs` is in step 1 because the primitives need a physical payload: GHC keeps
`Int#` as a machine word and `ByteArray#` as limbs, and after §2.6 those limbs
are `BigInt`'s own bytes. A payload variant that stores `Vec<u8>` is what keeps
`ByteArray#` a container rather than a name for a second bignum.

---

## 8. What step 1's tests must prove

**Gates — the honest baseline, measured on `f83aa50` (tree clean):**

```
cargo test -p rill-lang --features dsp --no-fail-fast
   → passed 1259, failed 26 (27 test names)
cargo test -p rill-lang --features dsp --test declaration_groups
   → 5 passed, 1 FAILED (`a_class_demand_survives_a_let_group`)
```

So "the 6 invariants stay green" and "the suite keeps its count" cannot be read
literally: one invariant is ALREADY red, and it is a literal/class-demand defect
in exactly the area being rewritten.

**The gate is therefore a set comparison, never a count:**

> The set of failing test NAMES must not grow relative to
> `/tmp/opencode/g_bc.txt` (the 27 names above), and every test that passes on
> `f83aa50` must still pass. A name that turns green is progress and is
> recorded; a name that appears is a regression and stops the step.

`a_class_demand_survives_a_let_group` may legitimately turn green in step 2 —
that is the defect the design targets. Turning it green in step 1 is not
required.

Each row below is a test, and the right-hand column is the reason it exists.

| Test | Expected | What it forbids |
|---|---|---|
| `integerTag 9223372036854775807` | `0` (IS) | an off-by-one boundary |
| `integerTag (-9223372036854775808)` | `0` (IS) — **not** `2` | "magnitude < 64 bits" used as the test (§1.2) |
| `integerTag 9223372036854775808` | `1` (IP) | a boundary that forgets the positive side |
| `integerTag (-9223372036854775809)` | `2` (IN) | a boundary that forgets the negative side |
| `integerMagnitudeBytes 2^63` | `8` | a limb-encoding divergence |
| `integerMagnitudeBytes 2^64` / `2^128` | `16` / `24` | a minimal-bytes (unpadded) conversion |
| `BigInt → ByteArray# → BigInt` is the identity | equal | two truths for one magnitude |
| `boxInt (unboxInt x) == x`, `boxDouble (unboxDouble x) == x` | equal | the primitives drifting from the existing leaves |
| `2#` outside `i64` is rejected | loud LEX error | a truncated primitive payload |
| a hand-written `fromInteger 1 + fromInteger 2` | ACCEPT | the transformer's path (§1.6) |
| `0.1 :: Ratio Integer` is still exactly `1/10` | `1/10` | a `D#`-payload fractional literal sneaking in (§1.1) |
| `1e-99998`'s denominator is 99 999 digits | 99 999 | `f64` replacing the exact ratio |

The last three rows are why step 1 exists in parallel: they pin the transformer
path and the exactness guarantees BEFORE any literal is routed through it.
`numerator ((1::Integer) % fromInteger 2)` is deliberately NOT in step 1's gate —
it stays red until step 2 fixes the deferral (§1.6), and it is recorded here as
the known-red measurement that motivates that fix.


