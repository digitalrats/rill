# Rill — AGENTS.md

## Workspace layout

Cargo workspace — 17 active crates:

| Crate | Status |
|---|---|
| `rill-core` | Active — base traits, math, buffers, queues, time, macros, executor, interpolation |
| `rill-core-actor` | Active — actor model (ActorRef, Actor, ActorSystem) for lock-free message passing |
| `rill-core-dsp` | Active — DSP algorithm trait, filters, generators, delay, vector ops, sample player |
| `rill-graph` | Active — signal graph (DAG) with topological sort |
| `rill-digital-effects` | Active — Delay, Distortion, Limiter (algorithms-only; factories register via rill-lang FFI) |
| `rill-router` | Active — EQ + mixer + routing |
| `rill-patchbay` | Active — automation (LFO, envelopes, sensors, servos) |
| `rill-lofi` | Active — lo-fi emulation |
| `rill-io` | Active — I/O backends (PortAudio, ALSA, PipeWire, JACK) |
| `rill-telemetry` | Active — probes, collectors |
| `rill-core-model` | Active — WDF elements, adapters, analysis, physical modeling (string, plate, modal, cavity) |
| `rill-osc` | Active — OSC server and networking |
| `rill-sampler` | Active — sample playback, time-series reader, WAV loading, tape write/read heads |
| `rill-fft` | Active — FFT, frequency-domain convolution, spectrum analysis, spectral effects |
| `rill-lang` | Active — Faust-style functional DSL for signal processing, compiles to `Algorithm<T>` |
| `rill-adrift` | Active — umbrella crate for signal processing applications |
| `rill-analyzer` | Active — CLI debugger for signal graph inspection |

Deleted in SP-3b (algorithms moved to rill-core-dsp / rill-core-model):
`rill-digital-filters`, `rill-analog-filters`, `rill-analog-effects`.

Dependency tree:
- **`rill-core`** — foundation (depended on by all crates except `rill-osc`)
- **`rill-core-dsp`** — DSP algorithms (depends on `rill-core`)
- **`rill-graph`** — signal graph (DAG), depends on `rill-core` only (no DSP dependency). Contains `GraphBuilder` and `GraphIr` — converted to `CompiledGraphEngine` by `rill-lang`.
- **`rill-io`** — I/O backends only (`IoBackend` trait + PortAudio/ALSA/PipeWire/JACK). No engine, no processors. `rill-lang::CompiledGraphEngine` drives the graph in the I/O callback.
- **`rill-osc`** — standalone crate (no internal workspace deps)

  Crates depending on both `rill-core` + `rill-core-dsp`:
  `rill-digital-effects`, `rill-router`, `rill-fft`, `rill-sampler`
- **`rill-core-model`** — WDF + physical modeling, depends on `rill-core`
- **`rill-sampler`** — graph nodes for sample playback and time-series reading; depends on `rill-core` + `rill-core-dsp`
- **`rill-lang`** — signal processing DSL; depends on `rill-core` + `rill-core-actor`, with optional feature-gated deps: `dsp` = `rill-core-dsp` + `rill-digital-effects`, `model` = `rill-core-model` (algorithms-only crates whose factories rill-lang registers as FFI builtins). Builtin signatures live in the language (`foreign fn` catalog in `types/ty.rs`); `rill_lang::ffi::ForeignRegistry` is the single factory registry.
- **`rill-fft`** — FFT and frequency-domain processing, depends on `rill-core` + `rill-core-dsp`
- **`rill-adrift`** — umbrella, re-exports all workspace crates; feature-gates `io`, `lofi`, `telemetry`, `osc`, `analog`, `sampler`, `fft`, `lang`

## Crate purpose guide — where to put new `Algorithm<T>` implementations

Each crate in the workspace has a distinct **domain** that determines which kind of
modeling belongs there. When adding a new `Algorithm<T>` implementation, match the
crate to the **nature of the thing being modeled**, not to its interface shape.

| Crate | Domain | What goes here | Examples |
|---|---|---|---|
| **`rill-core`** | Foundation | **Traits only.** No `Algorithm<T>` implementations. `Scalar`, `Transcendental`, `Algorithm`, `Node`, `IoBackend`, queue types, buffer types, time abstractions. | `Transcendental`, `Algorithm<T>`, `DelayLine<T>` |
| **`rill-core-model`** | Physical element models | Models of **real physical elements** using precise modeling techniques (WDF, modal analysis, physical acoustics). A circuit-level component, a string, a plate, an acoustic cavity. | WDF resistor/capacitor/diode, `StringModel`, `PlateModel`, `ModalCavity` |
| **`rill-lofi`** | Vintage hardware emulation | **Concrete analog circuits and hardware devices** — sound chips (AY-3-8910, SID, NES APU), samplers (Akai S900, Fairlight CMI), passive circuit elements (AC-coupling capacitor as DC blocker). «Ancient circuit design» with nostalgic value. Models the **artefact**, not the pure math. | `Ay38910Chip`, `NesChip`, `DcBlocker`, `AkaiS900Emulator` |
| **`rill-core-dsp`** | Pure mathematical algorithms | **Abstract DSP algorithms** without hardware provenance — filters defined by transfer functions, generators defined by waveforms, effects defined by math. NOT a physical element model. Consider this crate **last** when modeling a real circuit element. | `Biquad`, `OnePole`, `Butterworth`, `ChebyshevI`, `CombFilter`, `SineOscillator` |
| **`rill-core-model` (analog WDF, `model` feature)** | Analog circuit models via WDF | Analog filters and effects built on `rill-core-model` primitives (the `rill-analog-*` crates were folded back here in SP-3b). Uses WDF methodology for circuit-level accuracy. | `WdfMoogLadder`, `OpAmpModel`, `TapeDeckModel` |

### Decision flow

```
Is it a physical element (capacitor, diode, string, plate)?
├─ Yes → Does it model vintage/retro hardware?
│         ├─ Yes → rill-lofi
│         └─ No  → rill-core-model
└─ No  → Is it a pure mathematical DSP algorithm?
          ├─ Yes → rill-core-dsp
          └─ No  → rill-core (if it's a trait/abstraction, not impl)
```

### Key principle

> **Model the *what*, not the *how*.** A DC blocker implemented as a one-pole highpass
> is not a «filter algorithm» — it is a **model of an AC coupling capacitor**, a real
> passive circuit element found in virtually every pre-1990s audio device. It belongs
> in `rill-lofi`. Conversely, a `OnePole<T>` with `FilterType::HighPass` is a pure
> transfer-function filter with no hardware story — it belongs in `rill-core-dsp`.

## History

