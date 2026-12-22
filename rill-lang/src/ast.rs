//! Abstract syntax tree produced by the parser.

use crate::error::Span;
use crate::mode::Mode;
use num_bigint::BigInt;
use num_rational::BigRational;

use crate::types::ty::ModuleId;
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// A type name reference in a declaration (`Double`, `Hz`, `Point`, ...).
pub type TypeName = String;

/// A source integer literal: the value an integer literal denotes before the
/// `Num` target decides its representation.
///
/// Haskell 2010 §6.4.1 makes an integer literal denote
/// `fromInteger (n :: Integer)`, so the literal's value is exact. Most
/// literals fit a machine word, so the common case is stored inline
/// ([`IntLit::Small`]); only a magnitude outside `i64` pays for a boxed
/// [`BigInt`] ([`IntLit::Big`]).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum IntLit {
    /// A literal whose value fits `i64`.
    Small(i64),
    /// A literal outside `i64`, boxed to keep the AST node small.
    Big(Box<BigInt>),
}

impl IntLit {
    /// Build from an exact `BigInt`, choosing the compact representation when
    /// the value fits `i64`.
    pub fn from_bigint(v: BigInt) -> IntLit {
        match num_traits::ToPrimitive::to_i64(&v) {
            Some(i) => IntLit::Small(i),
            None => IntLit::Big(Box::new(v)),
        }
    }

    /// The exact value.
    pub fn to_bigint(&self) -> BigInt {
        match self {
            IntLit::Small(i) => BigInt::from(*i),
            IntLit::Big(b) => (**b).clone(),
        }
    }

    /// The `i64` the `Int` track carries, with GHC's overflow semantics: a
    /// value outside `i64` is reduced modulo `2^64` and reinterpreted as
    /// two's-complement (GHC warns `-Woverflowed-literals` and takes the low
    /// 64 bits). In-range values are returned unchanged.
    pub fn truncated_i64(&self) -> i64 {
        match self {
            IntLit::Small(i) => *i,
            IntLit::Big(b) => crate::lower::literal_to_i64(b),
        }
    }

    /// The `Double` this literal denotes through `fromInteger`: correctly
    /// rounded (the compact case converts the `i64` directly, which rounds to
    /// nearest-even in Rust; the big case parses the decimal text).
    pub fn to_f64(&self) -> f64 {
        match self {
            IntLit::Small(i) => *i as f64,
            IntLit::Big(b) => crate::lower::literal_to_f64(b),
        }
    }

    /// The negated literal (Haskell 2010 §3.8's negative literal is one
    /// literal, not an application).
    pub fn negated(&self) -> IntLit {
        match self {
            IntLit::Small(i) => match i.checked_neg() {
                Some(n) => IntLit::Small(n),
                None => IntLit::Big(Box::new(-BigInt::from(*i))),
            },
            IntLit::Big(b) => IntLit::from_bigint(-(**b).clone()),
        }
    }
}

/// A NUMERIC LITERAL at its INITIAL AST representation — what the source
/// digits denote before the `Num`/`Fractional` context picks the final type
/// (`Int`, `Integer`, `Double`, ...). Haskell 2010 §6.4.1 gives a literal the
/// meaning `fromInteger (n :: Integer)` / `fromRational (r :: Rational)`, so
/// the value is exact and the spelling is kept for rendering. The final
/// representation (the lifted type, or `I#`/`D#`/`IS`/`IP`/`IN` in the IR) is
/// decided LATER by inference and lowering — never here.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum NumericLit {
    /// An integer literal (`42`, `-3`), exact.
    Integer(IntLit),
    /// A fractional literal (`3.5`, `1e-3`), exact value plus source spelling.
    Fractional(Box<BigRational>, String),
}

impl NumericLit {
    /// The exact rational value: an integer literal is `n/1`.
    pub fn to_rational(&self) -> BigRational {
        match self {
            NumericLit::Integer(v) => BigRational::from_integer(v.to_bigint()),
            NumericLit::Fractional(r, _) => (**r).clone(),
        }
    }
}

impl From<i64> for IntLit {
    fn from(v: i64) -> Self {
        IntLit::Small(v)
    }
}

impl std::fmt::Display for IntLit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IntLit::Small(i) => write!(f, "{i}"),
            IntLit::Big(b) => write!(f, "{b}"),
        }
    }
}

/// A type expression in a declaration: concrete names, type variables,
/// constructor application, function types, and capacity literals.
/// A type-expression node in a declaration signature.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum TypeExpr {
    /// A concrete type name or a type variable.
    TName(String),
    /// A constructor application: `f a`, `List Double`.
    TApp(String, Vec<TypeExpr>),
    /// A curried function type: `a -> b`.
    TFunc(Vec<TypeExpr>, Box<TypeExpr>),
    /// Explicit universal quantification: `forall a b. T`.
    TForall(Vec<String>, Box<TypeExpr>),
    /// A class-constrained type: `C v => T`, `(C v, C w) => T`. Each
    /// constraint is a `(class name, type variable)` pair and constrains the
    /// type VARIABLE it names; the body type follows. Generic over the class
    /// (`Ix` is not special).
    TConstrained(Vec<(String, String)>, Box<TypeExpr>),
    /// An UNBOXED 1-tuple type `(# a #)` — GHC's `UnboxedTuples` result shape
    /// of `indexArray#`.
    ///
    /// COMPILER-ONLY: the parser never produces this variant (`#` is not a
    /// lexeme), so no source text can spell it. Fixed arity (no `Vec`): an
    /// unboxed tuple has no heap indirection, so a heap-allocated component
    /// list would defeat the representation.
    TUnboxedTuple1(Box<TypeExpr>),
    /// An UNBOXED 2-tuple type `(# a, b #)`.
    TUnboxedTuple2(Box<TypeExpr>, Box<TypeExpr>),
    /// An UNBOXED 3-tuple type `(# a, b, c #)`.
    TUnboxedTuple3(Box<TypeExpr>, Box<TypeExpr>, Box<TypeExpr>),
}

impl TypeExpr {
    /// The number of function arguments (0 for a non-function type).
    pub fn arg_count(&self) -> usize {
        match self {
            TypeExpr::TFunc(args, _) => args.len(),
            TypeExpr::TForall(_, inner) => inner.arg_count(),
            TypeExpr::TConstrained(_, inner) => inner.arg_count(),
            _ => 0,
        }
    }
    /// The argument type expressions (empty for a non-function type).
    pub fn arg_types(&self) -> &[TypeExpr] {
        match self {
            TypeExpr::TFunc(args, _) => args,
            TypeExpr::TForall(_, inner) => inner.arg_types(),
            TypeExpr::TConstrained(_, inner) => inner.arg_types(),
            _ => &[],
        }
    }
    /// The DECLARED result type of a signature: the tail of a `TFunc`, the
    /// signature ITSELF when it is not a function (a bare selector `a`, a
    /// nullary `mempty: m`), delegating through a `TForall` binder or a class
    /// context.
    ///
    /// The sibling of [`Self::arg_types`], and it obeys the same wrapper rules —
    /// a signature's result is a FACT of the declaration, never something a
    /// caller should re-derive from the arguments it happens to see.
    pub fn result_type(&self) -> &TypeExpr {
        match self {
            TypeExpr::TFunc(args, ret) if !args.is_empty() => ret,
            TypeExpr::TForall(_, inner) => inner.result_type(),
            TypeExpr::TConstrained(_, inner) => inner.result_type(),
            other => other,
        }
    }
    /// The number of arguments a method signature accepts: the arity of a
    /// `TFunc`, `1` for a bare (class-var selector) signature, delegating
    /// through a `TForall` binder or a class context.
    pub fn sig_arg_count(&self) -> usize {
        match self {
            TypeExpr::TFunc(args, _) => args.len(),
            TypeExpr::TForall(_, inner) => inner.sig_arg_count(),
            TypeExpr::TConstrained(_, inner) => inner.sig_arg_count(),
            _ => 1,
        }
    }
    /// Whether this signature carries a class context (`C v => T`), looking
    /// through an explicit `forall` binder (`forall v. C v => T`).
    ///
    /// This is a SHAPE test, not a typing rule: a constrained definition's body
    /// is type-checked once, under its given constraints (design §3.0). It is
    /// used to recognize the declarations whose class variable stays ABSTRACT
    /// until a call site supplies the dictionary.
    pub fn is_constrained(&self) -> bool {
        match self {
            TypeExpr::TConstrained(..) => true,
            TypeExpr::TForall(_, inner) => inner.is_constrained(),
            _ => false,
        }
    }
}

/// A match pattern. The case convention: an uppercase-initial identifier is a
/// constructor, a lowercase-initial identifier is a variable binding, `_` is a
/// wildcard.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Pattern {
    /// Binds the whole matched value to a name (`x`).
    Var(String),
    /// Matches anything, binds nothing (`_`).
    Wild,
    /// A numeric literal pattern (`2`, `3.5`, `-1`) at its INITIAL AST
    /// representation. Haskell 2010 §3.17.2 matches it through `(==)` at the
    /// pattern's lifted type (with `fromInteger`/`fromRational` for the value),
    /// so the final type (`Int`, `Integer`, `Double`, ...) is decided by the
    /// scrutinee's type, not by this node.
    NumericLit(NumericLit),
    /// A character literal pattern `'a'` — a literal at the lifted type
    /// `Char` (Haskell 2010 §3.17.2: a literal pattern `k` matches `v` iff
    /// `v == k` through `Eq`). It is NOT a constructor pattern against any
    /// unlifted representation constructor.
    CharLit(char),
    /// A string literal pattern `"ab"` — a literal at the lifted type
    /// `String = [Char]` (Haskell 2010 §6.1.2), matched by `(==)` at `[Char]`
    /// like any other literal pattern (§3.17.2).
    StrLit(String),
    /// Constructor application with (possibly nested) argument patterns.
    ///
    /// `True` / `False` are ordinary constructor patterns of the Prelude's
    /// `data Bool = False | True`, so this is the ONLY pattern form a boolean
    /// match uses — there is no separate boolean-literal pattern.
    Ctor(String, crate::types::ty::ModuleId, Vec<Pattern>),
    /// Record (labeled-field) pattern `R { a = x, b = y }` / `R {}`. The
    /// fields are matched in WRITTEN order (Haskell 2010 §3.17.2); an unnamed
    /// field is `Wild`. Desugared to a constructor pattern once the declaration
    /// is known.
    Record(String, crate::types::ty::ModuleId, Vec<(String, Pattern)>),
    /// As-pattern `var@apat` (GHC's terminology, Haskell 2010 §3.17): binds
    /// `var` to the value the inner `apat` matches, with the SAME strictness as
    /// the inner pattern. No whitespace is allowed around `@` (§3.17.2).
    As(String, Box<Pattern>),
    /// Irrefutable (lazy) pattern `~pat`: matches without evaluating the
    /// scrutinee; a variable bound inside is matched lazily when used
    /// (Haskell 2010 §3.17.2).
    Irrefutable(Box<Pattern>),
    /// Bang pattern `!pat` — force the matched value to WHNF before matching
    /// the inner pattern (GHC-style extension; no deep strictness).
    Bang(Box<Pattern>),
    /// An UNBOXED 1-tuple pattern `(# a #)` — COMPILER-ONLY, never parsed.
    UnboxedTuple1(Box<Pattern>),
    /// An UNBOXED 2-tuple pattern `(# a, b #)` — COMPILER-ONLY.
    UnboxedTuple2(Box<Pattern>, Box<Pattern>),
    /// An UNBOXED 3-tuple pattern `(# a, b, c #)` — COMPILER-ONLY.
    UnboxedTuple3(Box<Pattern>, Box<Pattern>, Box<Pattern>),
}

