//! The `Compiler` module: the language's own vocabulary, as DATA.
//!
//! `Tuple2`, `Maybe`, `List`, `Either`, the arity-only containers (`Set`, `Map`,
//! `Array`, `FixedBuffer`) and the hidden representation primitives (the
//! `State#`-taking leaves, storage operations and buffer operations) are not
//! declared by any source file — they ARE the compiler. This is where they are
//! stated, and [`Compiler::new`] returns them already assembled, so nothing is
//! seeded into an empty module afterwards. Signatures are declaration fields
//! like any other module's: text and Rust-built modules use the same one
//! signature store.
//!
//! Two facts worth knowing:
//!
//! * The declarations are KINDS (`NameKind`), not parsed `Decl`s. Shapes carry
//!   `ValueTy` fields, and there is no `ValueTy` → `TypeExpr` conversion —
//!   nothing ever needed one, because a shape is consumed AS A TYPE, never
//!   re-printed as source.
//! * `List` is the one shape tied to the RUNTIME: its spine is the arena's
//!   `Value::Cons`/`Value::Nil`, so its `ValueTy` must name the `Symbol` the
//!   arena uses. That is why the shapes are built from an `Interner` the caller
//!   supplies rather than from a `const`.

use std::collections::HashMap;

use crate::types::symbol::Interner;
use crate::types::ty::{
    ConstructorField, ConstructorInfo, DataInfo, NameKind, NewtypeInfo, ValueTy, BUILTIN_CTOR_KINDS,
};

/// The four SCALAR types the language supplies.
///
/// `Int`, `Double`, `String` and `()` are the leaves every other type is built
/// from. Their properties describe the type itself — what it denotes, its
/// levity, whether FFI may take it, whether a buffer may hold it — so they live
/// with the declaration rather than in a separate scalar registry.
///
/// `Integer` is deliberately ABSENT: it is `data Integer = IS Int# | …` in the
/// PRIMITIVES text, a declared sum with an `Int#` payload, and registering it
/// here too would give one name two types.
pub fn scalar_kinds(names: &Interner) -> Vec<(String, NameKind)> {
    // A scalar declaration states the VALUE TYPE it denotes and its LEVITY, and
    // nothing about how some consumer classifies it: an FFI role is a property
    // of the TYPE where it is used (`role_of_vty` in `types::ffi`), and a
    // buffer element is `is_buffer_element_ty`. Keeping a third answer here let
    // the two disagree — measured: `Double` became a declared `data` type and
    // the registry still claimed it was not an FFI scalar.
    let scalar = |vty: ValueTy| NameKind::Scalar { vty };
    vec![
        // `Int` and `Double` are NOT scalar leaves any more: they are `data`
        // with one constructor each (`data Int = I# Int#`), declared in
        // PRIMITIVES beside `Integer`. Their UNLIFTED payloads (`Int#`,
        // `Double#`) are the scalars, below. Declaring both gave one name two
        // owners — measured: `Ambiguous occurrence 'Int'` inside the Prelude.
        // `String` is NOT a scalar: Haskell 2010 §6.1.2 makes it the SYNONYM
        // `type String = [Char]`, so the registry spells it as that list. The
        // PRELUDE declares the synonym; there is no `String` declaration here.
        // `()` is NOT here: it is `data Unit = ()`, declared in
        // [`Self::shapes`] and therefore an ordinary SUM — a scalar entry would
        // make it a leaf with no constructors, and `Show ()`/`() == ()` are
        // written as ordinary instances in the Prelude.
        // `Buffer` is deliberately ABSENT: the PRELUDE declares it as a CLASS
        // (`typeclass Buffer a`), and declaring it here too gave one name TWO
        // owners — measured, §5.5.2 reports `Ambiguous occurrence 'Buffer'` at
        // the use, which broke every buffer signature.
        // The UNBOXED primitives. Their LEVITY is the load-bearing fact —
        // GHC 9.10.3: `:kind Int#` is `TYPE IntRep` — so it is stated with the
        // declaration, and every consumer asks the declaration.
        (
            "Int#".to_string(),
            scalar(ValueTy::Prim(names.intern("Int#"))),
        ),
        (
            "Double#".to_string(),
            scalar(ValueTy::Prim(names.intern("Double#"))),
        ),
        (
            "ByteArray#".to_string(),
            scalar(ValueTy::Prim(names.intern("ByteArray#"))),
        ),
        // `Char#` is the char's unlifted payload, exactly like `Int#`.
        // Measured on GHC 9.10.3: `:info Char` is `data Char = C# Char#`, and
        // §6.1.2 makes `Char` an enumeration whose literals are its nullary
        // constructors.
        (
            "Char#".to_string(),
            scalar(ValueTy::Prim(names.intern("Char#"))),
        ),
        // `State s` — THE STATE THREAD ITSELF (GHC: `State# s`, whose kind is
        // `* -> ZeroBitType`). It is a HANDLE, exactly what `data X;` means here: a
        // type a name can denote, with no constructor, so no program can build
        // one — only the runtime holds a token.
        //
        // Built in Rust because `#` is a lexer token (`Tok::Hash`), not an
        // identifier character (measured), so a `#`-bearing name cannot be written in
        // source. That is the same reason `Int#`/`ByteArray#` live here.
        //
        // WHY IT EXISTS. The parameter is what makes a region crossing a TYPE
        // error. Measured on GHC 9.10.3 across three representations of one
        // monad shape: with `s` ABSENT from the body
        // (`newtype StA s a = StA (Int -> (Int, a))`) a value built in an outer
        // region is ACCEPTED; with `s` PRESENT as a field
        // (`newtype StB s a = StB (Token s, a)`) it is REFUSED with
        // `Couldn't match type 's' with 'Int'`. So the rule is not in `runST` —
        // it is in `s` occurring in the representation, and `State#` is where
        // `ST` and `IO` get theirs: `ST s a = ST (State s -> Tuple2 (State s) a)`
        // for a per-region `s`, and `State World` for `IO`.
        // `State# s` — THE STATE THREAD ITSELF, at the BOTTOM of the graph with
        // the other primitive types, exactly as GHC keeps it in
        // `ghc-prim:GHC.Prim` (`:info State#` -> `data State# a`, kind
        // `* -> ZeroBitType`).
        //
        // `#` IS NOT TOUCHED IN THE LEXER. Haskell 2010 §2.2 makes `#` an
        // ordinary symbol character, so a program writes `Int #` and rill's
        // lexer refuses `#` inside a name — which is correct and stays that
        // way. A compiler-owned name is declared HERE instead, as a STRING, the
        // same way `I#`/`D#`/`Int#` already are (`Compiler::shapes` and
        // `scalar_kinds`): the name exists because the compiler declares it, and
        // no source text ever has to spell it.
        ("State#".to_string(), NameKind::Handle { arity: 1 }),
        // The hidden array storage types: GHC's `Array# a` and
        // `MutableArray# s a`. Built in Rust because `#` is not a lexeme; they
        // live in `RLC.prim` beside `Int#`, unimportable from a program, and
        // their kind is unlifted ([`is_unlifted_ctor`]).
        ("Array#".to_string(), NameKind::Handle { arity: 1 }),
        ("MutableArray#".to_string(), NameKind::Handle { arity: 2 }),
    ]
}