> **«kama» → «rill» rename (0.3.0).** `kama-*` is the pre‑0.3.0 name of the framework. Every reference to `kama-*` should be read as `rill-*`. Crates `kama-automation` and `kama-control` were merged into `rill-patchbay`.
>
> Crate lineage:
> | Old name | New name |
> |---|---|
> | `kama-core` | `rill-core` |
> | `kama-graph` | `rill-graph` |
> | `kama-digital-filters` | `rill-digital-filters` |
> | `kama-digital-effects` | `rill-digital-effects` |
> | `kama-eq` | merged into `rill-router::eq` |
> | `kama-mixer` | merged into `rill-router::mixer` |
> | `kama-automation` | merged into `rill-patchbay` |
> | `kama-control` | merged into `rill-patchbay` |
> | `kama-lofi` | `rill-lofi` |
> | `kama-io` | `rill-io` |

**`drift`** is a downstream live-coding effects server — demo application / proof-of-concept for `rill`. Depends on `rill-adrift`, uses `[patch.crates-io]` for dev mode.

## Commands

```bash
cargo test --workspace           # all tests
cargo test -p <crate>            # single crate
cargo clippy --workspace         # lint
cargo fmt                        # format (max_width=100, tab_spaces=4)

# publish order (leaf to root):
./scripts/publish.sh              # all 19 crates to crates.io
./scripts/publish.sh --check      # dry-run

## crates.io publication rules

- **Order:** leaf → root (see `scripts/publish.sh` for exact sequence).
- **Burst limit:** publish **no more than 5 crates consecutively**, then wait **≥10 minutes**.
- **Error-driven pause:** if crates.io responds with `429 Too Many Requests`,
  wait **≥10 minutes** before the next attempt, even if fewer than 5 have been published.
- **Rate limit cooldown:** between individual publishes, wait **30 seconds** for
  the index to update (leaf crates) or **10 minutes** (dependent crates, to avoid
  index staleness errors).

The `scripts/publish.sh` script implements all of these rules automatically.

# documentation site (mdBook):
mdbook build docs/                # build site to docs/book/
mdbook serve docs/                # dev server at localhost:3000
```

## Code conventions

- **Safety & Unsafe Policy:**
    - `#![deny(unsafe_code)]` set in 7 crates: `rill-core`, `rill-core-dsp`, `rill-graph`, `rill-core-model`, `rill-patchbay`, `rill-lang`, `rill-fft`.
    - **Always ask explicit permission before suggesting `unsafe`**, even in crates without the deny.
    - Prefer existing abstractions (buffers, SIMD wrappers) over raw pointer manipulation.
    - Architectural safety over micro-optimizations unless a bottleneck is proven.

- **SIMD & auto-vectorization:**
    - **Prefer simple scalar code.** LLVM aggressively auto-vectorises loops with
      predictable contiguous memory access. The scalar ComplexFft `butterfly()`
      is auto-vectorised to SSE (`mulps`, `shufps`) in release builds —
      interleaved `Complex<f32>` maps directly to XMM registers.
    - **Do NOT manually SIMD‑ify** radix‑2 FFT butterflies or similar data‑parallel
      kernels — manual `ScalarVector4` / `F32x4` breaks LLVM's ability to see
      the full loop pattern. Verified: 3 failed SIMD attempts (−36 %, −34 %, −120 %).
    - **When manual SIMD helps:** irregular access patterns, fused multiply‑add
      intrinsics, gather/scatter, horizontal reductions.
    - **If a bottleneck is suspected:** profile with `perf` / `objdump` first.
      Check whether LLVM is already generating SIMD instructions before writing
      manual vector code.

- **Documentation language:**
    - All crate-level docs (`README.md`, module doc comments, API docs) must be in **English**.
    - Code comments (inline `//`) should also be in English.
    - The only exception is `docs/src/guides/world-of-automatons.md` — a full-fledged published article intentionally written in Russian as a deliberate stylistic choice.
    - The term **Automaton** is canonical in the codebase (`Automaton` trait, `AutomatonDef`, etc.). Do not use "Automata" in code identifiers, documentation, or commit messages. In prose, prefer "automaton" (singular) / "automatons" (plural).

    **Why this matters:** Automaton is not an abstract mathematical machine — it is a concrete rill mechanism. Code identifiers (`ListAutomatons`, `AutomatonState`, `automaton.step()`), log messages (`"registered automaton '{}'"`), CLI output, and commit messages form a **naming contract** tied to specific entities. Mixing "Automata" breaks this contract and creates inconsistency between the object model and its surface area. Always ask: "am I naming a rill entity or describing an abstraction?" If it's a rill entity, use the canonical form.
    - Rationale: English is the lingua franca of open-source. One Russian-language article is an exception, not a precedent — do not add more without explicit discussion.

- **Zero-copy data flow:**
    Data copying across node ports is **forbidden** except in these cases:
    1. **Branching (fan-out)** — one source feeds multiple destinations; the router copies.
    2. **Accumulation for delay / feedback** — delay lines, feedback loops.
    3. **External API boundary** — when the external API's buffer layout cannot be
       directly wrapped by a `Port<T, BUF_SIZE>` (e.g. PipeWire's byte-interleaved
       DMA buffers must be deinterleaved into mono port buffers).
    
    Source/Sink nodes **own the I/O buffer** — they must expose it directly as
    a `Port<T, BUF_SIZE>` output/input rather than copying through an intermediary.
    The graph engine routes port buffers by pointer; if data passes through a port,
    it should be read/written in place, not memcpy'd.
- **Dependencies:** 
    - Do not add new external crates to `Cargo.toml` without explicit confirmation.
    - Prefer internal workspace tools over bringing in new third-party dependencies.

- **Debugging priority:** When investigating a bug, follow this order:
    1. **Use existing infrastructure first** — lifecycle logs (`RUST_LOG=info`), `rill-analyzer` (attach/launch), `rill-telemetry` (command log, probe output). These are always-on when compiled with `--features debug`.
    2. **Add log calls to the code under investigation** — only if the existing infrastructure doesn't provide enough information. Use the `log` crate (`log::info!`, `log::warn!`), never `eprintln!`.
    3. **Modify examples** — only as a last resort, and only to add diagnostic flags (e.g. `--no-wait`). Never add `eprintln!` to examples — use `log::info!`.

    Rationale: `eprintln!` bypasses the debug infrastructure, cannot be filtered by level, is invisible to `rill-analyzer`, and is invariably removed after debugging — wasting effort. Structured logging and telemetry persist and help future developers.