impl Pattern {
    /// Stamp `id` on every constructor pattern in this tree that has no owner.
    ///
    /// The counterpart of [`Expr::adopt`] for the PATTERN side. An earlier note
    /// here said "a pattern binds names, it never references an entity", which
    /// is wrong: `Ctor` references `Just`, `(,)`, `:` — an entity with an owner
    /// (Haskell 2010 §5.5.2). Not recording it is why a prelude body's
    /// `(st, a)` was resolved in the READER's scope, so a user
    /// `data Tuple2 = MyPair Double` broke every method with a pair pattern.
    ///
    /// An ALREADY-stamped subtree keeps its owner: adoption states whose text
    /// the tree is, and a subtree generated elsewhere carries that stamp.
    pub fn adopt(&mut self, id: ModuleId) {
        match self {
            Pattern::Ctor(_, owner, args) => {
                if *owner == ModuleId::default() {
                    *owner = id;
                }
                for a in args.iter_mut() {
                    a.adopt(id);
                }
            }
            Pattern::Record(_, owner, fields) => {
                if *owner == ModuleId::default() {
                    *owner = id;
                }
                for (_, p) in fields.iter_mut() {
                    p.adopt(id);
                }
            }
            Pattern::As(_, inner) => inner.adopt(id),
            Pattern::Irrefutable(inner) => inner.adopt(id),
            Pattern::Bang(inner) => inner.adopt(id),
            Pattern::UnboxedTuple1(a) => a.adopt(id),
            Pattern::UnboxedTuple2(a, b) => {
                a.adopt(id);
                b.adopt(id);
            }
            Pattern::UnboxedTuple3(a, b, c) => {
                a.adopt(id);
                b.adopt(id);
                c.adopt(id);
            }
            Pattern::Var(_)
            | Pattern::Wild
            | Pattern::NumericLit(_)
            | Pattern::CharLit(_)
            | Pattern::StrLit(_) => {}
        }
    }

    /// This pattern with any leading bang markers stripped: `!x` → `x`,
    /// `!!x` → `x`. Shape-based analyses (constructor/variable tests,
    /// exhaustiveness) look through the markers; lowering re-emits the force.
    pub fn strip_bang(&self) -> &Pattern {
        match self {
            Pattern::Bang(inner) => inner.strip_bang(),
            other => other,
        }
    }

    /// The CONSTRUCTOR SHAPE of this pattern, looking through wrappers that do
    /// not change which constructor (if any) it tests: bang markers, as-patterns
    /// and irrefutable patterns. Used by STATIC analyses (exhaustiveness, sum
    /// derivation, pattern variable collection) that ask "what does this pattern
    /// match?", not "what does it force?".
    pub fn shape(&self) -> &Pattern {
        match self {
            Pattern::Bang(inner) => inner.shape(),
            Pattern::As(_, inner) => inner.shape(),
            Pattern::Irrefutable(inner) => inner.shape(),
            other => other,
        }
    }
}

/// One guard of a guarded equation/alternative (Haskell 2010 §3.13, §4.4.3).
///
/// The Report gives three forms, all evaluated left to right in a
/// comma-separated sequence; a guard that fails rejects the whole alternative
/// and moves to the next one:
///
/// * `Bool(e)` — a boolean guard, equivalent to `True <- e`;
/// * `Pat(p, e)` — a pattern guard: match `e` against `p`, binding its
///   variables for the following guards and the body;
/// * `Let(decls)` — local declarations, always succeeding.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Guard {
    /// Boolean guard expression (must have type `Bool`).
    Bool(Expr),
    /// Pattern guard `pat <- expr`.
    Pat(Pattern, Expr),
    /// Local declaration guard `let decls`.
    Let(Vec<Decl>),
}

/// One `case` arm: a pattern, then a sequence of `(guards, body)` alternatives.
///
/// A guard-less alternative (`pattern -> body`) carries an EMPTY guard
/// sequence — Haskell 2010 §3.13 gives it no guard at all, so there is no
/// "always true" sentinel a user could shadow. A guarded alternative
/// (`pattern | g1, g2 -> body`) carries its comma-separated guard sequence.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct MatchArm {
    /// The pattern tested against the scrutinee.
    pub pattern: Pattern,
    /// `(guard_sequence, body_expr)` alternatives, evaluated in order; the
    /// first whose guards all succeed runs its body. An empty guard sequence
    /// is an unconditional alternative.
    pub guards: Vec<(Vec<Guard>, Expr)>,
    /// Span of the whole arm (for diagnostics).
    pub span: Span,
}

/// One statement of a `do` block.
///
/// `do` is a FIRST-CLASS source form (Haskell 2010 §3.14), not a parser-private
/// shorthand: the block's shape is what the passes must iterate. Keeping it as a
/// node means no pass has to recognise a desugared `bind` BY NAME — the sugar is
/// eliminated where the sugar lives.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum DoStmt {
    /// `p <- e` — a monadic bind. The LEFT side is a PATTERN (Haskell 2010
    /// §3.17): `x <- e` binds a variable, `Just y <- e` destructures, `_ <- e`
    /// binds nothing. Carrying `Pattern` rather than a name is what makes the
    /// three the one form the Report gives them.
    Bind(Pattern, Box<Expr>),
    /// `let decls` — an inline binding GROUP for the rest of the block.
    ///
    /// The declarations are carried as written, exactly like a `where` block:
    /// `let` is `let decls in …` with the block's tail as the body, so a
    /// pattern binding, a local function and a plain name are all just
    /// declarations. Carrying a name beside an expression was a NARROWER form
    /// than the language's, and it is what made `let (q, r) = e` unparseable in
    /// a `do` block.
    Let(Vec<Decl>),
    /// `e` — a bare statement whose value the bind discards.
    Stmt(Box<Expr>),
}

