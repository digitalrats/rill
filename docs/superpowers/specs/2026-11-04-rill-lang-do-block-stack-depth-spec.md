# rill-lang: stack depth grows with PROGRAM LENGTH (OD-73)

> **Status:** Defect measured and specified; NOT fixed.
> **Date:** 2026-11-04
> **Trigger:** `complete_iterate_take` overflowed (OD-72) and the fix revealed
> that a DIFFERENT, pre-existing limit makes ordinary programs un-compilable.
> **Registry:** `OD-73` in `docs/superpowers/DOCS-GAPS.md`.

---

## 1. The claim, stated so it can be falsified

**Compiling a program costs stack proportional to the number of statements in a
`do` block.** Not to its nesting depth (a `do` block is flat source), not to type
complexity — to its LENGTH.

Measured on `310423e` (after OD-72 was closed), one compile per process, no
caching between measurements:

| statements `n` | max depth in `infer_expr_expected_inner` | stack used |
|---|---|---|
| 1 | 8 | 456 KiB |
| 4 | 14 | 775 KiB |
| 8 | 22 | 1.21 MiB |
| 16 | 38 | 2.04 MiB |
| 32 | 70 | 3.75 MiB |

Two exact regularities:

1. **depth = 2n + 6** — a straight line, no curvature at n = 32.
2. **110 KiB per statement**, identical for every interval (n→n+1, 1→4, 16→32).

The second number is what makes this a defect rather than an observation: the
cost does not amortise. Measured against a default test-thread stack, the
threshold is between **4 and 8 statements**:

```
n=4    ok        (456 KiB used)
n=8    SIGABRT   fatal runtime error: stack overflow
n=16   SIGABRT
n=32   SIGABRT
```

Eight statements in a `do` block — the minimum size of a useful program — are
already enough to crash the compiler on a default stack.

---

## 2. What the growth is NOT

Four controls, same harness, same probe. Each constructs N elements and reports
the same depth counter.

| construct | depth at n=1 | n=4 | n=16 | n=32 | growth |
|---|---|---|---|---|---|
| `do { s; … }` | 8 | 14 | 38 | 70 | **2n + 6** |
| nested `case` | 8 | 8 | 18 | 34 | n + 2 |
| nested `let` | 8 | — (rejected) | — | — | none (fixed 8) |
| a flat list literal of N elements | 8 | 8 | 8 | 8 | **none** |

So the cost is **not** "AST size". A 32-element list literal is a wide AST node
and costs nothing extra; a 32-statement `do` block is the same amount of source
and costs 70 levels. The growth tracks **nesting depth of the desugared form**,
and `do` is the construct whose desugaring nests one level per statement.

---

## 3. Root cause: `do` desugars to a right-nested chain

`parser.rs` (`parse_do`, the `for s in stmts.iter().rev()` loop) folds a `do`
block right-to-left:

```
do { s1; s2; …; sn; return () }
  ≡  bind s1 (\_ -> bind s2 (\_ -> … bind sn (\_ -> return ()) … ))
```

That is the Haskell 2010 §3.14 translation and it is correct. What is **not**
correct is that `Bind`'s lambda is *not* lazy: every statement contributes

- one `Expr::Apply` (`bind`),
- one `Expr::Lambda` (`\_ -> rest`),
- and a `bind` METHOD dispatch (the `Monad` method),