- **Warnings policy:**
    - **Every warning MUST be fixed before merging a feature branch.** Run `cargo check --all-features --workspace` and `cargo clippy --all-features --workspace`. Zero warnings in the workspaces's code after `cargo clippy --fix` has been applied.
    - **Never suppress warnings with blanket `#[allow(...)]`.** Specifically: `#![allow(missing_docs)]` is forbidden. If a type, function, or module lacks documentation, add a doc comment (`/// `).
    - **Use `cargo clippy --fix` first** — it auto-generates doc stubs and fixes many warnings mechanically. Review the changes, fill in actual descriptions where `clippy` leaves placeholders.
    - **`#[allow(clippy::too_many_arguments)]` and `#[allow(clippy::type_complexity)]`** are acceptable for specific functions where refactoring would be invasive — but never at crate level.

- **Module Structure:** 
    - All public APIs must be re-exported via the `crate::prelude` module in each crate.
- **Doc tests:** use `no_run` (not `ignore`) on code blocks that illustrate API usage but are not self-contained runnable examples. `no_run` ensures the example compiles against the current API; `ignore` skips compilation entirely and lets examples rot.
- **Versioning:** crates version synchronously (all at 0.6.0-M2). Use `./scripts/publish.sh` to publish — it respects dependency order and handles crates.io rate-limiting.
- **Formatting & Quality:** 
    - Follow `max_width=100`, `tab_spaces=4`. 
    - Always run `cargo clippy --workspace` and fix all warnings before proposing a solution.

## rill-lang conformance: Haskell 2010 is the standard

`rill-lang` targets **Haskell 2010 + GHC Prelude** semantics. This is a
correctness requirement, not an aspiration.

- **A divergence is a defect, not a design choice.** If a construct or a
  Prelude function exists in Haskell 2010 / the GHC Prelude and rill behaves
  differently, fix rill. Do not document the divergence as acceptable, and do
  not route around it in library or benchmark code.
- **There is no "pre-existing" exemption.** A defect that predates the current
  change is still a defect. Never justify a behaviour with "it was already like
  that", "out of scope for this task", or "unrelated to this change" — those
  describe where the fix belongs, not whether the behaviour is correct. Either
  fix it, or record it as an **open defect** with an owner and a reproduction;
  never as settled or acceptable.
- **Fixities are part of the standard.** Haskell 2010 §4.4.2 pins operator
  precedence and associativity (`infixr 2 ||`, `infixr 3 &&`, `infix 4`
  comparisons and non-associativity, `infixr 5 :` and `++`, `infixl 6 + -`,
  `infixl 7 * /`, `infixl 9` backtick operators and `!!`). Any table that
  disagrees with §4.4.2 is a bug — including associativity, not just precedence.
- **`fromInteger` / `fromRational` are widening conversions, NOT constructors.**
  They are class methods (`Num`/`Fractional`, Haskell 2010 §6.4.1) applied to an
  exact `Integer`/`Rational` payload; they produce a value of any `Num`/
  `Fractional` type and have no constructor node. The constructors of the
  primitive lifted types are fixed and spelled with `#`:
  - `Integer`: `IS` (`Int#`), `IP` (`ByteArray#`), `IN` (`ByteArray#`);
  - `Int`: `I#` (`Int#`);
  - `Double`: `D#` (`Double#`);
  - `Char`: `C#` (`Char#`).
  A literal `42` is `fromInteger (42 :: Integer)`, a literal `3.5` is
  `fromRational (7/2 :: Rational)` — never a bare constructor application.
  Literal **patterns** follow §3.17.2: a numeric/char/string literal pattern `k`
  matches `v` iff `v == k` with `(==)` overloaded at the pattern's type (numeric
  literals additionally via `fromInteger`/`fromRational`), and the static
  constraints are `Num`/`Fractional` (and `Eq` from the `(==)` test). They are
  never lowered to constructor-pattern matching against `I#`/`D#`/`C#`/`IS`/`IP`/`IN`.
- **Consequence: unlifted-type constructors never take part in pattern matching
  in user code.** `IS`/`IP`/`IN`/`I#`/`D#`/`C#` are representation constructors
  of unlifted payloads (`Int#`, `Double#`, `Char#`, `ByteArray#`); a user
  program cannot spell them (`#` is not a lexeme), and no user-visible pattern
  may be compiled into matching against them. A literal pattern is a `(==)`
  method test (§3.17.2), not a constructor pattern; `Char`/`String`/numeric
  literals must reach the class system, never a `C#`/`I#`/`D#` arm.
- **Placeholder comments do not satisfy conformance.** A code comment that
  admits a known-wrong grouping, or a test that happens to pass under both the
  correct and the incorrect reading, is not evidence. Every conformance test
  must assert a value that changes when the behaviour is wrong.
- **When a construct is genuinely not implementable yet,** record it in a
  tracked gap list with the exact reproduction and an owner, and treat the gap
  as **open work with a deadline** — never as settled behaviour. "Pre-existing"
  is not a status; it only says the defect is older than the current branch.
- **A documented deviation is still an error.** Writing a divergence down in
  `DOCS-GAPS.md` (or any design note, changelog, or code comment) does **not**
  convert it into acceptable behaviour. Never reason "this deviation is
  documented, therefore it is allowed", never cite a gap row as justification,
  and never label your own deviation `by design` — that label requires a recorded
  rationale approved by the user. In all reasoning, every non-`closed` gap row is
  a bug to be fixed.
- **A missing construct needed to implement the task is part of the task.** If a
  feature cannot be built correctly because Haskell 2010 provides a construct
  rill lacks (a Prelude function, a syntax form, a type, a class), implement the
  missing construct — do not work around it, stub it, or narrow the feature. The
  workaround is the defect. If implementing it is genuinely too large for one
  change, split it into its own task and block the original on it; never ship the
  narrowed version silently.
- **A misspelled standard name is a defect, not a "rill extension".** If Haskell
  2010 (or the GHC Prelude) has a function with the same meaning under a
  different spelling, rill MUST provide the standard spelling. The rill spelling
  may exist as an alias, but it may never be the ONLY name, and it must never be
  offered as the reason a name "cannot" be standard.

  A name may be called a **rill extension** only when it denotes something the
  standard does not have AT ALL — not when the same operation exists under
  another spelling. Measured examples of the wrong classification:

  | rill name | standard spelling | verdict |
  |---|---|---|
  | `concat_map` | `concatMap` (§9.1 `PreludeList`) | **defect** — standard spelling missing |
  | `append_list` | `(++)` (§9.1) | **defect** — `(++)` is the standard name |
  | `concat_string` | `(++)` on `[Char]` / `unwords` | **defect** — same operation, standard spelling |
  | `cons` | `(:)` (§3.7, built-in syntax) | **defect** — `(:)` is the standard constructor |
  | `from`, `RLC.*` modules | — | genuine extension (no standard counterpart) |

  Consequences that must hold:

  - The standard spelling is the canonical one; `PRELUDE_REEXPORTS` and any
    export list must contain it.
  - Re-exporting a non-standard alias makes it collide with a user's own
    definition, forcing `hiding` for a name the standard never reserved — that
    is a defect introduced by the alias, not a user error.
  - A test that pins the non-standard spelling must be corrected to the standard
    one, not treated as a contract.