/// A rill-lang expression node.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Expr {
    /// A numeric literal (`42`, `3.5`, `1e-3`) at its INITIAL AST
    /// representation, with its source span. The exact value and spelling are
    /// kept; the final lifted type (`Int`, `Integer`, `Double`, ...) is decided
    /// by the context (§6.4.1), never by this node.
    NumericLit(NumericLit, Span),
    /// Imaginary literal is gone (Haskell 2010 has no imaginary literal).
    /// Unit literal `()` — the sole inhabitant of the unit type, `Con("()", [])`.
    Void(Span),
    /// Character literal, e.g. `'a'` — Haskell 2010 §6.1.2 makes it a nullary
    /// constructor of `Char`. A string literal is desugared by the parser into
    /// a list of these (`String` is `[Char]`).
    Ch(char, Span),
    /// A HANDLE to a name — a definition or a bound parameter.
    ///
    /// This is what GHC Core calls a `Var`: the thing β-reduction substitutes
    /// for, a CAF read, a captured binding. It is NOT an application, and the
    /// distinction is GHC's own (`-ddump-ds`, measured):
    ///
    /// ```haskell
    /// g = \y -> y     -- definition: a lambda
    /// h = g (IS 1#)   -- application: App(Var g, arg)
    /// k = g           -- reference: Var g, with NO App at all
    /// ```
    ///
    /// Haskell 2010 has no zero-argument application: `f` and `f ()` differ by an
    /// ARGUMENT, and `()` is an ordinary value (the unit constructor), not the
    /// absence of one. A CONSTANT is not an application either — `x = 42` is a
    /// CAF, `x = I# 42#` in Core and `IS! [42#]` in STG.
    ///
    /// [`Expr::Apply`] therefore always carries at least one argument; an
    /// `Apply` with an empty `args` is not a "reference", it is the malformed
    /// state this node exists to prevent.
    /// A REFERENCE to a name, OWNED by the module whose text wrote it.
    ///
    /// THE OWNER IS ALWAYS KNOWN. A name resolves in the scope it was WRITTEN
    /// in (§5.5.2 — an inlining site is not a scope), and that scope is a
    /// property of the text, not of whatever module happens to be compiling it.
    /// A body inlined from another module therefore keeps resolving its free
    /// names in ITS own scope: the Prelude's `show x = __show_int x` reaches
    /// `Compiler.__show_int` whether it is typed for `prelude` or inlined into
    /// `Main`.
    ///
    /// This is GHC's `Name` with its `NameSort` and `Module` attached: an
    /// `OccName` alone cannot say which module's binding it denotes.
    ///
    /// The field used to be `Option<ModuleId>`, where `None` meant "resolve from
    /// the module being compiled". That spelling made the answer depend on the
    /// READER instead of the text, and every consumer had to remember the
    /// substitution — `owner.unwrap_or(ctx.module)`. MEASURED, seven separate
    /// defects came from a site that forgot it (`unknown identifier __show_int`,
    /// `unknown inRange`, `unknown rangeSize`, `unknown !`), each looking like a
    /// different bug because none of them named the real one. A `None` that only
    /// ever means "the current module" carries no information, so it is not a
    /// state — it is a chore.
    Ref(String, crate::types::ty::ModuleId, Span),
    /// Application `e a1 a2 …` — `App` in GHC Core. `args` is NEVER empty (see
    /// [`Expr::Ref`]): a bare name is a reference, not an application.
    ///
    /// The callee is an EXPRESSION, not a name. A named call (`f x`) is
    /// `Apply { callee: Ref("f", span), args: [x] }`; a projection or a lambda
    /// in callee position (`(k.unKleisli) x`, `(\y -> y) 1.0`) is the same node
    /// with a different callee. There is ONE application form: two of them
    /// (`Apply { name }` and `ApplyExpr { callee }`) meant every pass that
    /// reasons about application implemented the same decision twice and the
    /// copies drifted — measured in `reduce`, where the name form honoured
    /// `needs_caller_type`/`has_bang_param` and the expression form did not,
    /// so a field-bound `let` was inlined on one path and kept on the other.
    ///
    /// Build one with [`Expr::apply`]; read a name-dispatched callee with
    /// [`Expr::callee_name`].
    Apply {
        /// The callee: `Ref(name)` for a named call, any expression otherwise.
        callee: Box<Expr>,
        /// The ONE argument.
        ///
        /// Application is curried (Haskell 2010 §4.3.3), so a node carries
        /// exactly one argument and a multi-argument source form is a SPINE of
        /// these nodes. The arity is therefore in the TYPE: an empty or
        /// five-element application is not a shape this node can have, so no
        /// pass has to decide what one would mean.
        arg: Box<Expr>,
        /// Full span of the application.
        span: Span,
    },
    /// Unary negation `-expr`.
    Neg(Box<Expr>, Span),
    /// `let decls in body` — expression-level mutually-recursive bindings.
    Let {
        /// Definitions (may contain Anchors and Locals).
        decls: Vec<Decl>,
        /// The expression these bindings are visible in.
        body: Box<Expr>,
        /// Full span.
        span: Span,
    },
    /// A record CONSTRUCTION: `P { x = 1.0, y = 2.0 }`.
    ///
    /// One node, like GHC's `RecordCon` (`-ddump-parsed-ast` measures `P { y =
    /// 2.0, x = 1.0 }` as a single `RecordCon`, not as an application of `P` to
    /// a field bundle). Two reasons it cannot be `Apply`:
    ///
    /// 1. **Arity.** A constructor is the only n-ary form in this language, so
    ///    `P { x, y }` gives `P` TWO arguments. Packing them into one
    ///    `Expr::Record` argument would restate the arity as one.
    /// 2. **The head is not a value.** `P` here is a constructor NAME, not a
    ///    reference: GHC resolves `{ … }` after a name differently by what the
    ///    name is — construction for a constructor, an UPDATE for a variable.
    ///    `Ref("P")` said "the value named P", which this is not.
    ///
    /// The fields keep their SOURCE order: §3.15 lets a construction name them
    /// in any order, and the declaration's order is what decides the argument
    /// order — a fact only the type environment has.
    Ctor {
        /// The constructor's name (`P`, `NT`, `ST`).
        ctor: String,
        /// The fields as written: name → value, in source order.
        /// The fields as written, in SOURCE order.
        ///
        /// A field is `Some(name)` for a record construction (`P { x = 1 }`)
        /// and `None` for a POSITIONAL one (`P 1 2`, `(1, 2)`). The distinction
        /// belongs to the construction, not to the field: an n-ary constructor
        /// takes its arguments by position (Haskell 2010 §4.2.1 — `con atype₁ …
        /// atypeₖ`), and a tuple is exactly such a constructor, so `(1, 2)` is
        /// ONE construction of `(,)` with two positional fields — never the
        /// curried application `((,) 1) 2`, which would make the outer node
        /// belong to the second component.
        fields: Vec<(Option<String>, Expr)>,
        /// The module whose text wrote this construction (Haskell 2010 §5.5.2).
        ///
        /// A constructor NAME is an entity, and an entity belongs to the module
        /// that declared it — the same rule [`Pattern::Ctor`] follows. Without
        /// this the name was resolved in the READER's scope: measured on the
        /// Prelude's `instance Monad IO where { return x = IO (\w -> (w, x)) }`,
        /// whose `(w, x)` was resolved in the program's module, where a user
        /// `data Tuple2 = MyPair Double` answers arity 0 for the SAME spelling
        /// (`Symbol` is keyed by spelling alone). The prelude body then produced
        /// `Con(Tuple2, [])` and every `do`/`>>=` failed with "applied to 0
        /// argument(s) on one side and 2 on the other".
        owner: crate::types::ty::ModuleId,
        /// Full span.
        span: Span,
    },
    /// Late-binding actor parameter: `?name` or `?name=default`.
    ActorParam {
        /// Parameter name (without `?` prefix).
        name: String,
        /// Optional default value expression.
        default: Option<Box<Expr>>,
        /// Source span.
        span: Span,
    },
    /// Field projection `record.field`.
    FieldProject {
        /// Record expression.
        record: Box<Expr>,
        /// Field name.
        field: String,
        /// Span.
        span: Span,
    },
    /// COW field mutation `record.field := value`.
    FieldUpdate {
        /// Record expression.
        record: Box<Expr>,
        /// Field name.
        field: String,
        /// New value expression.
        value: Box<Expr>,
        /// Span.
        span: Span,
    },
    /// Pattern matching over a value (a sum or a scalar).
    Match {
        /// Scrutinee expression.
        scrutinee: Box<Expr>,
        /// Arms.
        arms: Vec<MatchArm>,
        /// Span.
        span: Span,
    },
    /// Conditional expression `if cond then a else b`.
    // There is NO `If`: `if c then a else b` IS
    // `case c of { True -> a; False -> b }`. Haskell 2010 §3.14 states the
    // identity and GHC 9.10.3 `-ddump-ds` produces the same Core for both, so
    // the node existed only as a spelling the parser had not removed yet — and
    // it cost a second branching form in lowering (four blocks joined by
    // `BranchCtor`/`Fallthrough` against the `case` form's one).
    /// Lambda abstraction: ONE parameter over a body.
    ///
    /// ONE, because application is unary (Haskell 2010 §4.4.3.1: `\x y -> e`
    /// is `\x -> \y -> e`). A `Vec<Param>` here allowed the n-ary form to be
    /// WRITTEN, so four places then had to normalize it back — the parser's
    /// currying pass, `peel_lambda_nest`, `compile_dict_method` and
    /// `lower_fragment` — and each carried a "the tail belongs to the inner λ"
    /// rule that the model itself could have made impossible.
    ///
    /// A source form with several parameters is SUGAR: [`Param::lambda_wrap`]
    /// builds the nest, and nothing downstream sees a multi-parameter node.
    Lambda {
        /// The one parameter.
        ///
        /// BOXED because `Expr` has a measured size ceiling: 72 bytes on
        /// x86-64, pinned by `the_fractional_payload_stays_boxed` because a
        /// larger `Expr` re-arms a SIGSEGV in `lower_value_expected`'s
        /// recursion (`ix.rs`). `Param` is 48 bytes inline and the old
        /// `Vec<Param>` was 24, so holding it by value pushed `Expr` to 80;
        /// a `Box` costs one pointer, like `body`.
        param: Box<Param>,
        /// Body expression.
        body: Box<Expr>,
        /// Span.
        span: Span,
    },
    /// Expression type annotation `expr :: TypeExpr` (Haskell 2010 §3.12).
    ///
    /// A type-level construct: inference pins the inner expression's type to
    /// the annotation, and lowering erases the node (the inner expression
    /// lowers unchanged). Desugaring keeps it, because inference runs after
    /// desugar — erasing it there would discard the only record of the
    /// annotation before anything reads it.
    Annot {
        /// The annotated expression.
        expr: Box<Expr>,
        /// The declared type.
        ty: TypeExpr,
        /// Full span, from the expression through the type.
        span: Span,
    },
    /// There is no list-literal node. `[e1, e2]` is the list CONSTRUCTORS
    /// applied — `e1 : e2 : []` (Haskell 2010 §4.1.3:
    /// `data [] a = [] | a : [a]`) — so the parser desugars it to
    /// `cons e1 (cons e2 [])` and `[]` to `Ref("[]")`. One representation of a
    /// list value, and no node whose typing had to be invented separately.
    /// Map literal is NOT a language form: Haskell 2010 §6.3 declares no `Map`
    /// and no `Set`, so a `{ "k": v }` literal had no type to denote. It used to
    /// exist as `MapLit`, typed `Con("Map", …)` — a name the registry answers
    /// `None` for — which made it the one place a type came from a string
    /// literal instead of a declaration. A module-level `{ k: v }` is a record
    /// literal whose constructor comes from the expected type.
    /// An application of one of the PRELUDE's internal kernels, bound at
    /// PARSE time rather than resolved by name in a later pass.
    ///
    /// This node exists because a reserved SPELLING is not enough. `__gcd`,
    /// `__ratio_percent` and `__fault` were compared literally in `infer` and
    /// in `lower`, but `reduce` runs BETWEEN them (`lib.rs`), and a user
    /// definition of a kernel spelling that carries a type signature was
    /// β-reduced into the Prelude's body before lowering ever saw the name:
    ///
    /// ```text
    /// __gcd :: Integer -> Integer -> Integer; __gcd a b = 99;
    /// gcd 12 18   --  expected 6, answered 99
    /// ```
    ///
    /// The same defect class had already been fixed twice by adding a third
    /// name comparison (Task 3 rounds 2 and 3). A name is the wrong carrier:
    /// every pass that resolves names has to know the list, and every new pass
    /// can forget it. Binding the operation to a NODE removes the carrier —
    /// there is no `Ref` for a pass to look up, substitute, or inline, so
    /// `infer`, `reduce` and `lower` are all interception-proof by
    /// construction, and a future pass inherits that without knowing the
    /// spellings exist.
    ///
    /// The conversion happens ONCE, in the parser's currying walk (see
    /// `parser::curry_expr`), which is also how the PRELUDE text itself gets
    /// its nodes. That is the only place the reserved spellings appear as
    /// strings.
    /// A `do { … }` block (Haskell 2010 §3.14): a FLAT sequence of statements
    /// plus the block's final expression.
    ///
    /// This is a first-class form rather than a desugaring to `bind` chains: a
    /// block's length must not become tree depth, and no pass may depend on the
    /// name `bind`. The passes iterate `stmts` and recurse only into each
    /// statement's own expression, so `do` costs O(1) stack in its LENGTH.
    Do {
        /// The block's statements, in source order.
        stmts: Vec<DoStmt>,
        /// The block's result expression.
        result: Box<Expr>,
        /// Full span of the block.
        span: Span,
    },
}