/// The `ST` family's INSTANCES, built as AST — no source text.
///
/// `instance Functor (ST s)`, `instance Applicative (ST s)` and
/// `instance Monad (ST s)` are three declarations whose bodies are ordinary
/// lambda-nests over the `ST` constructor. They are assembled here because
/// `RLC.Internal.ST` is a COMPILER-OWNED module: like `RLC.base`, it is built in
/// Rust (`Source::Builtin`), so nothing about it depends on a parser, a lexer or
/// a spelling the language cannot produce.
///
/// Each body is what Haskell 2010 §4.4.3's Translation produces for the
/// equations, carrying its parameters as the leading lambda-nest (§4.4.3.1),
/// which is the registered shape:
///
/// ```text
/// fmap g m    = case m of { ST run -> ST (\s -> case run s of { (st, a) -> (st, g a) }) }
/// pure x      = ST (\s -> (s, x))
/// (>>=) act k = case act of { ST run -> ST (\s -> case run s of { (st, a) ->
///                 case k a of { ST run2 -> run2 st } }) }
/// ```
pub fn st_family_instances() -> Vec<crate::ast::Decl> {
    use crate::ast::{Decl, Expr, MatchArm, Param, Pattern, TypeExpr};
    use crate::error::Span;

    let sp = Span::new(0, 0);
    let var = |n: &str| Expr::Ref(n.to_string(), 0, sp);
    let lam = |p: &str, body: Expr| Expr::Lambda {
        param: Box::new(Param {
            name: p.to_string(),
            span: sp,
            bang: false,
        }),
        body: Box::new(body),
        span: sp,
    };
    let ap = |callee: Expr, arg: Expr| Expr::Apply {
        callee: Box::new(callee),
        arg: Box::new(arg),
        span: sp,
    };
    // `case SCRUT of { PAT -> BODY }`
    let case1 = |scrut: Expr, pat: Pattern, body: Expr| Expr::Match {
        scrutinee: Box::new(scrut),
        arms: vec![MatchArm {
            pattern: pat,
            guards: vec![(Vec::new(), body)],
            span: sp,
        }],
        span: sp,
    };
    // The ST state pair is an UNBOXED tuple `(# State# s, a #)`: built by the
    // hidden `__mk_unboxed_tuple2` builtin and matched with an unboxed-tuple
    // pattern (Rust-built AST can spell it; source text cannot).
    let tup2 = |a: Expr, b: Expr| ap(ap(var("__mk_unboxed_tuple2"), a), b);
    let pair_pat = |x: &str, y: &str| {
        Pattern::UnboxedTuple2(
            Box::new(Pattern::Var(x.to_string())),
            Box::new(Pattern::Var(y.to_string())),
        )
    };
    let con_pat =
        |c: &str, v: &str| Pattern::Ctor(c.to_string(), 0, vec![Pattern::Var(v.to_string())]);

    // fmap g m = case m of { ST run -> ST (\s -> case run s of { (st,a) -> (st, g a) }) }
    let fmap_body = lam(
        "g",
        lam(
            "m",
            case1(
                var("m"),
                con_pat("ST", "run"),
                ap(
                    var("ST"),
                    lam(
                        "s",
                        case1(
                            ap(var("run"), var("s")),
                            pair_pat("st", "a"),
                            tup2(var("st"), ap(var("g"), var("a"))),
                        ),
                    ),
                ),
            ),
        ),
    );

    // pure x = ST (\s -> (s, x))
    let pure_body = lam("x", ap(var("ST"), lam("s", tup2(var("s"), var("x")))));

    // (>>=) act k = case act of { ST run -> ST (\s -> case run s of { (st,a) ->
    //     case k a of { ST run2 -> run2 st } }) }
    let bind_body = lam(
        "act",
        lam(
            "k",
            case1(
                var("act"),
                con_pat("ST", "run"),
                ap(
                    var("ST"),
                    lam(
                        "s",
                        case1(
                            ap(var("run"), var("s")),
                            pair_pat("st", "a"),
                            case1(
                                ap(var("k"), var("a")),
                                con_pat("ST", "run2"),
                                ap(var("run2"), var("st")),
                            ),
                        ),
                    ),
                ),
            ),
        ),
    );

    let head = TypeExpr::TApp("ST".to_string(), vec![TypeExpr::TName("s".to_string())]);
    let mut out = Vec::new();
    for (class, methods) in [
        ("Functor", vec![("fmap", fmap_body)]),
        (
            "Applicative",
            vec![("pure", pure_body.clone()), ("<*>", pure_body.clone())],
        ),
        ("Monad", vec![("return", pure_body), (">>=", bind_body)]),
    ] {
        out.push(Decl::Instance {
            module: 0,
            class: class.to_string(),
            head: head.clone(),
            ty: "ST".to_string(),
            constraints: Vec::new(),
            head_args: vec!["s".to_string()],
            method_equations: Vec::new(),
            method_bodies: methods
                .into_iter()
                .map(|(n, b)| (n.to_string(), b))
                .collect(),
            span: sp,
        });
    }
    out
}

/// The `Compiler` module's declarations, assembled.
#[derive(Debug, Clone, Default)]
pub struct Compiler {
    /// `(name, kind)` in declaration order.
    pub kinds: Vec<(String, NameKind)>,
    /// The DEFINITIONS the compiler supplies — assembled in Rust, never parsed.
    ///
    /// A definition lands here when its SIGNATURE names a type the language
    /// cannot spell. `#` is not a lexeme, so `Int#`/`ByteArray#` can only be
    /// written in Rust — which is exactly where these declarations are built.
    ///
    /// (`integerToBytes`/`integerFromBytes` used to be the only pair here, as
    /// wrappers over reserved spellings. They are gone: nothing called them,
    /// their spelling was the one a program could reach, and the literal path
    /// builds `IP`/`IN` itself — see `Lowerer::emit_integer_constructor`.)
    pub defs: Vec<crate::ast::Decl>,
}

/// Whether `name` is a LIFTED type the LANGUAGE gives a program (Haskell 2010
/// §6.1), as opposed to a REPRESENTATION name.
///
/// The distinction is the whole reason `primitives` and `Compiler` are separate
/// modules: §6.1 lets a program write `Int` and never `Int#`, so hiding the
/// representation must not hide `Int`.
///
/// The unlifted names (`Int#`, `Double#`, `Char#`, `ByteArray#`) and the
/// primitive value constructors (`I#`, `D#`, `C#`, `IS`, `IP`, `IN`) answer
/// `false`; every other type `Compiler` declares answers `true`.
/// Whether `name` is an UNLIFTED primitive TYPE (`Int#`, `Double#`, `Char#`,
/// `ByteArray#`).
///
/// These four are the bottom of the dependency graph: their declarations name
/// nothing, so they can live in a module BELOW every other — which is what makes
/// the split acyclic. `data Int = I# Int#` needs `Int#`; `__show_int :: Int ->
/// Char` needs `Int`; nothing needs `__show_int`. Three layers, one direction:
///
///     Unlifted   ->  (nothing)
///     Compiler   ->  Unlifted        the lifted types and their constructors
///     primitives ->  Compiler        the operations over them
///     prelude    ->  primitives      the classes, instances and language code
///
/// MEASURED: putting the lifted types in `primitives` and the representation in
/// `Compiler` made the graph CYCLIC — `primitives` needed `Compiler` (for `Int#`)
/// and `Compiler` needed `primitives` (for `Int` in `__show_int`'s signature).
/// Whether `name` is one of the `ST` family's declarations — `ST`, `STRef`,
/// `STArray` — which belong to `RLC.Internal.ST` rather than to the primitive
/// module.
///
/// GHC's own split, measured: `:info ST` and `:info STRef` answer
/// `Defined in 'ghc-internal-9.1003.0:GHC.Internal.ST…'`, while `:info State#`
/// answers `Defined in 'ghc-prim-0.12.0:GHC.Prim'`. The token is a primitive;
/// the family is a library.
pub fn is_st_family(name: &str) -> bool {
    matches!(name, "ST" | "STRef" | "STArray" | "STBuffer")
}

/// The arity of a hidden UNLIFTED type constructor — GHC's `Array#` (1) and
/// `MutableArray#` (2) — or `None` for every other name.
///
/// These are compiler-owned (`#` is not a lexeme), so the table lives beside
/// the other hidden declarations. Their kind's RESULT is unlifted: an
/// `Array# e` or `MutableArray# s e` may not occupy a lifted `*` slot.
pub fn is_unlifted_ctor(name: &str) -> Option<usize> {
    match name {
        "Array#" => Some(1),
        "MutableArray#" => Some(2),
        _ => None,
    }
}

pub fn is_unlifted_primitive(name: &str) -> bool {
    // `State#` IS in this list, and for the ORIGINAL reason the list exists:
    // these are the names that live in the bottom module `RLC.prim` — GHC's
    // `ghc-prim:GHC.Prim`, which declares `State#`, `Int#`, `RealWorld` and
    // nothing that needs a module of its own. GHC agrees on all four:
    // `:info State#` and `:info RealWorld` both answer
    // `Defined in 'ghc-prim-0.12.0:GHC.Prim'`.
    matches!(
        name,
        "Int#"
            | "Double#"
            | "Char#"
            | "ByteArray#"
            | "State#"
            | "RealWorld"
            | "Array#"
            | "MutableArray#"
    )
}