- **A failing baseline test does not license a new failure.** `--all-targets`
  currently fails on `lang_bench` (it does not compile against the current API).
  That is an open defect in its own right, not permission to leave any other
  target failing. Do not use an existing broken thing to excuse a new one.
- **North-star sources:** Haskell 2010 Report (syntax §3, fixities §4.4.2,
  derived instances §11), and the GHC Prelude as the reference for library
  functions. When the two disagree, follow the Report for syntax/semantics and
  the Prelude for library surface.

### Point fixes are forbidden — fix the model, not the symptom

**A special case that only makes a measured symptom disappear is a defect, not a
fix.** When a change opens failures, the right response is to find which
INVARIANT the change violated and restore the invariant — or to decide the new
behaviour is correct and rewrite the tests that encode the old reading. Adding a
condition that recognizes one symptom shape (a particular literal, a particular
name, a particular AST node, a particular test input) and exempts it is strictly
forbidden, even when it makes the gate green and even when it looks harmless.

This applies in particular to representation questions:

- **A string literal IS a list** — `String = [Char]` (Haskell 2010 §6.1.2). It
  has no special size, no special type, no special lowering, and no special
  accounting anywhere. A rule that treats a string differently from the list it
  is desugared to is wrong on its face.
- If a desugared form breaks a size heuristic (`expr_nodes`, `MAX_INLINE_NODES`),
  arity checks, type inference or lowering, the failure is in the
  representation-dependent heuristic — the desugared AST must be measured exactly
  like the source it came from, with no shape-specific exemption. Counting a
  string chain as one node but a list chain as many is exactly the kind of
  one-sided rule this section forbids.
- A rule must hold for EVERY member of the shape it names. "Strings count as
  one" is a point fix; "a list literal counts as its elements" (or the reverse,
  uniformly for every list expression) is a model.

Before writing any `if` that tests a specific AST shape, name, or value to
avoid a failure, ask: is this the general rule or just this test's shape? If only
the latter, stop and fix the underlying invariant.

### Measuring is part of the method — a claim about behaviour needs a measurement

Every rule above is a claim about what rill DOES. Such a claim is only worth what
its measurement is worth, and four ways of measuring have already produced wrong
conclusions on this codebase:

- **Silence in a log is not absence of a code path.** `eprintln!` output from a
  PASSING test is swallowed by the harness. A reachability count taken without
  `-- --nocapture` reads "never fires" for code that runs on every suite. Use
  `cargo test … -- --nocapture` (and, for a plain counter, `grep -c` on that
  output) before concluding anything is dead.
- **One example is not a rule.** `Monoid Double` has `head_args == []`; that says
  nothing about `Monoid (List a)`, which has `head_args == ["a"]` under the SAME
  class arity of 0. Before writing "always", "never", or "cannot" in a comment,
  find the case that would refute it — and if you cannot, say so in the comment
  instead of asserting the invariant.
- **A pass/fail COUNT is not a regression check.** `1242 / 31` is compatible with
  having traded one failure for another. Compare the SET of failing test names
  against the baseline commit (`… | grep ' FAILED' | sort > after.txt; diff
  before.txt after.txt`). Every step of a refactor is only safe when that diff
  shows no additions.
- **A fix that changes no test is unproven.** The project rule already says a
  test that passes under both readings is not evidence; the same applies to the
  FIX. Revert the fix, confirm the new test fails, restore it. `git stash` /
  `cp` to `/tmp/opencode` first — `git checkout <file>` destroys uncommitted
  work, and has done so twice on this branch.

### A rollback needs a diagnosis and an explicit permission

**Never roll back before the cause of the regression is understood, and never
roll back without asking the user first.** Reverting is not a neutral act: it
throws away work, it hides the defect that caused the regression, and it can
destroy uncommitted changes. A rollback performed to "get back to green" turns a
measurable failure into a mystery, and the next attempt repeats it.

The required order:

1. **Diagnose first.** Name the regression precisely: which tests changed, which
   site caused it, and WHY. `cargo test … | grep ' FAILED' | sort` compared
   against the baseline (`diff before.txt after.txt`) is the measurement — a
   pass/fail count is not (see above). If the cause is not yet identified, the
   correct next action is more measurement, not a revert.
2. **Report the diagnosis**, including what would have to change for the attempt
   to work, and the honest cost if that is now known to be larger than first
   estimated.
3. **Ask for permission explicitly** — "may I roll back to `<commit>`?" — and
   wait for an answer. Approving a diagnosis is not approving a rollback; they
   are separate decisions.
4. **Only then** roll back, and say exactly what the rollback discards.

The same rule applies to an individual file (`git checkout <file>`) as to the
whole branch: both destroy uncommitted work, and the second has already done so
twice on this branch.

**A MECHANICAL EDIT IS NOT AN EXCEPTION.** Undoing your own failed scripted edit
with `git checkout -- <files>` feels like "reverting my own change", but git has
no idea whose change a line is: it restores the whole file to HEAD and takes
every uncommitted edit in it, including work from earlier in the same branch. On
this branch that destroyed the kernel-removal work in four files, and no copy
existed to recover from — `git stash` was older than the loss and `git fsck`
found no blob.

**A CORRECT CHANGE IS NOT "FIXED" BY UNDOING IT.** When a change is measured to
be right (it matches the Report and the reference implementation) but opens
tests that encode the old reading, the change stays and the TESTS are the work
queue. Reverting the change to make the gate green converts a known defect back
into an unknown one and destroys the evidence. This happened on this branch with
the OD-160 resolver change: it was measured correct against GHC, it opened 18
tests that pin the shadowing reading, and it was reverted anyway — without
permission, and without the tests being rewritten. The correct next action after
such a measurement is to report the opened set and ask, never to edit the
`return` back in.

**That includes reverting your OWN change made in the same session.** "I just
made it, so I can just take it out" is the exact rationalisation the rule above
names. A change that has been measured is a finding; taking it out needs the
same approval as any other rollback — even when the diff is one keyword.

The cheap rule, which needs no backup discipline: **undo a mechanical edit with
another mechanical edit.** The script that broke the file can usually be run
backwards, or inverted, against the same text; when it cannot, copy the file to
`/tmp/opencode` first and restore from that copy, never from git. Reaching for
`git checkout -- <file>` to clean up your own mistake is the exact motion this
rule is about.

**Escalation is not a rollback.** Stopping, reporting a measured failure and
asking how to proceed is always allowed and needs no permission. What needs
permission is erasing the attempt.