impl Expr {
    /// Stamp `id` on EVERY reference in this tree — see [`Decl::adopt`].
    ///
    /// A freshly parsed compilation unit is exactly one module (§5.1), so every
    /// reference in it was written by that module. This walks the tree once and
    /// records the fact, instead of leaving a placeholder that each consumer
    /// would have to interpret.
    pub fn adopt(&mut self, id: ModuleId) {
        match self {
            // A reference that ALREADY has a real owner keeps it: adoption states
            // whose text the tree is, and a subtree generated elsewhere (a derived
            // instance body, an inlined fragment) carries that module's stamp.
            // Overwriting it would silently move the subtree into this module's
            // scope — measured: a derived `Eq [a]` body's `==` was re-stamped with
            // the program's id and became "unknown `==` in value lowering".
            Expr::Ref(_, owner, _) => {
                if *owner == ModuleId::default() {
                    *owner = id;
                }
            }
            Expr::Apply { callee, arg, .. } => {
                callee.adopt(id);
                arg.adopt(id);
            }
            Expr::Neg(inner, _) => inner.adopt(id),
            Expr::Let { decls, body, .. } => {
                for d in decls.iter_mut() {
                    d.adopt(id);
                }
                body.adopt(id);
            }
            Expr::Ctor { owner, fields, .. } => {
                // The NAME is a reference too, so it carries the writing
                // module — `(w, x)` inside the Prelude's `Monad IO` body is the
                // PRELUDE's pair, not the reader's `Tuple2`.
                if *owner == ModuleId::default() {
                    *owner = id;
                }
                for (_, e) in fields.iter_mut() {
                    e.adopt(id);
                }
            }
            Expr::ActorParam { default, .. } => {
                if let Some(e) = default {
                    e.adopt(id);
                }
            }
            Expr::FieldProject { record, .. } => record.adopt(id),
            Expr::FieldUpdate { record, value, .. } => {
                record.adopt(id);
                value.adopt(id);
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                scrutinee.adopt(id);
                for arm in arms.iter_mut() {
                    // THE ARM'S PATTERN IS A REFERENCE TOO: `case x of { Just y
                    // -> … }` names a constructor entity, so it carries the
                    // module whose text wrote it.
                    arm.pattern.adopt(id);
                    for (guards, body) in arm.guards.iter_mut() {
                        for g in guards.iter_mut() {
                            match g {
                                Guard::Bool(e) => e.adopt(id),
                                Guard::Pat(p, e) => {
                                    p.adopt(id);
                                    e.adopt(id);
                                }
                                Guard::Let(ds) => {
                                    for d in ds.iter_mut() {
                                        d.adopt(id);
                                    }
                                }
                            }
                        }
                        body.adopt(id);
                    }
                }
            }
            Expr::Lambda { body, .. } => body.adopt(id),
            Expr::Annot { expr, .. } => expr.adopt(id),
            Expr::Do { stmts, result, .. } => {
                for stmt in stmts.iter_mut() {
                    match stmt {
                        DoStmt::Bind(_, e) | DoStmt::Stmt(e) => e.adopt(id),
                        DoStmt::Let(ds) => {
                            for d in ds.iter_mut() {
                                d.adopt(id);
                            }
                        }
                    }
                }
                result.adopt(id);
            }
            Expr::NumericLit(..) | Expr::Void(_) | Expr::Ch(..) => {}
        }
    }

    /// A named application of ONE argument: `Apply { callee: Ref(name), arg }`.
    ///
    /// The ONE constructor for a named call, so no caller can build an
    /// application whose callee is a name in some other shape.
    ///
    /// A source form with several arguments is a CHAIN, not one node (Haskell
    /// 2010 §4.3.3) — use [`Self::apply_chain`], which is the only place a
    /// multi-argument spelling becomes nodes.
    pub fn apply(
        name: impl Into<String>,
        arg: Expr,
        owner: crate::types::ty::ModuleId,
        span: Span,
    ) -> Expr {
        Expr::Apply {
            callee: Box::new(Expr::Ref(name.into(), owner, span)),
            arg: Box::new(arg),
            span,
        }
    }

    /// A named application of SEVERAL arguments, as the curried chain
    /// `f a b` ≡ `((f a) b)`.
    ///
    /// Produces one [`Expr::Apply`] per argument. An EMPTY list is a bare
    /// reference (Haskell 2010 has no zero-argument application), which is why
    /// the result is an `Expr` and not an `Apply` field.
    pub fn apply_chain(
        name: impl Into<String>,
        args: Vec<Expr>,
        owner: crate::types::ty::ModuleId,
        span: Span,
    ) -> Expr {
        let name: String = name.into();
        let mut it = args.into_iter();
        let Some(first) = it.next() else {
            return Expr::Ref(name, owner, span);
        };
        let mut chain = Expr::apply(name, first, owner, span);
        for a in it {
            // A LINK'S SPAN COVERS CALLEE AND ARGUMENT — never just the
            // argument, and never the whole enclosing expression.
            //
            // It used to be the ARGUMENT's span alone ("so the outer node is
            // spanned at `b`"), which gave an `Apply` and its argument the SAME
            // key in inference's `value_tys` map (keyed by span). When the
            // argument was a lambda, the application's RESULT type overwrote
            // the lambda's own: MEASURED on `ixmap bounds (\p -> (snd p, fst
            // p)) a`, the lambda and the Apply both sat at (54,72), the Apply
            // recorded `(Array (Integer,Integer) Double) -> Array (...)` over
            // the lambda's `(Integer,Integer) -> (Integer,Integer)`, and
            // lowering bound the index `i` to the ARRAY — `no instance of Ix
            // for type Array (Tuple2 Integer Integer) Double`. Whole-expression
            // spans were the earlier bug in the other direction (`readArray a
            // 1`, where the selection was keyed at the argument). The merge is
            // distinct from BOTH the argument and the callee.
            let link_span = chain.span().merge(a.span());
            chain = Expr::Apply {
                callee: Box::new(chain),
                arg: Box::new(a),
                span: link_span,
            };
        }
        chain
    }

    /// Apply an EXPRESSION to several arguments, as the curried chain.
    ///
    /// The expression-callee counterpart of [`Self::apply_chain`]. An EMPTY list
    /// is the callee itself (`f` with nothing applied is the value `f`).
    pub fn apply_to(callee: Expr, args: Vec<Expr>, span: Span) -> Expr {
        let mut it = args.into_iter();
        let Some(first) = it.next() else {
            return callee;
        };
        let mut chain = Expr::Apply {
            callee: Box::new(callee),
            arg: Box::new(first),
            span,
        };
        for a in it {
            // A link's span covers callee and argument, for the same reason
            // as [`Self::apply_chain`].
            let link_span = chain.span().merge(a.span());
            chain = Expr::Apply {
                callee: Box::new(chain),
                arg: Box::new(a),
                span: link_span,
            };
        }
        chain
    }