so one source statement becomes 2 AST levels, and `infer_expr_expected_inner`
walks them recursively. Hence exactly depth = 2n + 6 (the +6 is the fixed
prologue: `f`'s definition and the entry expression).

The measured depth is reached inside `infer_expr_expected_inner`, whose
debug-build frame is **8192+ bytes** (two `sub $0x1000,%rsp`), on a path that
also enters `infer_apply_impl` (4104 B), `apply_args_curried` (2648 B) and
`infer_method_value_vty_expected` (1032 B). ~30 KiB per desugared level, hence
~110 KiB per source statement.

**This is not an infinite recursion.** OD-72 was (self-recursive definitions were
β-reduced forever); this is a finite, linear one. The distinction matters: a
trampoline would have turned OD-72 into a hang, but for OD-73 it is a genuine
fix — it converts O(n) stack into O(1) stack plus heap.

---

## 4. Why this is a real defect and not an acceptable limit

- **Ordinary programs hit it.** Measured on the DEFAULT test-thread stack:
  `n=4` compiles, **`n=8` already aborts**, and everything above it too. The
  reported program had 4 statements and needed 456 KiB, i.e. a fifth of the
  budget before any real work — one more statement and a default-stack build
  fails. A `do` block with 8 statements is not pathological for a DSP script; it
  is the minimum size of a useful program.
- **It is invisible until it crashes.** There is no diagnostic; the process dies
  with `SIGABRT: stack overflow`, and in a test run it takes every later test in
  the binary with it (measured: `lazy_mode` aborted at 28 of 32, hiding
  `complete_fibs_zipwith_infinite` from every name-set gate for three commits).
- **The workaround is to raise `RUST_MIN_STACK`**, which is an environment
  variable, not a language property. A user of `rill-lang` as a library cannot
  set it for the caller's thread.
- **It scales the wrong way.** Bigger programs — the ones that most need to
  compile — fail first.

---

## 5. The fix, scoped

Three independent levers, in increasing cost. They compose; none requires the
others.

### 5.1 Shrink the frames (low risk, 5–10×)

`infer_expr_expected_inner` is a `match` over ~20 `Expr` arms in one function;
its debug frame is 8192+ bytes because every arm's locals are reserved for the
whole body. Hoisting the large arms into `#[inline(never)]` helpers shrinks the
hot frame without touching the algorithm. Same for `lower_value_expected`
(7432 B). Cost: mechanical move. Effect: constant factor only — O(n) remains.

### 5.2 Trampoline the `do` chain (medium risk, removes the linearity)

`do` is a *flat source construct*; its depth is an artefact of the desugaring,
not of the user's program. Two shapes:

- **(a) Iterative inference for the `bind`/`lambda` spine.** When
  `infer_expr_expected_inner` sees `bind e (\_ -> rest)`, infer `e` and continue
  with `rest` in a LOOP, not a recursive call. The spine is the only place the
  depth comes from, so this alone makes `do` O(1) in stack.
- **(b) An explicit work stack** for the general AST walk. Removes the linearity
  everywhere, but rewrites the core of inference.

**(a) is the recommended first step**: it is the minimal change that matches the
defect, and it is testable on its own (depth must stop tracking `n`).

### 5.3 A depth budget with a diagnostic (cheap, do last)

Whatever the walk costs, a program too deep to compile must FAIL LOUDLY with a
message naming the construct, not `SIGABRT`. This is defence in depth for the
cases 5.1/5.2 do not cover (deeply nested user code, not a `do` block).

---

## 6. Acceptance, measured not asserted

The fix is complete when ALL of these hold, each measured:

1. **Depth stops tracking `n`.** For `do` blocks of 1, 4, 16, 32, 128 statements,
   `PROBE_DEPTH_MAX` is a CONSTANT, not `2n+6`. (The probe is temporary and must
   be deleted; the pin becomes a test that compiles `n = 256` at a 2 MiB stack.)
2. **A 256-statement `do` block compiles at the default test stack** without
   `RUST_MIN_STACK`.
3. **The gate's failing-NAME set is unchanged** (26 names, `comm -13` against
   `/tmp/opencode/baseline_gate.txt`), run WITH `RUST_MIN_STACK` during the
   transition so unrelated runtime-depth tests do not mask the comparison.
4. **No new warnings** (`cargo clippy -p rill-lang --features dsp --lib` → 0).
5. **`complete_iterate_take` still passes** (OD-72 must not regress).
6. **A negative control**: a genuinely too-deep NON-`do` program (e.g. 10 000
   nested `case`s) still fails — with a diagnostic after 5.3, not silently.

---

## 7. Reproduction

```bash
# One compile per process; N from the environment.
cat > /tmp/do_depth.rs <<'RS'
use rill_lang::mode::Mode;
#[test]
fn one() {
    let n: usize = std::env::var("STMT_N").unwrap().parse().unwrap();
    let body = "write (Just (show_int (f 1))) stdout; ".repeat(n);
    let src = format!(
        "f :: Integer -> Int;\nf x = case x of {{ IS _ -> 0; IP _ -> 1; IN _ -> 2 }};\n\
         main = do {{ {body}return () }};"
    );
    let (defs, expr) = src.rsplit_once("main = ").unwrap();
    rill_lang::compile_eval::<f32, 256>(defs, expr.trim().trim_end_matches(';').trim(), Mode::Strict)
        .unwrap();
}
RS
cp /tmp/do_depth.rs rill-lang/tests/zz_do_depth.rs
for n in 32 128 256; do
  STMT_N=$n cargo test -p rill-lang --features dsp --test zz_do_depth
done
```

Measured: on the DEFAULT test-thread stack `n=4` passes and **`n=8` aborts** with
`fatal runtime error: stack overflow`. At `RUST_MIN_STACK=8388608` the threshold
moves to between 16 and 32; at 512 MiB every case above passes, which is what
proves the limit is stack, not a semantic rejection. The default-stack number is
the headline: **eight statements in a `do` block are enough to crash the
compiler.**