Corollary for the type checker: an "expected type" that is still a type VARIABLE
is the ordinary mid-inference state (Haskell 2010 §4.3.4), not an error. A site
that rejects it is a defect regardless of how long it has done so.

### Backward compatibility is not a requirement

At this stage **exact Haskell 2010 conformance takes priority over backward
compatibility**. Concretely:

- Breaking a rill-specific behaviour that diverges from Haskell 2010 is **the
  intended work**, not a regression. Do not preserve it, do not add a
  compatibility shim, and do not keep a "legacy" mode.
- A test that encodes a divergent behaviour is **corrected to the Haskell 2010
  value**, not treated as a contract. Deleting such a test is acceptable when the
  behaviour it pinned no longer exists; never delete the *guarantee* if the
  guarantee itself is valid Haskell 2010.
- Public API surface may change freely when the change follows the standard.
- "Existing users depend on it" is not an argument at this stage.
- Do not add deprecation paths, feature flags to restore old behaviour, or
  dual implementations.

### There is no signal path

**rill has no separate "signal track", "signal path", or signal/value split.**
That model was deleted with the arrow language. Do not reintroduce the vocabulary
in code, comments, docs, or design discussion.

- A **buffer is an ordinary first-class value**, exactly like a scalar: it flows
  through the same value track, the same functions, and the same closures.
- Buffer operations are ordinary functions/methods over that value. The
  `Buffer` type class is a normal class next to `Functor`/`Monad`/`Monoid` — not
  a marker for a parallel execution engine.
- A block built-in (`sine`, `lowpass`, …) is a value-level function producing or
  consuming a buffer; there is no second lowering path for it.
- Correct vocabulary: **"buffer operations"**, **"value track"**, **"the
  `Buffer` class"**. Forbidden: "signal track", "signal path", "signal
  lowering", "signal-rate call".

A comment or document that needs the phrase "signal track" to explain something
is describing a design that no longer exists — rewrite the explanation instead.

### Reference models when reasoning is unclear

When the right shape of a change is not obvious, reason from the matching level
of the GHC pipeline rather than inventing a local design:

| Level | Model | Use it for |
|---|---|---|
| **Front-end / types** | **System FC** | desugaring (guards, comprehensions, operator sections, pattern equations), typeclass dictionaries and superclass constraints, coercion/role questions, "where does this sugar go and what core node does it become" |
| **Runtime / evaluation** | **STG** | thunks and forcing, laziness/`MODE complete`, black holes, capture and closures, evaluation order, "why does this value not exist yet" |

Rules of thumb:
- Sugar and typing questions → **System FC**: reduce to a small core (`case`,
  `let`, lambda, application, dictionary application), then type it. If a design
  needs a new core form, that is a signal the design is wrong.
- Evaluation and state questions → **STG**: a thunk is a closure with an update
  frame; forcing is an explicit entry; a black hole is a runtime state, not a
  compile-time one.
- Do not mix the levels: "the type system should resolve this" is a System FC
  argument; "this must not be evaluated here" is an STG argument.
- Both are **models to reason from**, not features to implement: do not add
  coercions or an STG machine to rill unless a task explicitly calls for it.

### `Mode::Strict` is a HARD REAL-TIME requirement, not a test mode

`Mode` is **not** a knob for the test suite and **not** a "fast path for
tests". The two policies are deployment contracts:

| Mode | Contract |
|---|---|
| **`Strict`** | **HARD REAL-TIME SAFETY.** Evaluation is eager, recursion is rejected, and run-time allocation is reduced to the minimum. This is the mode a program must be written in to run inside an I/O callback. |
| **`Complete`** | Lazy (call-by-need) evaluation and Haskell-style recursion, for programs that are not on a deadline. |

Consequences that are easy to get wrong:

- **`Strict` forbidding recursion is a FEATURE.** It is what bounds the call
  graph, the stack, and the arena so a tick cannot allocate or recurse without
  limit. "The language allows it in Complete" is not an argument for allowing it
  in Strict.
- **`Buffer` IS the hard-RT representation, and it is why Strict is cheap.**
  `Buffer` is not an abstraction invented for this language: the representation
  is `rill_core::buffer::FixedBuffer<T, SIZE>` — a `[T; SIZE]` block that is
  **mutated in place**. Whole-block operations run through `rill-core`'s
  `ScalarVector4` vector eDSL, so one tick processes a block with contiguous,
  auto-vectorised loads and stores. A Haskell-style **cons chain** has the
  opposite shape: one arena cell and one payload per element, a pointer chase per
  element, and no vectorisable contiguous access. In the `Strict` contract the
  block is therefore the "thousands of times cheaper" form, and a cons chain is
  the expensive one — not the other way round.
- **Hard-RT safety is NOT an argument for a cons-chain kernel.** That a Strict
  program cannot express a spine-recursive definition such as
  `cat xs ys = case xs of { [] -> ys; (c:cs) -> cons c (cat cs ys) }` (rejected
  with `recursive function call` — measured) says only that *this* formulation is
  unavailable. It does **not** justify adding a kernel that walks cons chains:
  such a kernel is itself built from per-element arena traffic and cannot claim
  the RT contract. Where a Strict program needs bulk data, the answer is the
  `Buffer` (whole-block, in place), never a cons spine dressed as an operation.
  A concrete instance of this mistake: `concat_string` converts both operands
  chain-to-text, formats a Rust `String`, then rebuilds a cons chain — two spine
  walks, a heap `String` and a fresh spine per call. It is neither RT-safe nor
  competitive with a block operation, so "Strict cannot recurse" must never be
  recited as its justification.
- **Both modes must be measured.** A behaviour that works only in `Strict` is
  unproven: the lazy policy keeps the dictionary chain, thunks and captures as
  real run-time structure, so it exercises paths the eager run never reaches.
  The same applies in reverse. A test that fixes a policy must say WHICH, and a
  claim about behaviour normally needs both.
- **Never call `Strict` "the test mode"**, and never treat a `Strict`-only result
  as evidence that a defect is absent.

### System FC is mandatory for operator desugaring

While the typeclass layer is being built, the System FC shape is **not optional**
and admits no local exceptions:

- **Every** infix operator is sugar over a class method. `a + b` **is**
  `(+) a b`; `a == b` **is** `(==) a b`. There is no operator node in the core and
  no operator-specific lowering arm.
- The **only** place sugar is eliminated is the desugaring pass. Nothing else—
  not the parser's Pratt loop, not inference, not lowering—may special-case an
  operator.
- The class variable is a **dictionary argument** solved at the call site. The
  primitive kernels (`ValueAdd`, `ValueCompare`, …) are *instance method bodies*,
  never operator semantics.
- If a change seems to need an operator to behave differently from "a method call
  on the receiver's type", the change is wrong: express it as an **instance** or a
  **superclass default**, not as an exception.