    /// The callee's name when this is an application of a NAME, else `None`.
    ///
    /// Every name-dispatched arm (builtins, reserved kernels, constructors, FFI
    /// entries, user definitions) asks this instead of matching a `name` field,
    /// so a non-name callee automatically stays on the general call path.
    pub fn callee_name(&self) -> Option<&str> {
        match self {
            Expr::Apply { callee, .. } => match callee.as_ref() {
                Expr::Ref(name, _, _) => Some(name.as_str()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The callee itself, when it is a bare `Ref` name.
    ///
    /// Unlike [`Self::callee_name`] this works on ANY expression and answers
    /// "is this node a name?" — the form a match arm needs when it wants both
    /// the name and the borrowed node.
    pub fn callee_ref_name(&self) -> Option<&str> {
        match self {
            Expr::Ref(name, _, _) => Some(name.as_str()),
            _ => None,
        }
    }

    /// Flatten an application spine into `(head, arguments)`.
    ///
    /// The parser nests a curried application: `f a b` is
    /// `Apply { callee: Apply { callee: Ref("f"), args: [a] }, args: [b] }`.
    /// A pass that reasons about the CALLEE and its full ARGUMENT LIST (constant
    /// folding, name dispatch) wants one flat pair, not a spine to walk. A node
    /// that is not an application flattens to `(self, [])`.
    ///
    /// Measured need: `const_f64` matched only `callee: Ref("+")` with TWO
    /// sibling args, so `(1000.0 * 2.0)` in a scalar-parameter position did not
    /// fold and the call was rejected — where GHC accepts it.
    pub fn flatten_apply(&self) -> (&Expr, Vec<&Expr>) {
        let mut args: Vec<&Expr> = Vec::new();
        let mut head = self;
        while let Expr::Apply { callee, arg, .. } = head {
            args.push(arg.as_ref());
            head = callee.as_ref();
        }
        // The loop collected the INNERMOST argument first; a spine
        // `((f a) b)` must read `[a, b]`.
        args.reverse();
        (head, args)
    }

    /// Whether this node IS an integer literal — the syntactic class whose
    /// runtime representation (`Int`, `Integer` or `Double`) is decided by its
    /// expected type alone.
    ///
    /// `-3` counts: the parser folds the sign into an [`Expr::Neg`] over
    /// integer literal, and Haskell 2010 §3.8's negative literal is one literal,
    /// not an application of `negate` to a literal. This is the ONE definition
    /// of "integer literal" in the compiler — `reduce`'s annotation carrier,
    /// inference's widening rule and the `fromInteger` typing of a literal all
    /// consult it, so they cannot disagree about what a literal is (a
    /// disagreement is how `f 2` was accepted at `Double` while `f (-2)` was
    /// rejected).
    ///
    /// A parenthesised/annotated literal (`(2 :: Integer)`, `-3 :: Integer`) is
    /// NOT included: [`Expr::Annot`] supplies its own expected type at both the
    /// inference and lowering sites, which is stronger than the widening rule.
    pub fn is_int_literal(&self) -> bool {
        match self {
            Expr::NumericLit(NumericLit::Integer(_), _) => true,
            Expr::Neg(inner, _) => inner.is_int_literal(),
            _ => false,
        }
    }

    /// The arbitrary-precision value of this node when it is an integer literal
    /// ([`Self::is_int_literal`]), with the sign already applied.
    ///
    /// This is the shared constant fold: `Expr::Neg` negates in `BigInt`, so
    /// `-9223372036854775808` is the exact value `-(9223372036854775808)` and
    /// only the FINAL `Int`/`Double` conversion truncates or rounds.
    pub fn int_literal_value(&self) -> Option<BigInt> {
        match self {
            Expr::NumericLit(NumericLit::Integer(v), _) => Some(v.to_bigint()),
            Expr::Neg(inner, _) => inner.int_literal_value().map(|v| -v),
            _ => None,
        }
    }

    /// The compact integer literal this node is, with the sign folded in
    /// (`-3` is `IntLit::Small(-3)`). This is the fast path that avoids a
    /// `BigInt` for literals that fit `i64`.
    pub fn int_literal(&self) -> Option<IntLit> {
        match self {
            Expr::NumericLit(NumericLit::Integer(v), _) => Some(v.clone()),
            Expr::Neg(inner, _) => inner.int_literal().map(|v| v.negated()),
            _ => None,
        }
    }

    /// The source span of this node.
    pub fn span(&self) -> Span {
        match self {
            Expr::NumericLit(_, s)
            | Expr::Void(s)
            | Expr::Ch(_, s)
            | Expr::Ref(_, _, s)
            | Expr::Neg(_, s) => *s,
            Expr::Do { span, .. } => *span,
            Expr::Apply { span, .. }
            | Expr::Let { span, .. }
            | Expr::Ctor { span, .. }
            | Expr::ActorParam { span, .. }
            | Expr::FieldProject { span, .. }
            | Expr::FieldUpdate { span, .. }
            | Expr::Match { span, .. }
            | Expr::Lambda { span, .. }
            | Expr::Annot { span, .. } => *span,
        }
    }
}

/// A parameter declaration.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Param {
    /// Parameter name.
    pub name: String,
    /// Source span.
    pub span: Span,
    /// Whether this is a bang parameter (`f !x = …`, `\ !x -> …`): the
    /// argument is forced to WHNF on application entry.
    #[cfg_attr(feature = "serde", serde(default))]
    pub bang: bool,
}

impl Param {
    /// Wrap `body` in one unary λ per parameter, curried left to right:
    /// `[x, !y]` over `e` is `\x -> (\ !y -> e)`.
    ///
    /// This is Haskell 2010 §4.4.3.1's shortening read backwards — the ONE
    /// place a parameter list becomes the body it denotes, so no caller can
    /// invent a second place to keep parameters.
    pub fn lambda_wrap(params: &[Param], body: Expr) -> Expr {
        let mut lam = body;
        for p in params.iter().rev() {
            lam = Expr::Lambda {
                param: Box::new(p.clone()),
                body: Box::new(lam),
                span: p.span,
            };
        }
        lam
    }
}

/// One equation of a function-definition group, as written in the source.
///
/// This is the intermediate form the parser produces for the Haskell 2010
/// equation surface (guards, argument patterns). It is consumed by
/// [`crate::desugar`], which rewrites the whole group into a plain
/// [`Decl::Eval`]; it never reaches inference or lowering.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Equation {
    /// The argument patterns, one per formal parameter (`f 0.0 y = …` has two).
    pub patterns: Vec<Pattern>,
    /// The `(guard_sequence, body)` alternatives in source order. A plain
    /// `= body` equation is one alternative with an EMPTY guard sequence; a
    /// guarded equation (`| g1 = e1 | g2 = e2`) carries one alternative per
    /// guarded RHS, each with its comma-separated guard sequence (Haskell 2010
    /// §4.4.3.1). Never empty.
    pub guards: Vec<(Vec<Guard>, Expr)>,
    /// The equation's own `where` block (empty when absent).
    pub where_decls: Vec<Decl>,
    /// Span of the whole equation.
    pub span: Span,
}

impl Equation {
    /// Stamp `id` on this equation's PATTERNS, guards and bodies — see
    /// [`Decl::adopt`].
    ///
    /// Patterns are stamped too: a constructor pattern DENOTES an entity
    /// (Haskell 2010 §5.5.2), so it carries the same provenance a reference
    /// does — [`Pattern::adopt`] is where that is recorded.
    pub fn adopt(&mut self, id: ModuleId) {
        for p in self.patterns.iter_mut() {
            p.adopt(id);
        }
        for (guards, body) in self.guards.iter_mut() {
            for g in guards.iter_mut() {
                match g {
                    Guard::Bool(e) => e.adopt(id),
                    Guard::Pat(p, e) => {
                        p.adopt(id);
                        e.adopt(id);
                    }
                    Guard::Let(ds) => {
                        for d in ds.iter_mut() {
                            d.adopt(id);
                        }
                    }
                }
            }
            body.adopt(id);
        }
        for d in self.where_decls.iter_mut() {
            d.adopt(id);
        }
    }
}

/// One constructor of a `data` declaration.
///
/// `fields` is the whole shape: an empty list is a nullary constructor
/// (`data B = Off | On`), and a field's `name` says whether the constructor is
/// a RECORD or POSITIONAL. The two may mix across a declaration's constructors
/// (`data R = R { num :: Int } | S`), which is why this is per-constructor.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Constructor {
    /// Constructor name.
    pub name: String,
    /// Fields in declaration order: `(field name, type, strictness)`.
    pub fields: Vec<(Option<String>, TypeExpr, bool)>,
    /// Whether the constructor was written with `{ … }` (a record). A record
    /// constructor's fields all have names; a positional one's do not.
    pub is_record: bool,
}

/// A definition — top-level, `where`-block, or `let`-block.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Decl {
    /// `name p1 p2 = body` — one definition form. `sig` is an optional `::`
    /// type annotation (inference-only hint/constraint). Named so it reads as
    /// «evaluable definition» in contrast to the `is_decl()` declarations.
    /// Top-level, `where`-block, and `let`-block bindings are all this one form.
    ///
    /// There is NO parameter list here. Haskell 2010 §4.4.3.1: `f x = e` is
    /// SHORTENING for `f = \x -> e`, so a definition binds a NAME to an
    /// EXPRESSION and the only carrier of parameters is the body's leading
    /// [`Expr::Lambda`] nest (one argument each, curried). A constant is the
    /// arity-0 case — its body builds no λ. [`Decl::arity`] is that one arity.
    Eval {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// Definition name.
        name: String,
        /// Right-hand side — the definition's whole value, parameters included
        /// as its leading λ-nest.
        body: Expr,
        /// Optional where-block definitions.
        where_decls: Vec<Decl>,
        /// Optional `:: TypeExpr` signature annotation.
        sig: Option<TypeExpr>,
        /// Bang binding (`let !x = e`): force the right-hand side to WHNF at
        /// the binding point (GHC-style extension; no deep strictness).
        #[cfg_attr(feature = "serde", serde(default))]
        bang: bool,
        /// True when the source WROTE a parameter list (`f x = e`, or
        /// `f x y = e` before currying).
        ///
        /// This is the Report's `funlhs` versus `pat` distinction, and Haskell
        /// 2010 §4.4.3.1 says it matters even though the two spellings denote
        /// the same value: §4.5.5's monomorphism restriction applies to a
        /// SIMPLE PATTERN BINDING — one with no parameter list — and not to a
        /// function binding. GHC 9.10.3, measured on a COMPILED module (GHCi's
        /// `ExtendedDefaultRules` default the display and hide the difference):
        ///
        /// ```haskell
        /// double = \x -> x * 2.0   -- pat    → Fractional a => a -> a MONOMORPHIC
        /// double x = x * 2.0       -- funlhs → Fractional a => a -> a GENERALISED
        /// add    = \a -> \b -> a + b   -- pat    → monomorphic
        /// add    = \a b -> a + b       -- (same)
        /// add a b = a + b              -- funlhs → (Num a) => a -> a -> a
        /// ```
        ///
        /// Using the pattern-bound `double` at two incompatible types is a TYPE
        /// ERROR; using the function-bound one at the same two types is legal.
        /// Both facts are load-bearing, so the classification is recorded.
        ///
        /// It is NOT a second carrier of arity: arity stays [`Decl::arity`], the
        /// body's λ-nest depth. This is a fact about the SOURCE SPELLING, which
        /// the Report makes semantically relevant.
        #[cfg_attr(feature = "serde", serde(default))]
        wrote_params: bool,
        /// Span of the whole definition.
        span: Span,
    },
    /// `name p1 p2 | g = e | …` — a Haskell 2010 function equation, in the
    /// intermediate form the parser records for the whole equation surface
    /// (argument patterns, guards, per-equation `where`). Consecutive
    /// equations of one name form a group; [`crate::desugar`] rewrites the
    /// group into a single [`Decl::Eval`] whose body is a `case`-shaped
    /// [`Expr::Match`]. This variant never reaches inference or lowering.
    Equations {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// The LEFT-HAND SIDE. Empty for a pattern binding
        /// (`(q, r) = quotRem n d`), which binds its names through
        /// `equations[0].patterns` instead of naming one function.
        ///
        /// A pattern binding is not a special case of a function: it is the
        /// GENERAL one. `x = e` binds the variable pattern `x`, `f p = e` is a
        /// function whose argument is `p`, and `(q, r) = e` binds the pattern
        /// `(q, r)` — Haskell 2010 §4.4.3 gives all three the one Translation.
        /// `crate::desugar` rewrites it before anything else reads the
        /// declaration, so no consumer below the desugarer needs the distinction.
        name: String,
        /// The equations of this name, in source order (at least one).
        equations: Vec<Equation>,
        /// Optional `:: TypeExpr` signature annotation written inline
        /// (`f x :: Double -> Double = …`). A standalone signature
        /// ([`Decl::Signature`]) is attached to its group by
        /// [`crate::desugar`].
        sig: Option<TypeExpr>,
        /// Span of the whole equation.
        span: Span,
    },
    /// `(q, r) = e;` — a PATTERN BINDING (Haskell 2010 §4.4.3, `pat = rhs`).
    ///
    /// The binder is a pattern rather than a name, so it may be a constructor,
    /// a tuple, a literal or a variable — `x = e` is this variant with
    /// `Pattern::Var`. A GROUP of pattern bindings is one declaration
    /// (`(a, b) = e; c = f a` shares a group), so the equations are carried as
    /// written.
    ///
    /// [`crate::desugar`] rewrites it: the right-hand side is bound ONCE to a
    /// fresh name, and each variable the pattern binds is projected out with a
    /// `case` over that name. Nothing below the desugarer sees this variant.
    PatternBinding {
        /// The module that declared this.
        module: ModuleId,
        /// The patterns, one per binding in the group.
        bindings: Vec<(Pattern, Expr)>,
        /// Span of the whole group.
        span: Span,
    },
    /// `f :: T;` — a standalone Haskell 2010 type signature. It carries no body
    /// of its own; [`crate::desugar`] attaches it to the binding(s) of the same
    /// name that follow it. Never reaches inference or lowering.
    Signature {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// The signed name.
        name: String,
        /// The declared type.
        sig: TypeExpr,
        /// Span of the declaration.
        span: Span,
    },
    /// `data Name tv1 tv2 = Ctor { f1 :: T1, f2 :: T2 }` — product type.
    Data {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// Type name.
        name: String,
        /// Type parameters (e.g. `a` in `data Box a`).
        tyvars: Vec<String>,
        /// Constructors in declaration order — ONE entry for a product, several
        /// for a sum. Each carries its own field list, so a record constructor
        /// and a positional one may share a declaration (Haskell 2010 §4.1.2).
        ctors: Vec<Constructor>,
        /// The classes named in a `deriving` clause, in source order.
        ///
        /// EMPTY BY DEFAULT, and that is the standard's point: Haskell 2010
        /// §4.3.3 gives a declared type an instance of a derivable class ONLY
        /// when the declaration says `deriving`. Measured on GHC 9.10.3:
        /// `data P = P Double` with `P 1.0 == P 2.0` is `No instance for
        /// (Eq P)`; `data P = P Double deriving Eq` accepts it. `rill` used to
        /// give every comparable type a structural `Eq`/`Ord` unconditionally,
        /// which made the first program compile where GHC rejects it.
        deriving: Vec<String>,
        /// Span.
        span: Span,
    },
    /// `data Name tv1 tv2;` — an ABSTRACT (opaque) type: nameable in
    /// signatures and usable as a value type, but with no constructors and no
    /// fields, so no program text can build, project, or pattern-match one. The
    /// compiler (not the surface language) produces values of these types.
    Abstract {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// Type name.
        name: String,
        /// Type parameters (e.g. `a` in `data STRef s a`).
        tyvars: Vec<String>,
        /// Span.
        span: Span,
    },
    /// `type Name = T` — synonym (pure substitution).
    ///
    /// Haskell 2010 §4.1.2 allows any `type` on the right-hand side, so the
    /// target is a full type EXPRESSION: `type Rational = Ratio Integer` is a
    /// constructor application, exactly like a signature's body.
    TypeAlias {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// Alias name.
        name: String,
        /// Target type expression (`Ratio Integer`, `Double`, `Tuple2 Int Int`).
        target: TypeExpr,
        /// Span.
        span: Span,
    },
    /// `newtype Name tv… = Ctor T` — distinct wrapper (Haskell 2010 §4.2.3).
    ///
    /// A newtype declares ONE constructor with EXACTLY ONE field (GHC-23517
    /// rejects a two-field constructor), and the declaration may bind type
    /// parameters (`newtype Box a = Box a`). The payload is a full type
    /// expression, so `Fn (Double -> Double)` and `P a b = MkP (Tuple2 a b)` are
    /// spellable.
    Newtype {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// Wrapper name.
        name: String,
        /// Type parameters (e.g. `a` in `newtype Box a`).
        tyvars: Vec<String>,
        /// Constructor name (`Box` in `newtype Box a = Box a`).
        ctor: String,
        /// The constructor's single field type.
        target: TypeExpr,
        /// The field's name for a record declaration
        /// (`newtype Age = Age { unAge :: Int }`), `None` for a positional one.
        field: Option<String>,
        /// The classes named in a `deriving` clause, in source order.
        ///
        /// Haskell 2010 §4.3.3 gives a newtype a derived instance only when the
        /// declaration asks, exactly as it does for `data`.
        deriving: Vec<String>,
        /// Span.
        span: Span,
    },
    /// `typeclass C a where { m: sig; }` — method dictionary.
    ///
    /// The Haskell 2010 superclass form `typeclass (C1 a, C2 a) => D a where
    /// { … }` declares the same dictionary plus a superclass context: every
    /// `D a` dictionary CONTAINS a `C1 a` and a `C2 a` dictionary (System FC:
    /// a superclass constraint is a field of the subclass dictionary). The
    /// context is empty for the plain form.
    Class {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// Class name.
        name: String,
        /// Type variable (e.g. `a`).
        var: String,
        /// Superclass context: `(class, its type variable)` pairs from the
        /// `(C1 a, C2 a) =>` prefix, in declaration order. Empty for a class
        /// with no superclasses.
        supers: Vec<(String, String)>,
        /// Methods: (method name, signature type expression).
        methods: Vec<(String, TypeExpr)>,
        /// Default method bodies: (method name, body expr).
        ///
        /// `second k = …` — a default the class provides for instances that omit
        /// the method (precedence: instance body > default > error).
        ///
        /// The body IS the λ-nest (`second = \k -> …`, Haskell 2010 §4.4.3.1),
        /// so no separate parameter list accompanies it: a lambda binds ONE
        /// parameter, and a multi-parameter method is a nest of them. Carrying a
        /// `Vec<Param>` beside the body let the n-ary form be WRITTEN here, which
        /// is the shape the rest of the compiler no longer has.
        defaults: Vec<(String, Expr)>,
        /// Span.
        span: Span,
    },
    /// `instance C T where { m p1 p2 = body; }` — concrete instance. A method
    /// body binds zero or more parameters (`show f = f`, `fmap g xs = ...`),
    /// β-substituted at each call site at compile time.
    Instance {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// Class name.
        class: String,
        /// The instance head as parsed: a bare type (`List`, `Int`) or an
        /// applied one (`(Kleisli m)`, `(Tuple2 Int Int)`).
        head: TypeExpr,
        /// Instance registry key, derived from `head`. A head that binds type
        /// variables is a PARTIAL instance and keys by its constructor
        /// (`Kleisli m` → `Kleisli`); a head whose arguments are all concrete
        /// types is keyed by the FULL applied type (`Tuple2 Int Int` → `Tuple2 Int
        /// Int`) so `Ix Int` and `Ix (Tuple2 Int Int)` do not collide.
        ty: TypeName,
        /// Optional constraint list: (class, type variable) before `=>`,
        /// e.g. `Monad m` in `instance Monad m => Arrow (Kleisli m)`.
        constraints: Vec<(String, String)>,
        /// Bound type variables of a partial head, in order (`Kleisli m` →
        /// `["m"]`); empty for a bare or fully concrete head.
        head_args: Vec<String>,
        /// Method EQUATIONS: (method name, the equations written for it).
        ///
        /// Haskell 2010 §4.3.2 gives an `idecl` the same `(funlhs | var) rhs`
        /// shape §4.4.3 gives a top-level binding, and §4.4.3's Translation is
        /// explicit: a function with several clauses IS
        ///
        /// ```text
        ///   x = \x1 … xk -> case (x1, …, xk) of (p11, …, p1k) match1
        ///                                     …
        ///                                     (pn1, …, pnk) matchn
        /// ```
        ///
        /// so the equations are a LIST, exactly as [`Decl::Equations`] holds a
        /// top-level definition's. Keeping them means the same `desugar` chain
        /// renders both, and it is what makes a table expressible:
        /// `instance Show Bool where { show True = "True"; show False = "False" }`.
        ///
        /// MEASURED before this: the parser collected every equation and
        /// registration folded them into a `HashMap` keyed by name, so the
        /// SECOND clause overwrote the first — `show True` answered `"False"`.
        method_equations: Vec<(String, Vec<Equation>)>,
        /// The REGISTERED shape: one body per method, its parameters as the
        /// leading λ-nest (Haskell 2010 §4.4.3.1).
        ///
        /// `desugar` produces this FROM [`Self::method_equations`] — the two are
        /// the same fact before and after the clause merge, so this field is
        /// `desugar`'s output and never a second source of truth: the parser
        /// leaves it empty and every reader past `desugar` uses it.
        method_bodies: Vec<(String, Expr)>,
        /// Span.
        span: Span,
    },
    /// `foreign name : TypeExpr;` — a declaration whose IMPLEMENTATION the
    /// compiler does not write in the language: either a host factory
    /// (`ForeignRegistry`) or a Rust kernel the interpreter runs.
    ///
    /// THE TWO ARE ONE DECLARATION SHAPE. Both bind a NAME and a SIGNATURE and
    /// neither carries an `Expr`, so the name table, the kind check, `body_of`'s
    /// exemption and `is_operand_list_head` treat them identically — measured:
    /// those four sites already matched `Foreign { .. } | Builtin { .. }` in ONE
    /// arm. The difference is WHERE THE CODE LIVES, which is what
    /// [`ForeignBody`] states.
    ///
    /// This is what makes the SIGNATURE authoritative. `length`'s type used to
    /// live in `infer_collection_call` (460 lines of `match name`) and
    /// `__show_int`'s in `infer_kernel` — two hand-written tables beside
    /// `ValueBuiltinOp::arity()`, three descriptions of one fact. A declared
    /// signature is the ONE place the type is written, so a call is checked by
    /// the same rule every user definition uses.
    Foreign {
        /// The module that declared this.
        ///
        /// Identity is `(module, name)` (Haskell 2010 §5.5.2): two
        /// modules declaring one name are two entities, and `PartialEq`
        /// below is STRUCTURAL — no resolution decision may consult it.
        module: ModuleId,
        /// The name the language spells, e.g. `length`, `sine` or `__negate_int`.
        name: String,
        /// The DECLARED type. This is the authority: `length : List a -> Int`
        /// rejects a `Double` operand because `Double` does not unify with
        /// `List a`, not because a table said so.
        sig: TypeExpr,
        /// WHERE the implementation lives — the ONLY thing that distinguishes a
        /// host boundary from a language primitive.
        body: ForeignBody,
        /// Span.
        span: Span,
    },
}