impl Compiler {
    /// The `data` SHAPES the compiler supplies, by name.
    ///
    /// `Tuple2 a b` has fields, `Set a` does not; the environment keeps a copy for
    /// the field walk and the FFI classifier, while resolution reads the KINDS
    /// below. Both come from this one source.
    pub fn shapes(names: &Interner) -> HashMap<String, DataInfo> {
        // `List`'s spine is the arena's, so its shape must carry the symbol this
        // interner issues — the caller passes the environment's own table.
        let list_sym = names.intern(crate::types::ty::LIST_TY);
        let mut shapes = HashMap::from([
            // `data List a = [] | a : [a]` (Haskell 2010 §3.7). The ARENA has a
            // dedicated lazy spine for it (`Value::Cons`/`Value::Nil`), because
            // the tail is a thunk: that is what makes infinite lists
            // representable, and it is why `check_acyclic` exempts this one type
            // (see there). Registering it here gives `[]` and `:` the same
            // first-class constructor standing every other data constructor has.
            (
                crate::types::ty::LIST_TY.to_string(),
                DataInfo::Data(vec![
                    ConstructorInfo {
                        name: "[]".to_string(),
                        fields: vec![],
                    },
                    ConstructorInfo {
                        name: ":".to_string(),
                        fields: vec![
                            ConstructorField {
                                name: None,
                                ty: ValueTy::Var(1),
                                strict: false,
                            },
                            ConstructorField {
                                name: None,
                                ty: ValueTy::Con(
                                    list_sym,
                                    crate::types::ty::ModuleId::default(),
                                    vec![ValueTy::Var(1)],
                                ),
                                strict: false,
                            },
                        ],
                    },
                ]),
            ),
            // `Maybe` and `Either` are NOT here: §6.1.8 declares them in the
            // Prelude's own text, so their constructors belong to `prelude`'s
            // export list and reach a program by §5.2. Assembling them in Rust
            // made `Compiler` their owner, and `Compiler` does not export
            // constructors — `resolve("Just", Value)` said `Unknown` while
            // `data_of("Maybe")` still handed out the shape.
        ]);
        // `Int` and `Double` — the boxed numeric types, each with ONE
        // constructor whose payload is the UNLIFTED word (GHC's own
        // `data Int = I# Int#`, `data Double = D# Double#`).
        //
        // They are registered HERE rather than written in the Prelude because
        // the constructor spelling carries `#`, and `#` is a compiler-only
        // lexeme (Haskell 2010 has no `Int#`; GHC hides it behind `MagicHash`).
        // A `data` declaration in source text would have to be parsed, and the
        // parser cannot spell these names — registration is the only route.
        //
        // The payoff is Rule 1 of the value model: a lifted `Int` exists ONLY
        // through `I#`, and `I#` takes an unlifted payload. A leaf variant that
        // produced one directly would be a second way to make the same value.
        shapes.insert(
            "Int".to_string(),
            DataInfo::Data(vec![ConstructorInfo {
                name: "I#".to_string(),
                fields: vec![ConstructorField {
                    name: None,
                    ty: ValueTy::Prim(names.intern("Int#")),
                    strict: false,
                }],
            }]),
        );
        // ---- The `ST` family: `data STRef s a;`, `data STArray s i e;`,
        //      `newtype ST s a = ST (State# s -> Tuple2 (State# s) a)` -------
        //
        // DECLARED IN RUST, not in the Prelude text, for the same reason
        // `data Int = I# Int#` is: `ST`'s field names `State#`, and Haskell 2010
        // §2.2 makes `#` a symbol character, so rill's lexer refuses it inside a
        // name — measured, a Prelude spelling of `State# s` fails with
        // `expected RParen, found Hash`. Here the name is a STRING, so no source
        // text ever has to spell it, and the lexer keeps the Report's rule.
        //
        // GHC draws the same line: `State#` is `ghc-prim:GHC.Prim`, while
        // `ST`/`STRef`/`STArray` are `ghc-internal:GHC.Internal.ST` (measured
        // with `:info`). rill's split is `RLC.prim` for the token and
        // `RLC.Internal.ST` for the family; the FORMS are built here because
        // both modules are compiler-owned.
        // `data STRef s a;` / `data STArray s i e;` — opaque handles: nameable,
        // with no constructor, so no program text can build or project one. The
        // region phantom `s` is what keeps a cell from escaping its region.
        // `data () = ()` — the UNIT TYPE, an ordinary declared sum with one
        // nullary constructor. Its NAME IS `()`: Haskell 2010 §4.1.2 puts `()`
        // in the `gtycon` production ("The trivial type is written as `()` …
        // it denotes the 'nullary tuple' type"), and the Report never gives
        // that type any other spelling — measured: the word `Unit` occurs in
        // the whole Report exactly once, in the §3.9 SECTION TITLE, and never
        // as a type name. (`Unit` is GHC's internal name, defined in
        // ghc-prim:GHC.Tuple and not in scope for user code.)
        //
        // It lives HERE because the compiler's own signatures
        // (`modifyArray :: … -> ST s ()`, `toList :: … -> ST s ()`) spell it,
        // and `Compiler` is loaded before the Prelude — a declaration over
        // there would not exist yet when those signatures are kind-checked. The
        // INSTANCES are the Prelude's, beside every other type's.
        //
        // A SUM, not a scalar: `Show ()` and `() == ()` are written in the
        // Prelude like any other type's instances. The type and its single
        // constructor share the one spelling, exactly as `data P = P` does.
        shapes.insert(
            "()".to_string(),
            DataInfo::Data(vec![ConstructorInfo {
                name: "()".to_string(),
                fields: Vec::new(),
            }]),
        );
        // `data Char = C# Char#` — GHC's own declaration (measured: `:info Char`
        // is `data Char = C# Char#`, defined in ghc-prim:GHC.Types). A DECLARED
        // sum with one constructor over an unlifted payload, exactly like `Int`
        // and `Double`; Haskell 2010 §6.1.2 makes the character literals its
        // constructors.
        shapes.insert(
            "Char".to_string(),
            DataInfo::Data(vec![ConstructorInfo {
                name: "C#".to_string(),
                fields: vec![ConstructorField {
                    name: None,
                    ty: ValueTy::Prim(names.intern("Char#")),
                    strict: false,
                }],
            }]),
        );
        shapes.insert(
            "Double".to_string(),
            DataInfo::Data(vec![ConstructorInfo {
                name: "D#".to_string(),
                fields: vec![ConstructorField {
                    name: None,
                    ty: ValueTy::Prim(names.intern("Double#")),
                    strict: false,
                }],
            }]),
        );
        // `Integer` is `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`
        // (design §2.6): an arbitrary-precision value whose SMALL form is an
        // unlifted word and whose large form is a byte container.
        //
        // Registered HERE, as a shape, rather than written in a source text.
        // The payloads are the UNLIFTED primitives (`Int#`, `ByteArray#`), and
        // `#` is not a lexeme of the language at all — the lexer stops an
        // identifier at an ASCII alphanumeric, so a `data Integer = IS Int#`
        // line is not merely discouraged, it cannot be tokenized. A shape is
        // ordinary data in Rust, so the constructors exist without the language
        // needing a spelling for its own primitives.
        shapes.insert(
            "Integer".to_string(),
            DataInfo::Data(vec![
                ConstructorInfo {
                    name: "IS".to_string(),
                    fields: vec![ConstructorField {
                        name: None,
                        ty: ValueTy::Prim(names.intern("Int#")),
                        strict: false,
                    }],
                },
                ConstructorInfo {
                    name: "IP".to_string(),
                    fields: vec![ConstructorField {
                        name: None,
                        ty: ValueTy::Prim(names.intern("ByteArray#")),
                        strict: false,
                    }],
                },
                ConstructorInfo {
                    name: "IN".to_string(),
                    fields: vec![ConstructorField {
                        name: None,
                        ty: ValueTy::Prim(names.intern("ByteArray#")),
                        strict: false,
                    }],
                },
            ]),
        );
        // THE TUPLE FAMILY IS NOT A SHAPE. Haskell 2010 §6.1.6 gives every
        // arity its own type constructor, and `RLC.base` DECLARES each one as a
        // `Decl::Data` with `deriving (Eq, Ord, Show)` — the same route a
        // source `data` takes (§4.3.3). Building them here as Rust shapes meant
        // they had no DECLARATION, so no `deriving` clause, so their instances
        // had to be generated by a second mechanism.
        shapes
    }