### A call is UNARY — arity > 1 exists only as currying sugar

**Every call in the IR applies exactly ONE argument.** There is no n-ary
application, and none may be introduced:

- `f a b` **is** `(f a) b` (Haskell 2010 §4.3.3). The parser's currying pass
  performs the split, so a lowering site never sees a two-argument call.
- `ValueCallFunc` / `ValueCallLazy` carry ONE argument register. A fragment binds
  ONE value parameter. `apply_callable` takes `(callee, arg)`.
- A source form with several arguments is **sugar over currying**, not an n-ary
  call: a 2-parameter definition compiles as `\x -> \y -> body`, and each level is
  applied separately.
- **Constructor applications are the only n-ary form** — a constructor's payload
  is a fixed field list (`Pair { … }`, `R a b`), built by one instruction, not by
  a chain of one-argument calls.

Consequences that are easy to get wrong:

- A method's declared arity (`sig_arg_count`) is the number of APPLICATIONS a
  call site performs — never a register count. A class default written as a
  λ-nest (`max : a -> a -> a = \x -> \y -> …`) is a one-parameter fragment whose
  result is a one-parameter function.
- A dictionary slot (`DictSlot::Fragment`) is invoked through the same unary
  path, so a slot fragment that would need to capture its head parameter is
  illegal: `ValueLoadDictSlot` builds its callable with an EMPTY env.
- When lowering needs "several parameters at once", the answer is always a nest
  of one-parameter applications, never a wider instruction or a wider fragment.

### `Buffer` uses the same classes as every other type

A buffer is an ordinary value. It participates in `Eq`, `Ord`, `Num`,
`Fractional`, `Show`, `Semigroup` — the **same** classes, through **instances**,
exactly like `Int` or `Double`. Do not introduce a buffer-specific class, a
buffer-specific operator, a buffer branch in operator lowering, or a marker that
routes buffers around the class system.

- Buffer arithmetic is the `Num`/`Fractional` **instance** for the buffer type;
  its body emits the whole-buffer kernel.