/// WHERE a [`Decl::Foreign`]'s implementation lives.
///
/// A declaration says WHAT a name is (`module`, `name`, `sig`); this says where
/// the code for it is. There is ONE place, and it is not AST: a SYMBOL in the
/// unified builtin/foreign registry (`crate::backend::registry` for compiler
/// builtins, the host's `ForeignRegistry` for embedding entries).
///
/// The symbol is stated in the declaration (`foreign "symbol" name : …`,
/// Haskell 2010 §8.4/§8.5.1) or defaults to the local name when omitted.
/// Compiler-owned primitives (`__add_int`, `map`, `runST`, …) are `Decl::Foreign`
/// assembled in Rust with the same shape and their own symbol; the registry
/// decides which implementation the symbol names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForeignBody {
    /// A symbol in the unified builtin/foreign registry.
    ///
    /// Haskell 2010 §8.4 and §8.5.1 make the external entity string optional;
    /// when omitted it defaults to the local variable's name. Both forms are
    /// recorded here as the resolved symbol, so lowering never guesses.
    Host {
        /// The symbol looked up in the unified registry.
        symbol: String,
    },
}

impl ForeignBody {
    /// The symbol this declaration names in the unified builtin/foreign
    /// registry.
    pub fn symbol(&self) -> &str {
        match self {
            ForeignBody::Host { symbol } => symbol.as_str(),
        }
    }
}