    /// Build the module's declarations against `names`.
    ///
    /// `names` must be the SAME interner the environment uses: a second table
    /// would make two `List`s that do not unify.
    pub fn new(names: &Interner) -> Compiler {
        let data_types = Compiler::shapes(names);
        // Buffer operations that are ordinary registry builtins over
        // `Value::Buffer` (leaf functions applied through the generic
        // closure/Apply path), declared as `Decl::Foreign` like every other
        // compiler primitive.
        let mut buffer_ops_builtins: Vec<crate::ast::Decl> = Vec::new();
        // `smooth :: FixedBuffer Double -> Double -> Double -> FixedBuffer Double`.
        //
        // A CURRIED signature, not a ternary opcode: three arguments is sugar
        // over three applications, so `smooth x` and `smooth x 10.0` are
        // ordinary partial applications that yield functions. The sample rate
        // is the third PARAMETER — the smoother reads no ambient world state,
        // exactly as a Haskell function sees nothing but its arguments.
        buffer_ops_builtins.push(crate::ast::Decl::Foreign {
            module: 0,
            name: "smooth".to_string(),
            sig: crate::ast::TypeExpr::TFunc(
                vec![
                    crate::ast::TypeExpr::TApp(
                        "FixedBuffer".to_string(),
                        vec![crate::ast::TypeExpr::TName("Double".into())],
                    ),
                    crate::ast::TypeExpr::TName("Double".into()),
                    crate::ast::TypeExpr::TName("Double".into()),
                ],
                Box::new(crate::ast::TypeExpr::TApp(
                    "FixedBuffer".to_string(),
                    vec![crate::ast::TypeExpr::TName("Double".into())],
                )),
            ),
            body: crate::ast::ForeignBody::Host {
                symbol: "smooth".to_string(),
            },
            span: crate::error::Span::new(0, 0),
        });
        // WHOLE-BLOCK ARITHMETIC, BY NAME — not `Num`.
        //
        // A buffer is MUTATED IN PLACE, so it cannot be a `Num`: `(+) :: a -> a
        // -> a` promises a fresh value with no effect, while a block addition
        // writes into the destination block. That is why `Num`/`Fractional` for
        // `FixedBuffer` were REMOVED (see `tests/typeclass.rs`'s `#[ignore]`
        // notes) and why the operations have names of their own.
        //
        //     bufferAdd, bufferSub, bufferMul, bufferDiv
        //         :: FixedBuffer Double -> FixedBuffer Double -> FixedBuffer Double
        //
        // There is NO scalar operand form: a numeric literal at a `Buffer`
        // position is a type error (the type is not a `Num`), and a scalar
        // reaches the block through its named constructor `bufferFromDouble`.
        // The two parameters are the buffer type, not a union.
        for op in ["bufferAdd", "bufferSub", "bufferMul", "bufferDiv"] {
            buffer_ops_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: op.to_string(),
                sig: crate::ast::TypeExpr::TFunc(
                    vec![
                        crate::ast::TypeExpr::TApp(
                            "FixedBuffer".to_string(),
                            vec![crate::ast::TypeExpr::TName("Double".into())],
                        ),
                        crate::ast::TypeExpr::TApp(
                            "FixedBuffer".to_string(),
                            vec![crate::ast::TypeExpr::TName("Double".into())],
                        ),
                    ],
                    Box::new(crate::ast::TypeExpr::TApp(
                        "FixedBuffer".to_string(),
                        vec![crate::ast::TypeExpr::TName("Double".into())],
                    )),
                ),
                body: crate::ast::ForeignBody::Host {
                    symbol: op.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        buffer_ops_builtins.push(crate::ast::Decl::Foreign {
            module: 0,
            name: "atan2".to_string(),
            sig: crate::ast::TypeExpr::TFunc(
                vec![
                    crate::ast::TypeExpr::TApp(
                        "FixedBuffer".to_string(),
                        vec![crate::ast::TypeExpr::TName("Double".into())],
                    ),
                    crate::ast::TypeExpr::TApp(
                        "FixedBuffer".to_string(),
                        vec![crate::ast::TypeExpr::TName("Double".into())],
                    ),
                ],
                Box::new(crate::ast::TypeExpr::TApp(
                    "FixedBuffer".to_string(),
                    vec![crate::ast::TypeExpr::TName("Double".into())],
                )),
            ),
            body: crate::ast::ForeignBody::Host {
                symbol: "atan2".to_string(),
            },
            span: crate::error::Span::new(0, 0),
        });
        let tv = |n: &str| crate::ast::TypeExpr::TName(n.to_string());
        let forall_ie = |inner: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TForall(vec!["i".to_string(), "e".to_string()], Box::new(inner))
        };
        let array =
            |args: Vec<crate::ast::TypeExpr>| crate::ast::TypeExpr::TApp("Array".to_string(), args);
        let pair = |args: Vec<crate::ast::TypeExpr>| {
            crate::ast::TypeExpr::TApp("Tuple2".to_string(), args)
        };
        let list = |arg: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TApp(crate::types::ty::LIST_TY.to_string(), vec![arg])
        };
        let arr_ie = || array(vec![tv("i"), tv("e")]);
        // `List (Tuple2 Int e)`: the FLAT (offset, value) association list the
        // language computes with `checkedOffset` (`Ix.index`); the interpreter
        // never inspects the bounds' shape. (These are rill-internal storage
        // primitives, not Haskell 2010 names; the array redesign replaces them
        // with hidden primitives over `Array#`/`MutableArray#`.)
        let assocs_flat = || list(pair(vec![tv("Int"), tv("e")]));
        // ---- The STORAGE primitives, as `Decl::Builtin` declarations ----
        //
        // These thirteen used to be `NameKind::Signature` entries ONLY. A
        // signature is a TYPE, not a BINDING: it says what the name means when
        // APPLIED, and nothing about the name existing. MEASURED consequence —
        // every one of them worked in call position and failed as a VALUE:
        //
        //     arrayBounds arr          OK      (the call site reads the name)
        //     arrayBounds              ERROR   unknown identifier
        //     let f = arrayBounds in f ERROR   unknown identifier
        //
        // GHC 9.10.3 accepts all three (`b1 = bounds :: Array Int Double ->
        // (Int, Int)` is a legal binding, and `let f = bounds in f` a legal
        // value). A function IS a value (Haskell 2010 §1.4), so a primitive that
        // cannot be named in value position is not a function.
        //
        // A `Decl::Builtin` states BOTH facts once — the signature for typing
        // and the operation for execution — which is exactly what the list
        // family already does (`cons`…`length`). The `op` comes from
        // `ValueBuiltinOp::of_name`, so the name/operation pairing cannot drift
        // from the table the interpreter's arms are keyed by.
        // The value-level type of a signal buffer is `FixedBuffer Double`; the
        // `Buffer` class is not a type, so a signature naming it would be
        // `unknown type name` (measured).
        let buf = || {
            crate::ast::TypeExpr::TApp(
                "FixedBuffer".to_string(),
                vec![crate::ast::TypeExpr::TName("Double".into())],
            )
        };
        let mut storage_builtins: Vec<crate::ast::Decl> = Vec::new();
        for (name, sig) in [
            (
                "arrayFromList",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![pair(vec![tv("i"), tv("i")]), list(tv("e"))],
                    Box::new(arr_ie()),
                )),
            ),
            (
                "arrayBounds",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![arr_ie()],
                    Box::new(pair(vec![tv("i"), tv("i")])),
                )),
            ),
            // `bufferCompare :: FixedBuffer Double -> FixedBuffer Double ->
            // Ordering`.
            //
            // A `Decl::Builtin`, not a bare SIGNATURE: a signature states a type
            // but carries no operation, so lowering reports `unknown
            // bufferCompare in value lowering` — measured. The `Eq`/`Ord
            // (FixedBuffer a)` instances in the Prelude are its callers.
            //
            // It compares the SAMPLES in place and copies nothing, which is why
            // it is a primitive rather than `arrayFromBuffer` + `==` (that round
            // trip allocates an array per comparison).
            (
                "bufferCompare",
                crate::ast::TypeExpr::TFunc(
                    vec![
                        crate::ast::TypeExpr::TApp(
                            "FixedBuffer".to_string(),
                            vec![crate::ast::TypeExpr::TName("Double".into())],
                        ),
                        crate::ast::TypeExpr::TApp(
                            "FixedBuffer".to_string(),
                            vec![crate::ast::TypeExpr::TName("Double".into())],
                        ),
                    ],
                    Box::new(crate::ast::TypeExpr::TName("Ordering".into())),
                ),
            ),
            (
                "arrayElems",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![arr_ie()],
                    Box::new(list(tv("e"))),
                )),
            ),
            (
                "arrayIndexFlat",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![arr_ie(), tv("Int")],
                    Box::new(tv("e")),
                )),
            ),
            (
                "arrayUpdate",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![arr_ie(), assocs_flat()],
                    Box::new(arr_ie()),
                )),
            ),
            (
                "arrayAccum",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![
                        arr_ie(),
                        crate::ast::TypeExpr::TFunc(
                            vec![tv("e")],
                            Box::new(crate::ast::TypeExpr::TFunc(
                                vec![tv("e")],
                                Box::new(tv("e")),
                            )),
                        ),
                        assocs_flat(),
                    ],
                    Box::new(arr_ie()),
                )),
            ),
            (
                "arrayFromAssocs",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![
                        pair(vec![tv("i"), tv("i")]),
                        tv("Int"),
                        list(pair(vec![tv("Int"), tv("e")])),
                    ],
                    Box::new(arr_ie()),
                )),
            ),
            (
                "arraySeed",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![pair(vec![tv("i"), tv("i")]), tv("Int"), tv("e")],
                    Box::new(arr_ie()),
                )),
            ),
            (
                "arrayFromBuffer",
                crate::ast::TypeExpr::TFunc(
                    vec![buf()],
                    Box::new(array(vec![tv("Int"), tv("Double")])),
                ),
            ),
            (
                "bufferFromArray",
                crate::ast::TypeExpr::TFunc(
                    vec![array(vec![tv("Int"), tv("Double")])],
                    Box::new(buf()),
                ),
            ),
            (
                "bufferFromDouble",
                crate::ast::TypeExpr::TFunc(vec![tv("Double")], Box::new(buf())),
            ),
            (
                "arrayFromListChecked",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![pair(vec![tv("i"), tv("i")]), tv("Int"), list(tv("e"))],
                    Box::new(arr_ie()),
                )),
            ),
        ] {
            storage_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig,
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }

        // Turn the vocabulary into KINDS, once, here.
        let scalars = scalar_kinds(names);
        let mut kinds: Vec<(String, NameKind)> =
            Vec::with_capacity(BUILTIN_CTOR_KINDS.len() + scalars.len());
        for (name, kind) in scalars {
            kinds.push((name, kind));
        }
        // NO TUPLE ENTRIES HERE. The family is DECLARED as `Decl::Data` with its
        // `deriving` clause (§6.1.6, §4.3.3); a kind seeded from this table
        // would be a second registration of one name.
        for (name, arity) in BUILTIN_CTOR_KINDS
            .iter()
            .map(|(n, a)| ((*n).to_string(), *a))
        {
            let name = &name;
            let arity = &arity;
            let kind = match data_types.get(name.as_str()) {
                // A one-constructor with NAMED fields is a RECORD; everything
                // else with constructors is a SUM — the rule a source `data`
                // declaration follows (`register_decls_into`), applied here so a
                // builtin shape and a declared one cannot disagree about their
                // own kind. `Integer` is three unnamed constructors
                // (`IS`/`IP`/`IN`), so it is a SUM, exactly as Haskell 2010 puts
                // it (§4.2.1: a type with several constructors).
                // A builtin shape and a declared one must not disagree about
                // their own kind, and there is only ONE kind for a type with
                // constructors: `Sum`. A product with named fields is the
                // one-constructor case of it, not a separate category —
                // `DataInfo` carries the constructors either way, and no
                // consumer ever needed to tell the two spellings apart.
                Some(data @ DataInfo::Data(_)) => NameKind::Sum {
                    data: data.clone(),
                    arity: *arity,
                },
                // The compiler's own vocabulary names CONTAINERS: `Array`,
                // `FixedBuffer`, `Tape` have no constructors to write down but
                // their values are ordinary comparable data, so they derive
                // `Eq`/`Ord`. A source `data World;` is the HANDLE case, and it
                // is a different variant because it is a different thing.
                Some(_) | None => NameKind::Container { arity: *arity },
            };
            kinds.push(((*name).to_string(), kind.clone()));
            // Every CONSTRUCTOR is a name of its own, and it NAMES ITS OWNER.
            // `Compiler` used to omit them, so `Just` resolved through the
            // type's shape and `Just "x"` reported "`Maybe a` is not a
            // function".
            if let NameKind::Sum { data, .. } = &kind {
                for (index, c) in data.constructors().iter().enumerate() {
                    // No skip for a constructor spelled like its type. They are
                    // different spaces (Haskell 2010 §1.4) and the registry keys
                    // by both, so `data [] a = [] | a : [a]` declares the type
                    // `[]` and the constructor `[]` without collision. The skip
                    // existed only because one table held a single record per
                    // name, and it left the list's nullary constructor
                    // unregistered — which is why a bare `[]` in term position
                    // needed a dedicated AST node (`ListLit`) to stand in for it.
                    kinds.push((
                        c.name.clone(),
                        NameKind::Constructor {
                            of: (*name).to_string(),
                            index,
                        },
                    ));
                }
            }
        }
        // ---- The `ST` family's FORMS ------------------------------------
        //
        // `newtype ST s a = ST (State# s -> Tuple2 (State# s) a)`, and the two
        // opaque handles beside it. Built HERE, in Rust, for one measured
        // reason: the field names `State#`, and `#` is a SYMBOL character in
        // Haskell 2010 §2.2, so rill's lexer refuses it inside a name — a
        // Prelude spelling of this declaration fails with `expected RParen,
        // found Hash`. Declaring it here means no source text ever spells the
        // token, and the lexer keeps the Report's rule (`data Int = I# Int#` is
        // built the same way, for the same reason).
        //
        // GHC splits the same way: `State#` is `ghc-prim:GHC.Prim`,
        // `ST`/`STRef` are `ghc-internal:GHC.Internal.ST` (measured with
        // `:info`). rill's owners are `RLC.prim` and `RLC.Internal.ST`.
        kinds.push((
            "ST".to_string(),
            NameKind::Newtype(NewtypeInfo {
                // Compiler-built: no source text, so no owner yet. `RLC.Internal.ST`
                // re-stamps it when it binds the name (see `set_module`).
                owner: 0,
                tyvars: vec!["s".to_string(), "a".to_string()],
                ctor: "ST".to_string(),
                target: crate::ast::TypeExpr::TFunc(
                    vec![crate::ast::TypeExpr::TApp(
                        "State#".to_string(),
                        vec![crate::ast::TypeExpr::TName("s".to_string())],
                    )],
                    Box::new(crate::ast::TypeExpr::TUnboxedTuple2(
                        Box::new(crate::ast::TypeExpr::TApp(
                            "State#".to_string(),
                            vec![crate::ast::TypeExpr::TName("s".to_string())],
                        )),
                        Box::new(crate::ast::TypeExpr::TName("a".to_string())),
                    )),
                ),
                field: None,
            }),
        ));
        // `STM` and `IO` are the SAME shape with the one state that exists:
        // `State# RealWorld -> Tuple2 (State# RealWorld) a`. GHC writes both
        // through `State# RealWorld`, and so does this.
        for name in ["STM", "IO"] {
            kinds.push((
                name.to_string(),
                NameKind::Newtype(NewtypeInfo {
                    owner: 0,
                    tyvars: vec!["a".to_string()],
                    ctor: name.to_string(),
                    target: crate::ast::TypeExpr::TFunc(
                        vec![crate::ast::TypeExpr::TApp(
                            "State#".to_string(),
                            vec![crate::ast::TypeExpr::TName("World".to_string())],
                        )],
                        Box::new(crate::ast::TypeExpr::TUnboxedTuple2(
                            Box::new(crate::ast::TypeExpr::TApp(
                                "State#".to_string(),
                                vec![crate::ast::TypeExpr::TName("World".to_string())],
                            )),
                            Box::new(crate::ast::TypeExpr::TName("a".to_string())),
                        )),
                    ),
                    field: None,
                }),
            ));
        }
        // `data STRef s a;` / `data STArray s i e;` are opaque handles: nameable,
        // no constructor, so no program text can build or project one.
        kinds.push(("STRef".to_string(), NameKind::Handle { arity: 2 }));
        kinds.push(("STArray".to_string(), NameKind::Handle { arity: 3 }));
        // `data STBuffer s e;` — a MUTABLE block of `e` samples living in an
        // `ST` region, the buffer counterpart of `STArray`.
        //
        // It is a handle by DECLARATION (nameable, with no constructor) but NOT
        // by representation: an `STArray` is an index into the world's cell
        // table, while an `STBuffer` is a `Value::Buffer` holding a
        // `RegionHandle` — the typed, reference-counted view `rill-core`'s
        // `region` module exists to provide ("so a buffer can be a typed,
        // reference-counted value instead of an index into a side table").
        // That is what lets every operation run a whole-block `rill-core` kernel
        // over contiguous memory instead of walking per-sample refs.
        kinds.push(("STBuffer".to_string(), NameKind::Handle { arity: 2 }));
        // ---- The `Show` primitives, as `Decl::Builtin` declarations ----
        //
        // A primitive is a DECLARATION here, not a reserved spelling a parser
        // recognises. The signature is the authority: `__show_int : Int ->
        // List Char` states the operand AND the result, so the type comes from
        // the declaration rather than from a hand-written table.
        //
        // `String` is `type String = [Char]` (Haskell 2010 §6.1.2), and rill
        // inherits GHC's indistinguishability of synonyms — measured, the value
        // type of both IS `List Char` — so there is no "String type" to name
        // here, and a program cannot tell the two spellings apart.
        //
        // The LIST STRUCTURE is not a primitive: `[`, `,` and `]` around
        // already-rendered elements are expressible (the prelude's own
        // `show_list_render` is a `fold` + `(++)` and is measured to
        // produce `[1.0,2.0]`), so `__show_list` is dead. Only the ATOM needs a
        // primitive.
        let char_ty = crate::ast::TypeExpr::TName("Char".to_string());
        let string_ty = crate::ast::TypeExpr::TApp(
            crate::types::ty::LIST_TY.to_string(),
            vec![crate::ast::TypeExpr::TName("Char".to_string())],
        );
        let int_ty = crate::ast::TypeExpr::TName("Int".to_string());
        let integer_ty = crate::ast::TypeExpr::TName("Integer".to_string());
        let double_ty = crate::ast::TypeExpr::TName("Double".to_string());
        let mut show_builtins: Vec<crate::ast::Decl> = Vec::new();
        for (name, from) in [
            ("__show_int", int_ty.clone()),
            ("__show_integer", integer_ty.clone()),
            ("__show_double", double_ty.clone()),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![from], Box::new(string_ty.clone())),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // NO `__show_bool`, `__show_char`, `__show_string` or `__show_list`.
        // All four are EXPRESSIBLE, and the prelude writes them:
        //   * a `Bool` is its constructor spelling (§6.3.3's derived `show`);
        //   * a character's rendering is a `case` over the §2.6 escape table,
        //     with `e : []` for the ordinary case;
        //   * the list structure is the class default `showList`, a `fold` +
        //     `(++)` that already produces `[1.0,2.0]`.
        // Each was measured against GHC 9.10.3 and matched. Keeping a primitive
        // here would be representation access for something the language states.
        let _ = char_ty;
        // ---- The PRELUDE-INTERNAL operations, as `Decl::Builtin` ----
        //
        // These are the bodies BEHIND shadowable Prelude bindings: a program may
        // replace `gcd` without replacing what `Ratio`'s arithmetic computes, and
        // §5.2 keeps them inside `Compiler` because `prelude` never re-exports a
        // `__`-prefixed name.
        //
        // They used to be `Expr::Kernel` nodes the PARSER built from the
        // spelling, so they never passed through name resolution at all — which
        // is why a program could call `__gcd`. A declaration puts them under
        // §5.2 like everything else. MEASURED while converting: with the node
        // gone and no declaration, every Prelude body that called one reported
        // `unknown identifier __gcd` (1201 test failures) — the honest signal
        // that the declaration was missing, not that the node was load-bearing.
        let integer_t = || crate::ast::TypeExpr::TName("Integer".to_string());
        let int_t = || crate::ast::TypeExpr::TName("Int".to_string());
        let string_t = || {
            crate::ast::TypeExpr::TApp(
                crate::types::ty::LIST_TY.to_string(),
                vec![crate::ast::TypeExpr::TName("Char".to_string())],
            )
        };
        let forall = |vars: &[&str], ty: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TForall(
                vars.iter().map(|v| v.to_string()).collect(),
                Box::new(ty),
            )
        };
        // The monomorphic primitives: one declared shape each, read straight
        // from the signature by every caller.
        for (name, params, ret) in [
            ("__gcd", vec![integer_t(), integer_t()], integer_t()),
            ("__integer_tag", vec![integer_t()], int_t()),
            ("__integer_magnitude_bytes", vec![integer_t()], int_t()),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(params, Box::new(ret)),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // The UNARY numeric operations, ONE DECLARATION PER TYPE.
        //
        // They are not one operation with a type tag: `abs` on `Int` wraps
        // (`abs minBound` STAYS `minBound` — GHC 9.10.3, measured) while `abs`
        // on `Integer` is exact, and `Int`/`Integer` are BOTH `Sum(tag 0,
        // [IntHash …])` at run time, so no runtime shape can tell them apart.
        // The DECLARATION's signature is what picks the operation, which is why
        // there are nine names and not one.
        //
        // MEASURED before this: `Num`'s unary methods lowered to the TAGGED-less
        // `ValueAbs`/`ValueNegate`/`ValueSignum`, whose reader classifies by
        // payload — so `abs (minBound :: Int)` computed exactly in `BigInt` and
        // came back as `IP` (`Sum(1, Bytes([128,0,…]))`), i.e. the `Int`
        // instance silently answered on the `Integer` track.
        let double_t = || crate::ast::TypeExpr::TName("Double".to_string());
        for (name, ty) in [
            ("__negate_int", int_t()),
            ("__negate_integer", integer_t()),
            ("__negate_double", double_t()),
            ("__abs_int", int_t()),
            ("__abs_integer", integer_t()),
            ("__abs_double", double_t()),
            ("__signum_int", int_t()),
            ("__signum_integer", integer_t()),
            ("__signum_double", double_t()),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty.clone()], Box::new(ty)),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // ---- Ordering and equality primitives, ONE DECLARATION PER TYPE ----
        //
        // A type supplies TWO facts — `(==)` and `(<)` — and every other `Ord`
        // method, INCLUDING `compare`, is written in the language on top of
        // them. That is GHC's own arrangement, and it is why there is no
        // `__compare_*` here: the three-way order is expressible in the
        // language (two branches over the two primitives), so making it a
        // primitive would duplicate a definition the class already carries.
        //
        // One name per TYPE because the DECLARATION is the only thing that can
        // say which comparison to perform: `Int` and `Integer` are the same
        // runtime shape but different ranges, and `Double` needs IEEE semantics,
        // which is neither an integer order nor a total order (`NaN` is
        // unordered, so `NaN == NaN` is `False` while `<` is `False` too).
        for (name, ty) in [
            ("__lt_int", int_t()),
            ("__eq_int", int_t()),
            ("__lt_integer", integer_t()),
            ("__eq_integer", integer_t()),
            ("__lt_double", double_t()),
            ("__eq_double", double_t()),
            ("__lt_char", crate::ast::TypeExpr::TName("Char".to_string())),
            ("__eq_char", crate::ast::TypeExpr::TName("Char".to_string())),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(
                    vec![ty.clone(), ty.clone()],
                    Box::new(crate::ast::TypeExpr::TName("Bool".to_string())),
                ),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // ---- `Integral`, ONE DECLARATION PER (operation, type) ----
        //
        // One declaration per (operation, type), like every other builtin
        // operation: `Int` and `Integer` are one runtime shape, so the
        // DECLARATION states
        // whether to wrap at 64 bits or stay exact, and `quot` vs `div` states
        // WHICH rounding (§6.4.2: `(-7) quot 2 = -3`, `(-7) div 2 = -4`).
        for (name, ty) in [
            ("__quot_int", int_t()),
            ("__rem_int", int_t()),
            ("__div_int", int_t()),
            ("__mod_int", int_t()),
            ("__quot_integer", integer_t()),
            ("__rem_integer", integer_t()),
            ("__div_integer", integer_t()),
            ("__mod_integer", integer_t()),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty.clone(), ty.clone()], Box::new(ty)),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // `toInteger :: a -> Integer` at the two `Integral` types. One per
        // SOURCE type, because the argument's representation is what the
        // operation has to decode.
        for (name, ty) in [
            ("__to_integer_int", int_t()),
            ("__to_integer_integer", integer_t()),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty], Box::new(integer_t())),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // The BUFFER instance's unary operations. A buffer is a whole block and
        // its operations are element-wise, so they are a separate family: the
        // scalar reader classifies a lifted payload and a buffer has none.
        //
        // The signature is the `Num (FixedBuffer e)` occurrence the class
        // declares — `abs :: fb -> fb` — spelled over the element type so the
        // instance key (`FixedBuffer Double`) matches its own parameter.
        for (name, method) in [
            ("__negate_buffer", "FixedBuffer"),
            ("__abs_buffer", "FixedBuffer"),
            ("__signum_buffer", "FixedBuffer"),
        ] {
            let elem = crate::ast::TypeExpr::TName("a".to_string());
            let block = crate::ast::TypeExpr::TApp(method.to_string(), vec![elem]);
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TForall(
                    vec!["a".to_string()],
                    Box::new(crate::ast::TypeExpr::TFunc(
                        vec![block.clone()],
                        Box::new(block),
                    )),
                ),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        let double_t = || crate::ast::TypeExpr::TName("Double".to_string());
        let ratio_t = || crate::ast::TypeExpr::TApp("Ratio".to_string(), vec![integer_t()]);
        // The BUFFER family: one declaration per operation, because the element
        // type is a variable in `instance Num a => Num (FixedBuffer a)`.
        for name in [
            "__add_buffer",
            "__sub_buffer",
            "__mul_buffer",
            "__div_buffer",
        ] {
            let elem = crate::ast::TypeExpr::TName("a".to_string());
            let block = crate::ast::TypeExpr::TApp("FixedBuffer".to_string(), vec![elem]);
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TForall(
                    vec!["a".to_string()],
                    Box::new(crate::ast::TypeExpr::TFunc(
                        vec![block.clone(), block.clone()],
                        Box::new(block),
                    )),
                ),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        for name in ["__from_integer_buffer", "__from_rational_buffer"] {
            let elem = crate::ast::TypeExpr::TName("a".to_string());
            let block = crate::ast::TypeExpr::TApp("FixedBuffer".to_string(), vec![elem]);
            let arg = if name.contains("rational") {
                ratio_t()
            } else {
                integer_t()
            };
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TForall(
                    vec!["a".to_string()],
                    Box::new(crate::ast::TypeExpr::TFunc(vec![arg], Box::new(block))),
                ),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // The conversions, one per TARGET track. `fromInteger :: Integer -> a`
        // (§6.4.1) and `fromRational :: Rational -> a` (§6.4.4) both take their
        // argument on ONE track and build the instance's — so the target is the
        // declaration's business, never a runtime guess.
        for (name, arg, ret) in [
            ("__from_integer_int", integer_t(), int_t()),
            ("__from_integer_integer", integer_t(), integer_t()),
            ("__from_integer_double", integer_t(), double_t()),
            ("__from_rational_double", ratio_t(), double_t()),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![arg], Box::new(ret)),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // The BINARY ring operations, one per type — the BODIES of `Num`'s
        // methods. `Int` and `Integer` are the same runtime shape, so the
        // declaration is what names the track; `(/)` exists only for `Double`
        // because §6.4.4 gives `Fractional` no integral instance.
        for (name, ty) in [
            ("__add_int", int_t()),
            ("__sub_int", int_t()),
            ("__mul_int", int_t()),
            ("__add_integer", integer_t()),
            ("__sub_integer", integer_t()),
            ("__mul_integer", integer_t()),
            ("__add_double", double_t()),
            ("__sub_double", double_t()),
            ("__mul_double", double_t()),
            ("__div_double", double_t()),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty.clone(), ty.clone()], Box::new(ty)),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // `recip` (`Fractional`), one per type for the same reason as the `Num`
        // unaries: the DECLARATION fixes the result type, which is `Double` for
        // a scalar and the block itself for a buffer.
        for (name, ty) in [("__recip_double", double_t())] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty.clone()], Box::new(ty)),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        for name in ["__recip_buffer"] {
            let elem = crate::ast::TypeExpr::TName("a".to_string());
            let block = crate::ast::TypeExpr::TApp("FixedBuffer".to_string(), vec![elem]);
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TForall(
                    vec!["a".to_string()],
                    Box::new(crate::ast::TypeExpr::TFunc(
                        vec![block.clone()],
                        Box::new(block),
                    )),
                ),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // `__fault :: forall a. String -> a`. BOTTOM has every type, so the
        // result is a quantified variable — declaring it `String` made
        // `show ((__fault "boom") :: Integer)` a type error instead of the fault
        // the language promises.
        show_builtins.push(crate::ast::Decl::Foreign {
            module: 0,
            name: "__fault".to_string(),
            sig: forall(
                &["a"],
                crate::ast::TypeExpr::TFunc(
                    vec![string_t()],
                    Box::new(crate::ast::TypeExpr::TName("a".to_string())),
                ),
            ),
            body: crate::ast::ForeignBody::Host {
                symbol: "__fault".to_string(),
            },
            span: crate::error::Span::new(0, 0),
        });
        // `__ratio_percent :: forall a. a -> a -> Ratio a`. `Ratio Int` is a
        // legal instantiation of `Num (Ratio a)`, so the monomorphic
        // `Integer -> Integer -> Ratio Integer` made `Ratio Int`'s `(+)` a type
        // error (measured: "argument 1 of `__ratio_percent` has type Int, but
        // the parameter has type Integer"). The operation already reads the
        // operand TRACK and builds the fields on it, so the representation was
        // never the limit — the declaration was. `Integral a` is not restated
        // here: the instance that calls it already carries that context, and
        // the primitive itself only normalises.
        show_builtins.push(crate::ast::Decl::Foreign {
            module: 0,
            name: "__ratio_percent".to_string(),
            sig: forall(
                &["a"],
                crate::ast::TypeExpr::TFunc(
                    vec![
                        crate::ast::TypeExpr::TName("a".to_string()),
                        crate::ast::TypeExpr::TName("a".to_string()),
                    ],
                    Box::new(crate::ast::TypeExpr::TApp(
                        "Ratio".to_string(),
                        vec![crate::ast::TypeExpr::TName("a".to_string())],
                    )),
                ),
            ),
            body: crate::ast::ForeignBody::Host {
                symbol: "__ratio_percent".to_string(),
            },
            span: crate::error::Span::new(0, 0),
        });
        for (name, params, ret) in [
            (
                "__mk_unboxed_tuple2",
                vec![
                    crate::ast::TypeExpr::TName("a".to_string()),
                    crate::ast::TypeExpr::TName("b".to_string()),
                ],
                crate::ast::TypeExpr::TUnboxedTuple2(
                    Box::new(crate::ast::TypeExpr::TName("a".to_string())),
                    Box::new(crate::ast::TypeExpr::TName("b".to_string())),
                ),
            ),
            (
                "__unbox2_first",
                vec![crate::ast::TypeExpr::TUnboxedTuple2(
                    Box::new(crate::ast::TypeExpr::TName("a".to_string())),
                    Box::new(crate::ast::TypeExpr::TName("b".to_string())),
                )],
                crate::ast::TypeExpr::TName("a".to_string()),
            ),
            (
                "__unbox2_second",
                vec![crate::ast::TypeExpr::TUnboxedTuple2(
                    Box::new(crate::ast::TypeExpr::TName("a".to_string())),
                    Box::new(crate::ast::TypeExpr::TName("b".to_string())),
                )],
                crate::ast::TypeExpr::TName("b".to_string()),
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Foreign {
                module: 0,
                name: name.to_string(),
                sig: forall(
                    &["a", "b"],
                    crate::ast::TypeExpr::TFunc(params, Box::new(ret)),
                ),
                body: crate::ast::ForeignBody::Host {
                    symbol: name.to_string(),
                },
                span: crate::error::Span::new(0, 0),
            });
        }
        // Hidden state-taking leaf builtins. Their signatures name `State#`
        // and unboxed pairs, which no source text can spell (`#` is a symbol
        // character in Haskell 2010 §2.2), so they live in the compiler-built
        // module like every other representation primitive. Public operations
        // (`runST`, `newSTRef`, streams, STM) are Prelude definitions over them.
        {
            use crate::ast::{Decl, ForeignBody, TypeExpr};
            let tn = |n: &str| TypeExpr::TName(n.to_string());
            let ta = |n: &str, args: Vec<TypeExpr>| TypeExpr::TApp(n.to_string(), args);
            let st = |v: &str| ta("State#", vec![tn(v)]);
            let ut2 = |a: TypeExpr, b: TypeExpr| TypeExpr::TUnboxedTuple2(Box::new(a), Box::new(b));
            let fun = |args: Vec<TypeExpr>, ret: TypeExpr| TypeExpr::TFunc(args, Box::new(ret));
            let list = |a: TypeExpr| ta(crate::types::ty::LIST_TY, vec![a]);
            let maybe = |a: TypeExpr| ta("Maybe", vec![a]);
            let io = |a: TypeExpr| ta("IO", vec![a]);
            let stref = |s: &str, a: TypeExpr| ta("STRef", vec![tn(s), a]);
            let starray = |s: &str, i: TypeExpr, e: TypeExpr| ta("STArray", vec![tn(s), i, e]);
            let stbuf = |s: &str, e: TypeExpr| ta("STBuffer", vec![tn(s), e]);
            let tvar = |a: TypeExpr| ta("TVar", vec![a]);
            let ins = |a: TypeExpr| ta("InputStream", vec![a]);
            let outs = |a: TypeExpr| ta("OutputStream", vec![a]);
            let pair_ty = |a: TypeExpr, b: TypeExpr| ta("Tuple2", vec![a, b]);
            let unit = || tn("()");
            let mut add = |name: &str, vars: &[&str], params: Vec<TypeExpr>, ret: TypeExpr| {
                show_builtins.push(Decl::Foreign {
                    module: 0,
                    name: name.to_string(),
                    sig: forall(vars, fun(params, ret)),
                    body: ForeignBody::Host {
                        symbol: name.to_string(),
                    },
                    span: crate::error::Span::new(0, 0),
                });
            };
            add("stdout", &[], vec![], outs(tn("String")));
            add("stderr", &[], vec![], outs(tn("String")));
            add("stdin", &[], vec![], ins(tn("String")));
            add("__array_hole", &["a"], vec![], tn("a"));
            add("__io_enter", &["s"], vec![st("s")], st("s"));
            add(
                "__io_exit",
                &["s", "a"],
                vec![st("s"), tn("a")],
                ut2(st("s"), tn("a")),
            );
            add("__new_state", &["s"], vec![unit()], st("s"));
            add(
                "__close_state",
                &["s", "a"],
                vec![st("s"), tn("a")],
                tn("a"),
            );
            add(
                "__close_starray",
                &["s", "i", "e"],
                vec![st("s"), starray("s", tn("i"), tn("e"))],
                ta("Array", vec![tn("i"), tn("e")]),
            );
            add(
                "__new_st_ref",
                &["s", "a"],
                vec![tn("a"), st("s")],
                ut2(st("s"), stref("s", tn("a"))),
            );
            add(
                "__read_st_ref",
                &["s", "a"],
                vec![stref("s", tn("a")), st("s")],
                ut2(st("s"), tn("a")),
            );
            add(
                "__write_st_ref",
                &["s", "a"],
                vec![stref("s", tn("a")), tn("a"), st("s")],
                ut2(st("s"), unit()),
            );
            add(
                "__new_array_flat",
                &["s", "i", "e"],
                vec![pair_ty(tn("i"), tn("i")), tn("Int"), tn("e"), st("s")],
                ut2(st("s"), starray("s", tn("i"), tn("e"))),
            );
            add(
                "__read_array_flat",
                &["s", "i", "e"],
                vec![starray("s", tn("i"), tn("e")), tn("Int"), st("s")],
                ut2(st("s"), tn("e")),
            );
            add(
                "__write_array_flat",
                &["s", "i", "e"],
                vec![starray("s", tn("i"), tn("e")), tn("Int"), tn("e"), st("s")],
                ut2(st("s"), unit()),
            );
            add(
                "__get_array_bounds",
                &["s", "i", "e"],
                vec![starray("s", tn("i"), tn("e")), st("s")],
                ut2(st("s"), pair_ty(tn("i"), tn("i"))),
            );
            add(
                "__get_array_elems",
                &["s", "i", "e"],
                vec![starray("s", tn("i"), tn("e")), st("s")],
                ut2(st("s"), list(tn("e"))),
            );
            add(
                "__new_st_buffer",
                &["s", "e"],
                vec![tn("Int"), tn("e"), st("s")],
                ut2(st("s"), stbuf("s", tn("e"))),
            );
            add(
                "__buffer_fill_in_place",
                &["s", "e"],
                vec![tn("e"), stbuf("s", tn("e")), st("s")],
                ut2(st("s"), stbuf("s", tn("e"))),
            );
            add(
                "__new_tvar",
                &["s", "a"],
                vec![tn("a"), st("s")],
                ut2(st("s"), tvar(tn("a"))),
            );
            add(
                "__read_tvar",
                &["s", "a"],
                vec![tvar(tn("a")), st("s")],
                ut2(st("s"), tn("a")),
            );
            add(
                "__write_tvar",
                &["s", "a"],
                vec![tvar(tn("a")), tn("a"), st("s")],
                ut2(st("s"), unit()),
            );
            add(
                "__stm_retry",
                &["s", "a"],
                vec![st("s")],
                ut2(st("s"), tn("a")),
            );
            add("__stm_retry_flag", &["s"], vec![st("s")], tn("Bool"));
            add("__stm_write_mark", &["s"], vec![st("s")], tn("Int"));
            add(
                "__stm_clear_retry",
                &["s"],
                vec![tn("Int"), st("s")],
                st("s"),
            );
            add("__stm_begin_attempt", &["s"], vec![st("s")], st("s"));
            add(
                "__stm_end_attempt",
                &["s", "a"],
                vec![st("s"), tn("a")],
                maybe(tn("a")),
            );
            add(
                "__fork_io",
                &["s"],
                vec![io(unit()), st("s")],
                ut2(st("s"), unit()),
            );
            add(
                "__stream_new_input",
                &["s", "a"],
                vec![st("s")],
                ut2(st("s"), ins(tn("a"))),
            );
            add(
                "__stream_append",
                &["s", "a"],
                vec![tn("a"), ins(tn("a")), st("s")],
                ut2(st("s"), unit()),
            );
            add(
                "__stream_is_source",
                &["s", "a"],
                vec![ins(tn("a")), st("s")],
                tn("Bool"),
            );
            add(
                "__stream_is_sink",
                &["s", "a"],
                vec![outs(tn("a")), st("s")],
                tn("Bool"),
            );
            add(
                "__stream_has_pushback",
                &["s", "a"],
                vec![ins(tn("a")), st("s")],
                tn("Bool"),
            );
            add(
                "__stream_source_eof",
                &["s", "a"],
                vec![ins(tn("a")), st("s")],
                tn("Bool"),
            );
            add(
                "__stream_source_action",
                &["s", "a"],
                vec![ins(tn("a")), st("s")],
                ut2(st("s"), io(maybe(tn("a")))),
            );
            add(
                "__stream_source_result",
                &["s", "a"],
                vec![maybe(tn("a")), ins(tn("a")), st("s")],
                ut2(st("s"), maybe(tn("a"))),
            );
            add(
                "__stream_pop_pushback",
                &["s", "a"],
                vec![ins(tn("a")), st("s")],
                ut2(st("s"), tn("a")),
            );
            add(
                "__stream_read_direct",
                &["s", "a"],
                vec![ins(tn("a")), st("s")],
                ut2(st("s"), maybe(tn("a"))),
            );
            add(
                "__stream_at_end_direct",
                &["s", "a"],
                vec![ins(tn("a")), st("s")],
                ut2(st("s"), tn("Bool")),
            );
            add(
                "__stream_unread",
                &["s", "a"],
                vec![tn("a"), ins(tn("a")), st("s")],
                ut2(st("s"), unit()),
            );
            add(
                "__stream_write_direct",
                &["s", "a"],
                vec![maybe(tn("a")), outs(tn("a")), st("s")],
                ut2(st("s"), unit()),
            );
            add(
                "__stream_make_input",
                &["s", "a"],
                vec![io(maybe(tn("a"))), st("s")],
                ut2(st("s"), ins(tn("a"))),
            );
            add(
                "__stream_make_output",
                &["s", "a"],
                vec![fun(vec![maybe(tn("a"))], io(unit())), st("s")],
                ut2(st("s"), outs(tn("a"))),
            );
            add(
                "__stream_sink_handler",
                &["s", "a"],
                vec![outs(tn("a")), st("s")],
                ut2(st("s"), fun(vec![maybe(tn("a"))], io(unit()))),
            );
            add(
                "__stream_sink_closed",
                &["s", "a"],
                vec![outs(tn("a")), st("s")],
                tn("Bool"),
            );
            add(
                "__stream_sink_mark",
                &["s", "a"],
                vec![maybe(tn("a")), outs(tn("a")), st("s")],
                ut2(st("s"), unit()),
            );
        }
        Compiler {
            kinds,
            defs: Vec::new()
                .into_iter()
                .chain(show_builtins)
                // THE FLAT STORAGE PRIMITIVES (`arrayFromList`, `arrayBounds`,
                // `arrayIndexFlat`, `arrayUpdate`, `arrayAccum`,
                // `arrayFromAssocs`, `arraySeed`, …).
                //
                // They are `Compiler`'s DECLARATIONS because a `Decl::Builtin`
                // can only be assembled in Rust, and `Data.Array` — the Haskell
                // view over them — IMPORTS `Compiler` for them, exactly as a
                // library imports what it builds on. A program reaches the
                // LIBRARY through `import Data.Array`, never these.
                .chain(storage_builtins)
                .chain(buffer_ops_builtins)
                .collect(),
        }
    }
}