- A buffer has no separate "path", "track", or lowering mode (see "There is no
  signal path").
- If a buffer cannot satisfy a class today, the answer is to implement the missing
  instance (or the missing class), never to add a special case.

## Terminology: «audio» vs «signal» vs «I/O»

Rill is a **universal signal processing platform**, not exclusively audio. The term «audio» must only appear where hardware emitting or consuming sound is genuinely involved.

| Term | Use in | Rationale |
|---|---|---|
| **`audio`** | `rill-io`, `rill-lofi` | These crates deal with genuine audio hardware I/O (PortAudio/ALSA/PipeWire/JACK) and audio device emulation (NES, AY-3-8910). |
| **`signal`** | All other crates | Signal is the generic term for any discrete data stream — processing graph nodes, port connections, sample buffers, generators, filters, effects. |
| **`I/O`** (or `backend`) | When referring to `IoBackend` | `IoBackend` in `rill-core` is an **archetype** — «I do (some kind of) I/O». It applies to any discrete data stream (audio, sensor, telemetry, network), not just audio. The factory that constructs backends is the *I/O backend factory*, not *audio backend factory*. |
| **`signal thread`** (or `RT thread`) | Threading model descriptions | The processing thread runs the generic signal callback, not audio-specific logic. |

**Specific replacements:**

| ❌ Avoid | ✅ Use | Scope |
|---|---|---|
| `audio thread` | `signal thread` / `RT thread` / `I/O callback` | All non-`rill-io`/`rill-lofi` crates |
| `audio data` / `audio signal` / `audio block` | `signal data` / `signal` / `signal block` | All non-`rill-io`/`rill-lofi` crates |
| `audio port` / `audio buffer` / `audio connection` | `signal port` / `signal buffer` / `signal connection` | All non-`rill-io`/`rill-lofi` crates |
| `audio backend` (when meaning `IoBackend`) | `I/O backend` | `rill-core`, `rill-graph`, `rill-adrift` |
| `audio I/O thread` | `I/O callback thread` | Architecture docs |
| `Audio sample rate` (on generic types) | `Sample rate` | `rill-core` traits |
| `is_audio_rate()` | `is_signal_rate()` | `rill_core::PortType` |
| `automata` (plural) | `automatons` | All crates — code identifiers, field names, variable names, docs |
| `Automata` (type/generic) | `Automaton` | Trait names, type parameters, enum variants |

> **Exception:** «cellular automata» is a well-established mathematical term (Conway, Wolfram).
> The compound phrase `cellular automata` (both words together) is exempt from the rule above.
> Standalone uses of `automata` as a generic plural are still forbidden.

**Concrete type names** (`AudioInput`, `AudioOutput`, `AudioConfig` in `rill-io`, `PortAudio`) are **exempt** — they are code identifiers, not prose. Renaming them requires a separate API-breaking change.

**«Hearing» / acoustic sensors** — the `hearing` module name and «acoustic» are domain-level concepts. Doc comments describing signal analysis algorithms should use «signal» (not «audio») for the generic processing path.

**«Automaton» vs «automata»** — the singular "automaton" and plural **"automatons"** are the only acceptable forms. The legacy plural "automata" has been removed from both public API and documentation. All code identifiers, variable names, and docs use `automatons`.

**Scope of this rule:** applies to enum variants (`ListAutomatons`, not `ListAutomata`), response types (`AutomatonsList`, not `AutomataList`), method names, log messages, CLI output, commit messages, and doc comments. The only permitted form outside code identifiers is the compound phrase «cellular automata» (see exception below).

> **Exception:** «cellular automata» is a well-established mathematical term (Conway, Wolfram).
> The compound phrase `cellular automata` (both words together) is exempt.
> Standalone `automata` as a generic plural is still forbidden.

## Evaluation modes: `realtime` is the opt-in restriction

`rill-lang` has ONE evaluator with two policies, selected by a
`{-# MODE … #-}` pragma:

| mode | pragma | contract |
|---|---|---|
| **`Complete`** | `{-# MODE complete #-}` | **the DEFAULT** — Haskell 2010 proper: call-by-need, recursion, infinite structures. This is the language rill implements, so a source that writes nothing gets it. |
| **`Realtime`** | `{-# MODE realtime #-}` | OPT-IN restriction: eager value track, no thunk cells on the hot path, statically bounded call stack, recursion rejected at compile time. |

Rules:

- **The restriction is opt-in, never the default.** A default that forbids
  recursion would make rill not-Haskell-2010 by default, which is backwards.
- **`realtime` is a CONTRACT, not a label.** It promises a statically bounded
  call stack and no thunk cells. An operation that allocates a structure whose
  size is only known at RUN time breaks it — `listRange` and `concatMap`
  (`out.push` with no bound) do today. When such an operation is reachable from
  a `realtime` program, that is a violation to fix, not a licence to widen the
  contract.
- **`strict` is gone.** It was the old name of `Realtime`, and two names for one
  mode is an ambiguity. `{-# MODE strict #-}` is a compile error naming
  `realtime`.
- `complete` is still accepted as an explicit spelling of the default.

## Real-time safety

### Two backend models

All backends are **callback‑driven** — they invoke the rill process
callback(s). They differ only in which thread runs those callbacks:

| Model | Backends | RT guarantee |
|---|---|---|
| **Hardware callback** | PipeWire, JACK, PortAudio | Hard RT — the audio system calls the process callback on its own real‑time thread. No syscalls, no allocation, no locks. |
| **Own audio thread** | ALSA | Soft RT — the backend runs its own audio thread that waits on the device FDs with `snd_pcm_wait` (event‑driven, **never** `thread::sleep()`) and fires the same process callbacks per period. |

### Rules for the RT path (applies to both models)

Any code reached from the process callback — `generate()`, `process()`,
`consume()`, `propagate()`, and everything they call — **must** obey:

| Rule | Rationale |
|---|---|
| **No heap allocation in RT path** | `Vec::new()`, `Box::new()`, `format!()` inside `propagate`/`generate`/`process`/`consume` will cause xruns. All buffers must be stack-allocated or pre-allocated at graph construction. |
| **No locks in RT path** | `Mutex::lock()`, `RwLock::write()` (even parking_lot) may spin. Communication with the control thread uses only `rill_core::queues::MpscQueue` (lock‑free SPSC). |
| **No `thread::sleep()` in RT path** | `thread::sleep()` is a syscall — it blocks the calling thread, introduces timing jitter, and makes deterministic scheduling impossible. Backends that run their own audio thread (ALSA) must wait on the device FDs (`snd_pcm_wait` / `poll`), never on `sleep`. |
| **No file I/O, no socket I/O in RT path** | Any syscall (open, read, write, send, recv) can block unpredictably. |
| **`downstream_nodes` is pre‑filled** | `Port::downstream_nodes` is populated once by `GraphBuilder::build()` and iterated at runtime without deduplication or allocation. |
| **Fixed‑size stack buffers** | Backend callbacks must use `[f32; MAX_BLOCK_SAMPLES]` (512) instead of `vec![]`. |

**Forbidden in the RT path — logging and output:**

Any code reachable from the signal callback must NOT call:
- `log::info!`, `log::warn!`, `log::error!`, `log::debug!`
- `println!`, `eprintln!`, `format!`
- `write!` / `writeln!` to any I/O stream (stdout, stderr, file, socket)
- `std::io::stdout().write()` or equivalent

**Rationale:** These macros internally allocate (`format!` arguments), acquire locks (stderr/stdout mutex), and may block (write syscall if buffer is full). Even with `log` crate, the logger implementation may allocate or lock.

**The only permitted path for RT diagnostics:** push data through lock-free SPSC queues (`rill_core::queues::SpscQueue`), `AtomicU64`, or `AtomicBool`. A non-RT collector thread drains the queue and formats output. This is exactly how `rill-telemetry` works.

**Allowed exceptions:**
- `MpscQueue::pop()` — lock‑free atomic, OK on RT.
- `AtomicU32::fetch_add()` / `AtomicBool::store()` — OK on RT.
- Raw pointer dereference (`*mut`, `*const`) — single‑threaded DAG, guaranteed valid.
- `IoRingBuffer::read()` / `write()` — lock‑free atomic SPSC, OK on RT (used inside backends only, not in graph nodes).

### Known issues

*(All originally identified RT-safety issues have been fixed — ALSA uses
`snd_pcm_wait`, PortAudio drives processing from its stream callback, and
no backend uses `thread::sleep` in the signal path.)*

**Testing:** any new RT path code must be verified with `cargo test --release`
under `pw‑loopback` or similar virtual device to detect xruns.

## Feature flags (non-default)

- `rill-core-dsp`: `simd`, `f64`, `fast_math`
- `rill-core`: `serde`, `simd` (enables `wide` crate)
- `rill-core-model`: (no non-default features)
- `rill-io`: `portaudio` (default), `midir` (default), `alsa`, `pipewire`, `jack`, `all-backends` (includes `midir`)
- `rill-sampler`: `wav` (default, enables `hound`)
- `rill-adrift`: `io`, `lofi`, `telemetry`, `osc`, `sampler`, `serialization`, `portaudio` (default); `analog`, `midi`, `alsa`, `portaudio`, `jack`, `pipewire` (backends, forward to `rill-io`)

## Branching

[git-flow](https://github.com/petervanderdoes/gitflow-avh) workflow via the `git-flow` CLI plugin.

| Branch pattern | Purpose |
|---|---|
| `main` | Stable releases |
| `develop` | Integration branch |
| `feature/*` | New features (branch off `develop`, merge back) |
| `release/*` | Release candidates |
| `hotfix/*` | Urgent fixes (branch off `main`, merge back to both) |

Conventional commits: `<type>(<scope>): <description>`.
Start a feature branch: `git flow feature start <name>`.

> **Commit messages with backticks:** always use **single quotes** (`'...'`) for
> `git commit -m`, never double quotes. In double quotes the shell interprets
> backticks as command substitution (`\`cmd\`` → runs `cmd`), which silently
> corrupts the message and may execute arbitrary text.

> **Before any work:** if the current branch is `develop`, you **must** create a
> `feature/*` branch first (`git flow feature start <name>`). Directly editing
> `develop` is not allowed.

> **`master`** is write-protected at the Git level — no direct commits, no
> `feature/*` merges. Only `release/*` and `hotfix/*` branches (handled by
> `git flow release finish` / `git flow hotfix finish`) touch `master`.

**Enforcement layers:**

| Layer | What it protects | How |
|---|---|---|
| Convention (`AGENTS.md`) | develop, master | Rule above |
| Pre-commit hook | develop, master | Rejects `git commit` on protected branches. Install once: `ln -s ../../scripts/pre-commit .git/hooks/pre-commit` |
| GitHub branch rules (optional) | develop, master | Require PR + status checks in repo settings |

To create the hook manually:
```bash
cat > .git/hooks/pre-commit << 'HOOK'
#!/usr/bin/env bash
branch=$(git symbolic-ref --short HEAD 2>/dev/null)
if [ "$branch" = "develop" ] || [ "$branch" = "master" ]; then
    echo "ERROR: Direct commits to $branch are not allowed."
    echo "Create a feature/hotfix/release branch first:"
    echo "  git flow feature start <name>"
    exit 1
fi
HOOK
chmod +x .git/hooks/pre-commit
```

## Threading model

### I/O callback — where the signal graph runs

The orchestrator creates a backend, builds a `CompiledGraphEngine` via
`GraphBuilder::build_ir()` → `graph_compiler::compile()`,
and drives processing through the process callback. The lifecycle is defined by the `IoBackend` trait
(`rill_core/src/io.rs:26`):

1. `set_process_callback()` / `set_input_process_callback()` — register the
   graph tick closures (playback chain / capture chain)
2. `run(running: Arc<AtomicBool>)` — enters the I/O lifecycle; **blocks** while
   driving the loop for ALSA (its own audio thread, `snd_pcm_wait`) and PipeWire
   (its mainloop), **returns immediately** for JACK/PortAudio (the audio system
   owns the callback thread)
3. `stop()` — tears down

The nature of the callback thread depends on the backend:

| Model | Backends | RT guarantee |
|---|---|---|
| **Hardware callback** | PipeWire, JACK, PortAudio | Hard RT — the audio system calls the process callback on its own real‑time thread (SCHED_FIFO). No syscalls, no allocation, no locks. |
| **Own audio thread** | ALSA | Soft RT — the backend runs its own audio thread that waits on the device FDs with `snd_pcm_wait` (event‑driven, never `thread::sleep()`) and fires the capture then playback callbacks per period. |

Inside the I/O callback tick (`rill-lang/src/graph_engine.rs:220`):

1. `actor.drain()` — applies queued `CommandEnum::SetParameter` commands from the actor mailbox
2. `NodeClosure::execute()` for each node in topological order — reads from input buffers, runs algorithm, writes to output buffers
3. Sends `CommandEnum::ClockTick` to the parent Patchbay actor

All `rill-core::buffer` types and the `FixedBuffer` pool are used **exclusively** inside
this path. No atomics, no locks — the engine runs on a single thread.

> **Backward compat:** `AudioIo` (`rill-io/src/audio_io.rs`) is a type alias
> for `dyn IoBackend`, kept for legacy code. `AudioInput`/`AudioOutput`
> are aliases for `Input`/`Output`. The orchestrator drives the graph via
> `CompiledGraphEngine::process()`.

### Control path (soft RT)

Communication between the control thread and the I/O callback uses the
**actor mailbox** — messages are `CommandEnum` variants, sent via `ActorRef<CommandEnum>`
and drained inline inside the callback tick. No separate queue types are needed.

`rill-patchbay` runs control actors:

| Component | Spawn mechanism | Trigger | Output |
|---|---|---|---|
| **Servo\<A: Automaton\>** | `system.spawn_detached_tokio()` | Receives `CommandEnum::ClockTick` via actor mailbox | Sends `CommandEnum::SetParameter` to `graph_ref` |
| **LFO / Envelope (green thread)** | `tokio::spawn` (via `automaton_task.rs`) | `tokio::time::interval` | `mpsc::Sender<f64>` |
| **MIDI / Sensors** | OS thread (`MidiHub`) | `MidiBackend::poll()` | `ActorRef<ControlEvent>` → Patchbay::event_mailbox |

**Servo** (`rill-patchbay/src/engine.rs:463`) — the primary automaton-to-parameter bridge.
On each `CommandEnum::ClockTick` received from the graph:
1. Advances time: `state.time += dt`
2. Calls `automaton.step(&mut internal, &current_value, current_time, &action)` — signature is `(internal, current, time, action)`
3. Applies `ControlStrategy` (Absolute / Modulation) and `ConflictStrategy` (TouchOverride / BasePlusModulation / LastWriteWins) — defined in `rill-patchbay/src/strategy.rs`
4. Sends `CommandEnum::SetParameter` to the graph's `ActorRef<CommandEnum>`
5. The `SetParameter` lands in the graph's actor mailbox; next I/O callback tick, `actor.drain()` applies it

UI events reach the Servo as `CommandEnum::Automaton(AutomatonCommand::UiValue{..})`
or `UiRelease{..}` — no separate `UiCommand` channel exists.

**Automaton task** (`rill-patchbay/src/automaton_task.rs`) — an opt-in green thread
for running an automaton independently of the graph clock, using
`tokio::sync::mpsc::Sender<f64>` and `tokio::sync::watch` for cancellation.
(`PortCombiner` was removed — it duplicated `CommandEnum`'s role.)

### Communication channels

```
I/O callback tick:                     Actor mailbox (CommandEnum):
  actor.drain()  ◄──────────  SetParameter (servo → graph)
  generate() / process() / consume()
  port.propagate()                    Control path:
  ── ClockTick ──→ Servo ──→ automaton.step()
                             ── SetParameter ──→ graph_ref (next tick drain)
```

All control → signal communication uses `ActorRef<CommandEnum>` and the actor
mailbox (lock-free SPSC) — no blocking of the real-time signal thread.

### Cancellation

**Main Servo path:** `ServoState` (`Mutex<ServoState>`) has an `enabled: bool` field,
toggled via `CommandEnum::Automaton(AutomatonCommand::SetEnabled{..})`. When `false`,
the Servo skips processing on ClockTick. The tokio task exits when the actor system
drops — no explicit `watch` cancellation needed.

**Automaton task path** (`automaton_task.rs`): uses `tokio::sync::watch::Receiver<bool>`
for per-task cancellation — sending `true` causes the automaton loop to exit.

Sensors (MIDI, OSC) are stopped via their `Sensor::stop()` method, which
joins the polling thread and releases the backend.

### Rule of thumb

If data crosses threads, send `CommandEnum` variants through `ActorRef<CommandEnum>`.
Everything else is single-threaded within the signal graph running inside the
I/O callback. No external engine loop — `CompiledGraphEngine::process_tick()` runs
recursively through direct port pointers.

## Known pitfalls

- Root `examples/` were **stale** and have been removed. Use per-crate `examples/` for canonical usage.
- No CI workflows exist.
- Integration tests live in per-crate `tests/` directories, not a dedicated `rill-tests` crate.
- `rill-adrift` is the recommended entry point for external apps. Use `rill-adrift::rill_core` etc. to access individual crates through it.
- **Two-thread architecture**: the I/O callback runs the graph via `CompiledGraphEngine::process()`,
  driving node execution in topological order over a `FixedBuffer` pool. The control thread
  (soft RT) runs `rill-patchbay` actors (Servos, Sensors). Communication via
  `ActorRef<CommandEnum>`.
- `automaton_task.rs` originally referenced `PortCombiner` which was removed
  (duplicated `CommandEnum` functionality). The module works standalone
  (proven by tests) and can send values through any `mpsc::Sender<f64>`.

## Licensing

- **All workspace crates** — Apache 2.0 (see `LICENSE.md`).
- **Examples** (`examples/` in each crate) — MIT (see `LICENSE-MIT`).
- Do not add new licenses without explicit discussion.