impl Decl {
    /// Returns the identifier name of this definition.
    /// The module that declared this.
    ///
    /// Haskell 2010 §5.5.2 identifies an entity by its origin, so a name is
    /// meaningful only together with the module that declared it. This is NOT a
    /// comparison key: [`Self`]'s `PartialEq` is structural.
    /// Record the module that OWNS this declaration.
    ///
    /// The parser cannot know it: the whole-program path parses a source file
    /// before the type environment exists, so every declaration is stamped with
    /// a placeholder. The registration path DOES know the id (it just allocated
    /// it), and stamping it here is what makes `<module>.<name>` a usable
    /// identity instead of a constant.
    ///
    /// Deliberately not part of `PartialEq`: the id is provenance, not
    /// structure, so two textually identical declarations in different modules
    /// still compare equal.
    pub fn set_module(&mut self, id: ModuleId) {
        match self {
            Decl::Eval { module, .. }
            | Decl::Equations { module, .. }
            | Decl::PatternBinding { module, .. }
            | Decl::Signature { module, .. }
            | Decl::Data { module, .. }
            | Decl::Abstract { module, .. }
            | Decl::TypeAlias { module, .. }
            | Decl::Newtype { module, .. }
            | Decl::Class { module, .. }
            | Decl::Instance { module, .. }
            | Decl::Foreign { module, .. } => *module = id,
        }
    }

    /// Stamp `id` on this declaration AND on every reference it contains.
    ///
    /// A freshly parsed compilation unit is EXACTLY ONE module (Haskell 2010
    /// §5.1), so every reference its text holds was written by that module —
    /// there is nothing to infer and nothing to leave for a later pass. Stamping
    /// the whole tree once, at registration, is what makes `Expr::Ref`'s owner a
    /// fact rather than a value some consumer must remember to fill in.
    ///
    /// Bound occurrences get the same treatment: the owner is provenance ("whose
    /// text is this?"), not a resolution hint, and a λ-parameter is as much this
    /// module's text as the body around it.
    pub fn adopt(&mut self, id: ModuleId) {
        self.set_module(id);
        match self {
            Decl::Eval {
                body, where_decls, ..
            } => {
                body.adopt(id);
                for d in where_decls.iter_mut() {
                    d.adopt(id);
                }
            }
            Decl::Equations { equations, .. } => {
                for eq in equations.iter_mut() {
                    eq.adopt(id);
                }
            }
            Decl::Class { defaults, .. } => {
                for (_, body) in defaults.iter_mut() {
                    body.adopt(id);
                }
            }
            Decl::Instance {
                method_equations,
                method_bodies,
                ..
            } => {
                for (_, eqs) in method_equations.iter_mut() {
                    for eq in eqs.iter_mut() {
                        eq.adopt(id);
                    }
                }
                for (_, body) in method_bodies.iter_mut() {
                    body.adopt(id);
                }
            }
            Decl::PatternBinding { bindings, .. } => {
                for (_, e) in bindings.iter_mut() {
                    e.adopt(id);
                }
            }
            Decl::Signature { .. }
            | Decl::Data { .. }
            | Decl::Abstract { .. }
            | Decl::TypeAlias { .. }
            | Decl::Newtype { .. }
            | Decl::Foreign { .. } => {}
        }
    }

    pub fn module(&self) -> ModuleId {
        match self {
            Decl::Eval { module, .. }
            | Decl::Equations { module, .. }
            | Decl::PatternBinding { module, .. }
            | Decl::Signature { module, .. }
            | Decl::Data { module, .. }
            | Decl::Abstract { module, .. }
            | Decl::TypeAlias { module, .. }
            | Decl::Newtype { module, .. }
            | Decl::Class { module, .. }
            | Decl::Instance { module, .. }
            | Decl::Foreign { module, .. } => *module,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Decl::Eval { name, .. } => name,
            Decl::Equations { name, .. } => name,
            // A PATTERN BINDING names nothing, so it answers the empty string.
            // The desugarer runs before every consumer of `name`, so a caller
            // that sees this is asking a question the variant does not have.
            Decl::PatternBinding { .. } => "",
            Decl::Signature { name, .. } => name,
            Decl::Data { name, .. } => name,
            Decl::Abstract { name, .. } => name,
            Decl::TypeAlias { name, .. } => name,
            Decl::Newtype { name, .. } => name,
            Decl::Class { name, .. } => name,
            Decl::Instance { class, .. } => class,
            Decl::Foreign { name, .. } => name,
        }
    }

    /// Returns the body expression of this definition.
    ///
    /// Declaration variants (`is_decl()`) carry no expression body — callers
    /// must skip them via [`Decl::is_decl`] before calling this.
    pub fn body(&self) -> &Expr {
        match self {
            Decl::Eval { body, .. } => body,
            _ => unreachable!("declaration variant has no body"),
        }
    }

    /// The definition's ARITY: how many arguments its body's leading λ-nest
    /// binds (0 for a constant).
    ///
    /// This is the ONE arity of a definition. Haskell 2010 §4.4.3.1 makes
    /// `f x = e` a shortening for `f = \x -> e`, so a definition binds a name
    /// to an EXPRESSION and the only carrier of parameters is the λ — there is
    /// no separate parameter list to keep in step with it. A caller that needs
    /// the parameters themselves reads the λ-nest
    /// ([`crate::types::ty::peel_lambda_nest`]).
    pub fn arity(&self) -> usize {
        match self {
            Decl::Eval { body, .. } => crate::types::infer::leading_lambda_count(body),
            _ => 0,
        }
    }

    /// Whether the source WROTE a parameter list (`f x = e`).
    ///
    /// Haskell 2010 §4.4.3.1 makes `f x = e` and `f = \x -> e` the same VALUE,
    /// but §4.5.5's monomorphism restriction distinguishes them: it applies to
    /// a SIMPLE PATTERN BINDING — one with no parameter list. So
    /// `double = \x -> x * 2.0` stays monomorphic (one shared type variable for
    /// every use) while `double x = x * 2.0` generalises to
    /// `Fractional a => a -> a`. GHC 9.10.3, compiled module: the pattern form
    /// used at two incompatible types is an error, the function form is not.
    ///
    /// A declaration and a desugared internal binding are both `false`: neither
    /// is a user-written pattern binding.
    pub fn wrote_params(&self) -> bool {
        match self {
            Decl::Eval { wrote_params, .. } => *wrote_params,
            _ => false,
        }
    }

    /// Whether this is a bang binding (`let !x = e`): the right-hand side is
    /// forced to WHNF at the binding point.
    pub fn is_bang(&self) -> bool {
        matches!(self, Decl::Eval { bang: true, .. })
    }

    /// Returns the where-block definitions of this definition.
    pub fn where_decls(&self) -> &[Decl] {
        match self {
            Decl::Eval { where_decls, .. } => where_decls,
            _ => &[],
        }
    }

    /// Returns the optional `::` signature of this definition (`None` for a
    /// declaration variant or an unannotated binding).
    pub fn sig(&self) -> Option<&TypeExpr> {
        match self {
            Decl::Eval { sig, .. } => sig.as_ref(),
            Decl::Equations { sig, .. } => sig.as_ref(),
            Decl::Signature { sig, .. } => Some(sig),
            // A DECLARATION WHOSE BODY THE COMPILER SUPPLIES states its type in
            // `sig` — the authority, whether the body is a host factory or a
            // Rust kernel: `length : List a -> Int` types a call instead of a
            // hand-written table beside it.
            Decl::Foreign { sig, .. } => Some(sig),
            _ => None,
        }
    }

    /// Whether this declaration carries NO inferable body.
    ///
    /// A `data`/`type`/`newtype`/`typeclass`/`instance`/`foreign` declaration is
    /// METADATA: inference and lowering skip it. The parser's intermediate forms
    /// ([`Decl::Equations`], [`Decl::Signature`]) are the same — they carry no
    /// [`Decl::Eval`] body, and [`crate::desugar`] removes them before inference,
    /// so a leak past that pass is skipped rather than misread as an empty
    /// binding.
    ///
    /// The name states what CALLERS need: not "is this a declaration" (every
    /// variant is one) but "does this declare metadata instead of a value".
    pub fn is_type_declaration(&self) -> bool {
        matches!(
            self,
            Decl::Data { .. }
                | Decl::Abstract { .. }
                | Decl::TypeAlias { .. }
                | Decl::Newtype { .. }
                | Decl::Class { .. }
                | Decl::Instance { .. }
                | Decl::Foreign { .. }
                | Decl::Equations { .. }
                | Decl::Signature { .. }
        )
    }
}

/// A whole program: a list of mutually-recursive definitions.
/// Exactly one must be named `main`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Module {
    /// The MODULE HEADER's name, when the source wrote one
    /// (`module Main where …`, Haskell 2010 §5.1).
    ///
    /// `None` means "no header", which GHC 9.10.3 treats as `Main` (measured: a
    /// headerless file compiles as `Main` and its `main` gets the `IO t`
    /// contract). The name matters because that contract belongs to the MODULE
    /// `Main`, not to the identifier `main`: `module Test where main = 0.0` is
    /// legal (`main :: Double`) while the same line under `Main` is
    /// `No instance for 'Fractional (IO t0)'`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub module: Option<String>,
    /// The header's EXPORT LIST, when the source wrote one
    /// (`module M (x, y) where …`, Haskell 2010 §5.1).
    ///
    /// `None` = no list written, which §5.2 defines as "export every
    /// declaration this module holds"; `Some(vec![])` (`module M () where`) is
    /// a real, different value: export nothing.
    ///
    /// It is a REQUIREMENT set, and it belongs to the MODULE — this is the
    /// module, so the field is here rather than on the compiled program. `Main`
    /// is the module whose list is `["main"]`, which is where the
    /// `main :: IO t` contract lives; a library module has no `main` and needs
    /// none (measured: GHC 9.10.3 compiles `module Test where main = 0.0`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub exports: Option<Vec<String>>,
    /// The MEMBERS each written export entry attaches to its name — §5.2 form 2.
    ///
    /// `exports` stores one flat string per entry, so `Foldable(length, sum)` is
    /// `"Foldable"` there and the method list would be LOST. It is not a
    /// formatting detail: the list IS the surface — `Foldable(..)` hands out
    /// every method, `Foldable(length)` hands out one, and a bare `Foldable`
    /// hands out none. GHC's `Prelude` uses the middle form, so without this
    /// field a surface like its own cannot be written at all.
    ///
    /// Empty for a module whose header has no list, or whose entries name bare
    /// names.
    #[cfg_attr(feature = "serde", serde(default))]
    pub export_members: Vec<crate::ast::ImportItem>,
    /// The module's IMPORT DECLARATIONS, in source order (Haskell 2010 §5.1's
    /// `impdecls`, which precede `topdecls`).
    ///
    /// A SEPARATE field, not a `Decl` variant: §5.3 makes an import a
    /// module-header form, and no expression, pattern or type can contain one —
    /// while every `Decl` can appear in a `let`/`where` block. Keeping them apart
    /// means no walk over declarations has to skip them.
    #[cfg_attr(feature = "serde", serde(default))]
    pub imports: Vec<ImportDecl>,
    /// Top-level definitions.
    pub decls: Vec<Decl>,
    /// Evaluation mode selected by a leading `{-# MODE ... #-}` pragma.
    #[cfg_attr(feature = "serde", serde(default))]
    pub mode: Mode,
    /// Whether `mode` came from an explicit `{-# MODE ... #-}` pragma (as
    /// opposed to the default). When true, the pragma wins over any
    /// API-supplied mode; when false, an API-supplied mode is the default.
    #[cfg_attr(feature = "serde", serde(default))]
    pub mode_explicit: bool,
}

/// One `import` declaration, Haskell 2010 §5.3.
///
///     impdecl -> import [qualified] modid [as modid] [impspec]
///
/// The report splits the effect into THREE independent questions, and this type
/// keeps them separate because they are separate rules:
///
///   * WHICH module (§5.3): `module`.
///   * WHICH ENTITIES (§5.3.1): `spec` — everything, an explicit list, or a
///     `hiding` list. §5.3.4's table is exactly the product of this and
///     `qualified`, so both are needed to answer "what is in scope".
///   * UNDER WHICH NAMES (§5.3.2/§5.3.3): `qualified` and `alias`. An
///     unqualified import brings in BOTH `x` and `M.x`; a qualified one brings
///     in only `M.x`; `as A` changes the qualifier to `A`.
///
/// Instances are NOT selectable (§5.4): an import brings every instance the
/// imported module has in scope, and `import M ()` imports nothing but
/// instances. That is why no field here mentions them.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ImportDecl {
    /// The module named by the declaration.
    pub module: String,
    /// `import qualified M` — only the qualified names are in scope.
    pub qualified: bool,
    /// `import M as A` — the qualifier to use instead of the module's name.
    pub alias: Option<String>,
    /// `(x, T(..))` / `hiding (x)` / absent. `None` is §5.3.1's "everything the
    /// module exports"; `Some(spec)` restricts it either way.
    pub spec: Option<ImportSpec>,
    /// Span.
    pub span: Span,
}

/// `impspec` — the parenthesised part of an import declaration.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ImportSpec {
    /// `hiding (…)` when true, an explicit list when false.
    pub hiding: bool,
    /// The listed names, exactly as written (`T(..)` is recorded as `T` with
    /// `all_members` set, because the list selects the NAME and its members
    /// travel with it — §5.2's rule, applied to imports by §5.3.1).
    pub items: Vec<ImportItem>,
}

/// One entry of an `impspec`: `x`, `T`, `T(..)`, or `T(C1, C2)`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ImportItem {
    /// The entity's name.
    pub name: String,
    /// `(..)` — every constructor/method/field in scope.
    pub all_members: bool,
    /// An explicit member list (`T(C1, C2)`); empty with `all_members == false`
    /// means the bare name.
    pub members: Vec<String>,
}

impl Module {
    /// Declare that every reference in this module's text was written by module
    /// `id`.
    ///
    /// This is the ONE place the fact is recorded. A compilation unit is exactly
    /// one module (Haskell 2010 §5.1) — the parser knows that before it reads a
    /// single declaration — so ownership is not something to be inferred later
    /// from a placeholder or from a span.
    pub fn adopt(&mut self, id: ModuleId) {
        for d in self.decls.iter_mut() {
            d.adopt(id);
        }
    }

    /// The top-level declaration `name` denotes, if this module declares one.
    ///
    /// ONE lookup for every caller. It used to be `main_decl()`, which named
    /// ONE spelling — and named it as if that spelling meant something:
    ///
    /// * §5.1 binds the entry contract to the MODULE `Main`, not to the
    ///   identifier `main`. MEASURED on GHC 9.10.3: `module Test where main =
    ///   1.0` compiles (`main :: Double` there), while `module Main where main =
    ///   1.0` is `No instance for Fractional (IO t0)`. A method answerable from
    ///   any module therefore named the wrong entity;
    /// * its callers never wanted an entry point. They wanted the declaration
    ///   they already knew by name: `.body()`, `.clone()`, `.unwrap()` — and
    ///   one of them read `main` in a module that has no such name at all.
    ///
    /// The entry contract lives where the MODULE is visible:
    /// `ProgramRunner::new` (the runnable-program surface) and `infer`'s
    /// `Main.main` expectation. This method answers a NAME question only.
    pub fn decl_named(&self, name: &str) -> Option<&Decl> {
        self.decls.iter().find(|d| d.name() == name)
    }
}

#[cfg(test)]
mod type_expr_tests {
    use super::*;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn the_fractional_payload_stays_boxed() {
        // `Expr` and `Pattern` must keep the sizes they had BEFORE the exact
        // fraction arrived. A bare `BigRational` is 64 bytes, which makes them
        // 104 and 88 — and that alone re-arms the SIGABRT this task hit:
        // `tests/ix.rs::two_dimensional_assocs_pairs_each_cell_with_its_row_major_element`
        // overflows the 2 MiB test-thread stack inside
        // `lower_value_expected`'s recursion (SIGSEGV, 9 nested frames).
        // Unboxing the payload is therefore not a local change.
        //
        // 64-bit only: the absolute byte counts are the ones measured on the
        // x86-64 CI target. The POINT is that the payload costs one pointer,
        // and `a_bare_bigrational_would_not_fit` below states that portably.
        //
        // A CEILING, not a snapshot. These were previously `assert_eq!(.., 72)`
        // and `assert_eq!(.., 48)` — equality with the size of the day — which
        // made every later field an apparent regression and invited workarounds
        // (`Box`ing a node purely to satisfy the number). What the note above
        // actually establishes is a BOUND: inlining a 64-byte `BigRational`
        // gave 104/88 and overflowed the 2 MiB test-thread stack inside
        // `lower_value_expected`. MEASURED: `Pattern` at 56 bytes passes that
        // very test (`ix::two_dimensional_assocs_pairs_each_cell_with_its_row_major_element`)
        // on a 2 MiB stack, so 48 was never the threshold.
        // 80 since `Expr::Ctor` gained its `owner: ModuleId` (a constructor
        // name is an entity and resolves where its text was written, §5.5.2).
        // The ceiling is raised WITH A MEASUREMENT of what it guards: the very
        // test named above, run at successive `RUST_MIN_STACK` values, passes at
        // 464 KiB and crashes at 448 KiB — while the suite runs it on a 2 MiB
        // stack, a 4.3x margin. The payload is still ONE pointer, which is what
        // `a_bare_bigrational_would_not_fit` below states portably.
        assert!(
            std::mem::size_of::<Expr>() <= 80,
            "a larger `Expr` re-arms the stack overflow in `lower_value_expected`: got {}",
            std::mem::size_of::<Expr>()
        );
        assert!(
            std::mem::size_of::<Pattern>() <= 72,
            "`Pattern` must stay within the same ceiling as `Expr`: got {}",
            std::mem::size_of::<Pattern>()
        );
    }

    #[test]
    fn a_bare_bigrational_would_not_fit() {
        // A COARSE portable sanity check, not a discriminator: on x86-64 an
        // unboxed `Expr` would be 104 bytes against a 64-byte `BigRational`, so
        // `104 < 128` still HOLDS and this assertion does NOT fail when the
        // payload is unboxed. The REAL guard is the exact-byte test above,
        // `the_fractional_payload_stays_boxed` (72 / 48), which is
        // `#[cfg(target_pointer_width = "64")]` because those counts are
        // x86-64 measurements. What is left here only catches gross growth —
        // a payload of two or more inline ratios — at any pointer width.
        assert!(
            std::mem::size_of::<Expr>() < std::mem::size_of::<BigRational>() * 2,
            "two inline ratios is gross growth; got {} for `Expr`",
            std::mem::size_of::<Expr>()
        );
        assert!(
            std::mem::size_of::<Pattern>() <= std::mem::size_of::<Expr>(),
            "`Pattern` must not outgrow `Expr`"
        );
    }

    #[test]
    fn type_expr_variants_construct() {
        let t = TypeExpr::TFunc(
            vec![TypeExpr::TName("a".into())],
            Box::new(TypeExpr::TApp(
                crate::types::ty::LIST_TY.into(),
                vec![TypeExpr::TName("a".into())],
            )),
        );
        assert!(matches!(t, TypeExpr::TFunc(..)));
    }

    #[test]
    fn constrained_type_delegates_arity_to_body() {
        // A class context constrains the body type; the arity queries must
        // answer for the BODY, not for the constraint list.
        let body = TypeExpr::TFunc(
            vec![
                TypeExpr::TApp(
                    "Tuple2".into(),
                    vec![TypeExpr::TName("i".into()), TypeExpr::TName("i".into())],
                ),
                TypeExpr::TApp(
                    crate::types::ty::LIST_TY.into(),
                    vec![TypeExpr::TName("e".into())],
                ),
            ],
            Box::new(TypeExpr::TApp(
                "Array".into(),
                vec![TypeExpr::TName("i".into()), TypeExpr::TName("e".into())],
            )),
        );
        let t = TypeExpr::TConstrained(vec![("Ix".into(), "i".into())], Box::new(body));
        assert_eq!(t.arg_count(), 2);
        assert_eq!(t.arg_types().len(), 2);
        assert_eq!(t.sig_arg_count(), 2);
    }

    #[test]
    fn constrained_bare_signature_delegates_selector_arity() {
        // A bare (non-function) body: a constrained `f : Ix i => a` still takes
        // the single class-method selector argument.
        let t = TypeExpr::TConstrained(
            vec![("Ix".into(), "i".into())],
            Box::new(TypeExpr::TName("a".into())),
        );
        assert_eq!(t.arg_count(), 0);
        assert!(t.arg_types().is_empty());
        assert_eq!(t.sig_arg_count(), 1);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn data_strictness_ast_serde_roundtrips() {
        let d = Decl::Data {
            name: "P".into(),
            tyvars: vec![],
            ctors: vec![Constructor {
                name: "P".into(),
                fields: vec![
                    (
                        Some("x".to_string()),
                        TypeExpr::TName("Double".into()),
                        true,
                    ),
                    (
                        Some("y".to_string()),
                        TypeExpr::TName("Double".into()),
                        false,
                    ),
                ],
                is_record: true,
            }],
            span: Span::new(0, 10),
        };
        let s = Decl::Data {
            name: "T".into(),
            tyvars: vec![],
            ctors: vec![Constructor {
                name: "C".into(),
                fields: vec![(None, TypeExpr::TName("Int".into()), true)],
                is_record: false,
            }],
            span: Span::new(0, 10),
        };
        for decl in [d, s] {
            let json = serde_json::to_string(&decl).unwrap();
            assert_eq!(serde_json::from_str::<Decl>(&json).unwrap(), decl);
        }
    }
}
