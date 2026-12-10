//! The `Compiler` module: the language's own vocabulary, as DATA.
//!
//! `Tuple2`, `Maybe`, `List`, `Either`, the arity-only containers (`Set`, `Map`,
//! `Array`, `FixedBuffer`) and the 46 builtin signatures (`runST`, `newSTRef`,
//! …) are not declared by any source file — they ARE the compiler. This is where
//! they are stated, and [`Compiler::new`] returns them already assembled, so
//! nothing is seeded into an empty module afterwards.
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
            guards: vec![(None, body)],
            span: sp,
        }],
        span: sp,
    };
    // The tuple CONSTRUCTOR is `(,)` (Haskell 2010 §3.8); `Tuple2` is the
    // TYPE. Giving both the type's name made the registration loop skip the
    // constructor, so the VALUE form must use the ctor spelling.
    let tup2 = |a: Expr, b: Expr| ap(ap(var(&crate::types::ty::tuple_ctor_name(2)), a), b);
    let pair_pat = |x: &str, y: &str| {
        Pattern::Ctor(
            crate::types::ty::tuple_ctor_name(2),
            0,
            vec![Pattern::Var(x.to_string()), Pattern::Var(y.to_string())],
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

pub fn is_unlifted_primitive(name: &str) -> bool {
    // `State#` IS in this list, and for the ORIGINAL reason the list exists:
    // these are the names that live in the bottom module `RLC.prim` — GHC's
    // `ghc-prim:GHC.Prim`, which declares `State#`, `Int#`, `RealWorld` and
    // nothing that needs a module of its own. GHC agrees on all four:
    // `:info State#` and `:info RealWorld` both answer
    // `Defined in 'ghc-prim-0.12.0:GHC.Prim'`.
    matches!(
        name,
        "Int#" | "Double#" | "Char#" | "ByteArray#" | "State#" | "RealWorld"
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
                                ty: ValueTy::Con(list_sym, vec![ValueTy::Var(1)]),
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
        // The TUPLE family (Haskell 2010 §6.1.6): each arity is its own type
        // constructor, its fields are positional, and arity 2 answers `Tuple2`
        // exactly as `(a, b)` does. There are NO selectors — GHC answers
        // `Variable not in scope: first` for `first (1, 2)` (measured); `fst`
        // and `snd` are ordinary Prelude functions over a pattern, and a higher
        // arity's components are reached by matching.
        for arity in 2..=crate::types::ty::TUPLE_MAX_ARITY {
            let name = crate::types::ty::tuple_name(arity);
            let fields = (1..=arity)
                .map(|i| ConstructorField {
                    name: None,
                    ty: ValueTy::Var(i as u32),
                    strict: false,
                })
                .collect();
            // The TYPE is `Tuple2`; its CONSTRUCTOR is `(,)` (Haskell 2010
            // §3.8). They are separate names for the same reason `Maybe` and
            // `Just` are: a data type and its constructor are different
            // entities, and only a distinct spelling lets both live in the
            // name table. Giving the constructor the type's own name made the
            // registration loop skip it (`if c.name == *name { continue; }`),
            // so the tuple's constructor never existed and an application of it
            // carried no constructor identity.
            shapes.insert(
                name.clone(),
                DataInfo::Data(vec![ConstructorInfo {
                    name: crate::types::ty::tuple_ctor_name(arity),
                    fields,
                }]),
            );
        }
        shapes
    }

    /// The signatures this module declares, for the kind contract.
    ///
    /// The catalog is assembled in Rust, so it never passes the program-level
    /// kind walk; the environment holds it to the same contract through this.
    pub fn kind_signatures(&self) -> impl Iterator<Item = &crate::ast::TypeExpr> {
        self.kinds.iter().filter_map(|(_, k)| match k {
            NameKind::Signature(sig) => Some(sig),
            _ => None,
        })
    }

    /// Build the module's declarations against `names`.
    ///
    /// `names` must be the SAME interner the environment uses: a second table
    /// would make two `List`s that do not unify.
    pub fn new(names: &Interner) -> Compiler {
        let data_types = Compiler::shapes(names);
        // The builtin signatures: `runST` and friends are `forall`-typed
        // ordinary functions, not foreign declarations, so they are assembled
        // here as `TypeExpr`s.
        let mut out: Vec<(String, crate::ast::TypeExpr)> = Vec::new();
        out.push((
            "runST".to_string(),
            crate::ast::TypeExpr::TFunc(
                vec![crate::ast::TypeExpr::TForall(
                    vec!["s".to_string()],
                    Box::new(crate::ast::TypeExpr::TApp(
                        "ST".to_string(),
                        vec![
                            crate::ast::TypeExpr::TName("s".into()),
                            crate::ast::TypeExpr::TName("a".into()),
                        ],
                    )),
                )],
                Box::new(crate::ast::TypeExpr::TName("a".into())),
            ),
        ));
        // STM: `atomically :: STM a -> IO a` and `retry :: STM a`.
        //
        // Note the ABSENCE of a phantom region parameter, unlike `STRef s a`.
        // That is not an oversight — GHC's signatures are
        //   atomically :: STM a -> IO a
        //   data TVar a
        // with no `s` anywhere: a `TVar` is shared between threads by design, so
        // there is no region to isolate it to. What keeps STM safe is that
        // `readTVar`/`writeTVar` exist ONLY inside `STM`, and `atomically` is the
        // only door out.
        let forall_a = |inner: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TForall(vec!["a".to_string()], Box::new(inner))
        };
        let stm =
            |args: Vec<crate::ast::TypeExpr>| crate::ast::TypeExpr::TApp("STM".to_string(), args);
        let io =
            |args: Vec<crate::ast::TypeExpr>| crate::ast::TypeExpr::TApp("IO".to_string(), args);
        out.push((
            "atomically".to_string(),
            crate::ast::TypeExpr::TFunc(
                vec![stm(vec![crate::ast::TypeExpr::TName("a".into())])],
                Box::new(forall_a(io(vec![crate::ast::TypeExpr::TName("a".into())]))),
            ),
        ));
        // `retry` is a NULLARY signature: a bare reference is a zero-argument
        // call returning the result (`STM a`), matching GHC's `retry :: STM a`
        // written as a value.
        out.push((
            "retry".to_string(),
            // PROTOTYPE: a monomorphic `STM Unit`. The polymorphic
            // `forall a. STM a` needs the nullary-reference path in
            // `type_bare_ref` to look through `TForall`, which this prototype
            // does not change; `STM Unit` is enough to exercise `retry`.
            crate::ast::TypeExpr::TFunc(
                vec![],
                Box::new(stm(vec![crate::ast::TypeExpr::TName("Double".into())])),
            ),
        ));
        // `orElse :: STM a -> STM a -> STM a` — try the first, else the second.
        out.push((
            "orElse".to_string(),
            crate::ast::TypeExpr::TFunc(
                vec![
                    crate::ast::TypeExpr::TApp(
                        "STM".to_string(),
                        vec![crate::ast::TypeExpr::TName("Double".into())],
                    ),
                    crate::ast::TypeExpr::TApp(
                        "STM".to_string(),
                        vec![crate::ast::TypeExpr::TName("Double".into())],
                    ),
                ],
                Box::new(stm(vec![crate::ast::TypeExpr::TName("Double".into())])),
            ),
        ));
        // `smooth :: FixedBuffer Double -> Double -> Double -> FixedBuffer Double`.
        //
        // A CURRIED signature, not a ternary opcode: three arguments is sugar
        // over three applications, so `smooth x` and `smooth x 10.0` are
        // ordinary partial applications that yield functions. The sample rate
        // is the third PARAMETER — the smoother reads no ambient world state,
        // exactly as a Haskell function sees nothing but its arguments.
        out.push((
            "smooth".to_string(),
            crate::ast::TypeExpr::TFunc(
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
        ));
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
        // The SCALAR operand form (`bufferMul b 0.5`) is the same signature: a
        // `Double` argument is accepted by a Buffer parameter through the
        // broadcast rule `buffer_operand` applies (it fills a block with the
        // scalar), which is why the parameter type here is the buffer type
        // rather than a union.
        for op in ["bufferAdd", "bufferSub", "bufferMul", "bufferDiv"] {
            out.push((
                op.to_string(),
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
                    Box::new(crate::ast::TypeExpr::TApp(
                        "FixedBuffer".to_string(),
                        vec![crate::ast::TypeExpr::TName("Double".into())],
                    )),
                ),
            ));
        }
        // `forkIO :: IO () -> IO ()` — the action runs later, in its own region.
        out.push((
            "forkIO".to_string(),
            crate::ast::TypeExpr::TFunc(
                vec![io(vec![crate::ast::TypeExpr::TName("()".into())])],
                Box::new(io(vec![crate::ast::TypeExpr::TName("()".into())])),
            ),
        ));
        // STM primitives. The prototype is monomorphic in `Double` for the same
        // reason `retry` is: the nullary/polymorphic reference path would need
        // to look through `TForall`, which this step does not change.
        let tv = |n: &str| crate::ast::TypeExpr::TName(n.to_string());
        let tvty = crate::ast::TypeExpr::TApp("TVar".to_string(), vec![tv("Double")]);
        out.push((
            "newTVar".to_string(),
            crate::ast::TypeExpr::TFunc(vec![tv("Double")], Box::new(stm(vec![tvty.clone()]))),
        ));
        out.push((
            "readTVar".to_string(),
            crate::ast::TypeExpr::TFunc(vec![tvty.clone()], Box::new(stm(vec![tv("Double")]))),
        ));
        // `writeTVar :: TVar a -> a -> STM ()`. Returns UNIT, not the value:
        // GHC 9.10.3 measures `writeTVar t 42 >> readTVar t` as `42`, and the
        // bind's result comes from the READ — a non-unit write result would make
        // `do { writeTVar …; readTVar … }` type as the wrong payload.
        out.push((
            "writeTVar".to_string(),
            crate::ast::TypeExpr::TFunc(vec![tvty, tv("Double")], Box::new(stm(vec![tv("()")]))),
        ));
        // The ST cell primitives. Their signatures are `TForall`-bound over the
        // region phantom `s` (and the element type `a`): the ordinary
        // builtin-sig path instantiates each bound var to a fresh inference
        // variable, so a call inside `runST (\s -> …)` unifies that variable
        // with the enclosing region's `TyConVar` — that is what makes an
        // escaping `STRef s a` a compile-time error.
        //
        //   newSTRef    :: a -> ST s (STRef s a)
        //   readSTRef   :: STRef s a -> ST s a
        //   writeSTRef  :: STRef s a -> a -> ST s ()
        //   modifySTRef :: STRef s a -> (a -> a) -> ST s ()
        let st =
            |args: Vec<crate::ast::TypeExpr>| crate::ast::TypeExpr::TApp("ST".to_string(), args);
        let stref =
            |args: Vec<crate::ast::TypeExpr>| crate::ast::TypeExpr::TApp("STRef".to_string(), args);
        let tv = |n: &str| crate::ast::TypeExpr::TName(n.to_string());
        let forall_s = |inner: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TForall(vec!["s".to_string()], Box::new(inner))
        };
        out.push((
            "newSTRef".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "a".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![tv("a")],
                    Box::new(st(vec![tv("s"), stref(vec![tv("s"), tv("a")])])),
                )),
            ),
        ));
        out.push((
            "readSTRef".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "a".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![stref(vec![tv("s"), tv("a")])],
                    Box::new(st(vec![tv("s"), tv("a")])),
                )),
            ),
        ));
        out.push((
            "writeSTRef".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "a".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![stref(vec![tv("s"), tv("a")]), tv("a")],
                    Box::new(st(vec![tv("s"), tv("()")])),
                )),
            ),
        ));
        out.push((
            "modifySTRef".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "a".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![
                        stref(vec![tv("s"), tv("a")]),
                        crate::ast::TypeExpr::TFunc(vec![tv("a")], Box::new(tv("a"))),
                    ],
                    Box::new(st(vec![tv("s"), tv("()")])),
                )),
            ),
        ));
        // The STArray primitives. Flat, type-agnostic operations mirroring the
        // STRef family: every flat size and offset is computed by the LANGUAGE
        // (the `Ix` class lands in a later task), so there is no `Ix i =>`
        // constraint and no range math in the interpreter. `s` is quantified in
        // result position exactly like the STRef signatures, which links each
        // operation to the enclosing `runST` region's phantom — that is what
        // makes an escaping `STArray s i e` a compile-time error.
        //
        //   newArrayFlat    :: Tuple2 i i -> Int -> e -> ST s (STArray s i e)
        //   readArrayFlat   :: STArray s i e -> Int -> ST s e
        //   writeArrayFlat  :: STArray s i e -> Int -> e -> ST s ()
        //   modifyArrayFlat :: STArray s i e -> Int -> (e -> e) -> ST s ()
        //   getBounds       :: STArray s i e -> ST s (Tuple2 i i)
        //   getElems        :: STArray s i e -> ST s (List e)
        let starray = |args: Vec<crate::ast::TypeExpr>| {
            crate::ast::TypeExpr::TApp("STArray".to_string(), args)
        };
        let pair_of = |args: Vec<crate::ast::TypeExpr>| {
            crate::ast::TypeExpr::TApp("Tuple2".to_string(), args)
        };
        let list_of = |arg: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TApp(crate::types::ty::LIST_TY.to_string(), vec![arg])
        };
        let arr_ie = || crate::ast::TypeExpr::TApp("Array".to_string(), vec![tv("i"), tv("e")]);
        let sa_ie = || starray(vec![tv("s"), tv("i"), tv("e")]);
        out.push((
            "newArrayFlat".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "e".to_string(), "i".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![pair_of(vec![tv("i"), tv("i")]), tv("Int"), tv("e")],
                    Box::new(st(vec![tv("s"), sa_ie()])),
                )),
            ),
        ));
        out.push((
            "readArrayFlat".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "e".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![sa_ie(), tv("Int")],
                    Box::new(st(vec![tv("s"), tv("e")])),
                )),
            ),
        ));
        out.push((
            "writeArrayFlat".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "e".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![sa_ie(), tv("Int"), tv("e")],
                    Box::new(st(vec![tv("s"), tv("()")])),
                )),
            ),
        ));
        out.push((
            "modifyArrayFlat".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "e".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![
                        sa_ie(),
                        tv("Int"),
                        crate::ast::TypeExpr::TFunc(vec![tv("e")], Box::new(tv("e"))),
                    ],
                    Box::new(st(vec![tv("s"), tv("()")])),
                )),
            ),
        ));
        out.push((
            "getBounds".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "i".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![sa_ie()],
                    Box::new(st(vec![tv("s"), pair_of(vec![tv("i"), tv("i")])])),
                )),
            ),
        ));
        out.push((
            "getElems".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "e".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![sa_ie()],
                    Box::new(st(vec![tv("s"), list_of(tv("e"))])),
                )),
            ),
        ));
        // `newArrayFromListFlat` — the strict `newListArray` allocation:
        //
        //   newArrayFromListFlat :: Tuple2 i i -> Int -> List e -> ST s (STArray s i e)
        //
        // The `Int` is the language-computed `rangeSize`; the interpreter
        // compares it with the list length and faults on a mismatch.
        out.push((
            "newArrayFromListFlat".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "e".to_string(), "i".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![pair_of(vec![tv("i"), tv("i")]), tv("Int"), list_of(tv("e"))],
                    Box::new(st(vec![tv("s"), sa_ie()])),
                )),
            ),
        ));
        // `runSTArray` — the freeze. Its signature is the rank-N shape of
        // `runST` with the region's payload pinned to an `STArray`:
        //
        //   runSTArray :: (forall s. ST s (STArray s i e)) -> Array i e
        //
        // The region phantom is quantified in the ARGUMENT (like `runST`), so
        // the body's `s` cannot escape into `Array i e`. The rank-2 application
        // itself lives in `infer_apply_impl` (mirroring `runST`); this entry is
        // the signature of record and the shape the application detects.
        out.push((
            "runSTArray".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "i".to_string(), "e".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![crate::ast::TypeExpr::TForall(
                        vec!["s".to_string()],
                        Box::new(st(vec![tv("s"), sa_ie()])),
                    )],
                    Box::new(arr_ie()),
                )),
            ),
        ));
        // ---- STBuffer: a mutable BLOCK in an ST region ----
        //
        //   newBuffer         :: Int -> e -> ST s (STBuffer s e)
        //   bufferFillInPlace :: e -> STBuffer s e -> ST s (STBuffer s e)
        // The result names the SAME `STBuffer` these operations mutate: the
        // block is the operand's own page, so `f a b` updates `a` and hands it
        // back — the in-place rule the whole design rests on.
        let sbuf = |args: Vec<crate::ast::TypeExpr>| {
            crate::ast::TypeExpr::TApp("STBuffer".to_string(), args)
        };
        let sb_e = || sbuf(vec![tv("s"), tv("e")]);
        out.push((
            "newBuffer".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "e".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![tv("Int"), tv("e")],
                    Box::new(st(vec![tv("s"), sb_e()])),
                )),
            ),
        ));
        out.push((
            "bufferFillInPlace".to_string(),
            crate::ast::TypeExpr::TForall(
                vec!["s".to_string(), "e".to_string()],
                Box::new(crate::ast::TypeExpr::TFunc(
                    vec![tv("e"), sb_e()],
                    Box::new(st(vec![tv("s"), sb_e()])),
                )),
            ),
        ));
        // IO / io-streams primitives. `IO` is the state-threading monad
        // declared in `PRELUDE` (`IO a = { unIO: World -> Tuple2 World a }`);
        // `()` is `Con("()", [])` (`TName "()"` resolves to it in
        // `type_expr_to_vty`). The element type of a memory stream is generic,
        // so each polymorphic signature is a `TForall`: the ordinary
        // builtin-sig path instantiates the binder once per call site (Task 1),
        // keeping the input/output element types linked.
        //
        //   fromList        :: List a -> IO (InputStream a)
        //   toList          :: InputStream a -> IO (List a)
        //   write           :: Maybe a -> OutputStream a -> IO ()
        //   read            :: InputStream a -> IO (Maybe a)
        //   atEnd           :: InputStream a -> IO Bool
        //   unread          :: a -> InputStream a -> IO ()
        //   connect         :: InputStream a -> OutputStream a -> IO ()
        //   makeInputStream :: IO (Maybe a) -> IO (InputStream a)
        //   makeOutputStream:: (Maybe a -> IO ()) -> IO (OutputStream a)
        //   stdout          :: OutputStream String
        //   stderr          :: OutputStream String
        //   stdin           :: InputStream String
        //   show_double      :: Double -> String
        //   show_int        :: Int -> String
        //   show_integer    :: Integer -> String
        //   show_bool       :: Bool -> String
        let forall_a = |inner: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TForall(vec!["a".to_string()], Box::new(inner))
        };
        let forall_i = |inner: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TForall(vec!["i".to_string()], Box::new(inner))
        };
        let io =
            |inner: crate::ast::TypeExpr| crate::ast::TypeExpr::TApp("IO".to_string(), vec![inner]);
        let stream = |name: &str, arg: crate::ast::TypeExpr| {
            crate::ast::TypeExpr::TApp(name.to_string(), vec![arg])
        };
        out.push((
            "fromList".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![crate::ast::TypeExpr::TApp(
                    crate::types::ty::LIST_TY.to_string(),
                    vec![tv("a")],
                )],
                Box::new(io(stream("InputStream", tv("a")))),
            )),
        ));
        // `readAll`, NOT `toList` — see `ir::effect_op_of` for the measurement.
        out.push((
            "readAll".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![stream("InputStream", tv("a"))],
                Box::new(io(crate::ast::TypeExpr::TApp(
                    crate::types::ty::LIST_TY.to_string(),
                    vec![tv("a")],
                ))),
            )),
        ));
        out.push((
            "write".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![
                    crate::ast::TypeExpr::TApp("Maybe".to_string(), vec![tv("a")]),
                    stream("OutputStream", tv("a")),
                ],
                Box::new(io(tv("()"))),
            )),
        ));
        out.push((
            "stdout".to_string(),
            crate::ast::TypeExpr::TFunc(vec![], Box::new(stream("OutputStream", tv("String")))),
        ));
        out.push((
            "stderr".to_string(),
            crate::ast::TypeExpr::TFunc(vec![], Box::new(stream("OutputStream", tv("String")))),
        ));
        // The console input: line-oriented `String` text (rill has no
        // `ByteString`), realized against the runner's injected console lines.
        out.push((
            "stdin".to_string(),
            crate::ast::TypeExpr::TFunc(vec![], Box::new(stream("InputStream", tv("String")))),
        ));
        out.push((
            "read".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![stream("InputStream", tv("a"))],
                Box::new(io(crate::ast::TypeExpr::TApp(
                    "Maybe".to_string(),
                    vec![tv("a")],
                ))),
            )),
        ));
        out.push((
            "atEnd".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![stream("InputStream", tv("a"))],
                Box::new(io(tv("Bool"))),
            )),
        ));
        out.push((
            "unread".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![tv("a"), stream("InputStream", tv("a"))],
                Box::new(io(tv("()"))),
            )),
        ));
        out.push((
            "connect".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![
                    stream("InputStream", tv("a")),
                    stream("OutputStream", tv("a")),
                ],
                Box::new(io(tv("()"))),
            )),
        ));
        out.push((
            "makeInputStream".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![io(crate::ast::TypeExpr::TApp(
                    "Maybe".to_string(),
                    vec![tv("a")],
                ))],
                Box::new(io(stream("InputStream", tv("a")))),
            )),
        ));
        out.push((
            "makeOutputStream".to_string(),
            forall_a(crate::ast::TypeExpr::TFunc(
                vec![crate::ast::TypeExpr::TFunc(
                    vec![crate::ast::TypeExpr::TApp(
                        "Maybe".to_string(),
                        vec![tv("a")],
                    )],
                    Box::new(io(tv("()"))),
                )],
                Box::new(io(stream("OutputStream", tv("a")))),
            )),
        ));
        // `%` and `gcd` are NOT builtin_sigs entries: both are ordinary,
        // SHADOWABLE Haskell 2010 Prelude bindings, so each is a PRELUDE
        // DEFINITION over a reserved kernel (`__ratio_percent`, `__gcd`). A
        // `builtin_sigs` entry would have reserved the spelling, which H2010
        // does not allow (`(%)` and `gcd` are functions, not keywords).
        // `__ratio_percent` is deliberately NOT a `builtin_sigs` entry. Its
        // signature is the same `Integer -> Integer -> Ratio Integer`, but its
        // resolution must be by RESERVED SPELLING ahead of every
        // definition-site arm (see `ir::RATIO_PERCENT_PRIMITIVE`), which is
        // what makes the `Ratio` arithmetic un-interceptable. A `builtin_sigs`
        // entry resolves AFTER the definition-site arms, so a program's own
        // `__ratio_percent` would have answered an instance body's
        // normalisation — MEASURED: `a / b` gave `7/1`.
        // Immutable array storage primitives: the flat, type-agnostic surface
        // (design §Storage primitives, immutable list). Every INDEX computation
        // lives in the interpreter for the two prelude shapes (`Int`,
        // `Tuple2 Int Int`), resolved against the STORED bounds of the array; the
        // language's `Ix` instances stay for READS (`checkedOffset`, `index`)
        // and for user-defined index types over the read surface. These
        // signatures are deliberately UNCONSTRAINED — no `Ix i =>` context and
        // no range math in the interpreter. They are polymorphic over the index
        // type `i` and the element type `e`, bound with an explicit `TForall` so
        // the ordinary builtin-sig path instantiates one fresh variable per
        // call site (keeping the argument and result types linked).
        //
        //   arrayFromList  :: Tuple2 i i -> List e -> Array i e
        //   arrayBounds    :: Array i e -> Tuple2 i i
        //   arrayElems     :: Array i e -> List e
        //   arrayIndexFlat :: Array i e -> Int -> e
        //   arrayUpdate    :: Array i e -> List (Tuple2 i e) -> Array i e
        //   arrayAccum     :: Array i e -> (e -> e -> e) -> List (Tuple2 i e)
        //                     -> Array i e
        //
        //   arrayFromAssocs :: Tuple2 i i -> List (Tuple2 i e) -> Array i e
        //   arraySeed       :: Tuple2 i i -> e -> Array i e
        //
        // The tuple is spelled `Tuple2`, the name the registry knows: `Tuple2` is
        // not a type in this language (Haskell 2010 §6.3 declares no `Tuple2`),
        // and `pair` below builds `Tuple2`. These lines used the old spelling
        // and disagreed with the code they document.
        //
        // `arrayBounds` deliberately does NOT mention the element type in its
        // result: bounds carry no element, so `Array i e -> Tuple2 i i` is the
        // whole truth.
        // Construction and update associations (`arrayFromAssocs`,
        // `arrayUpdate`, `arrayAccum`) are INDEX-TYPED — the interpreter
        // resolves each one against the bounds shape shared by every arm
        // (`array_shape`/`ArrayShape::offset`), reproducing the prelude `Ix`
        // instances for the two supported shapes. Reads stay language-side:
        // `checkedOffset`/`index` go through `arrayIndexFlat` with a flat
        // offset computed by the `Ix` instances.
        // The accumulator of `arrayAccum` is written CURRIED (`e -> e -> e`
        // right-associates to `e -> (e -> e)`), matching the language's
        // representation of a binary closure as a nest of unary lambdas.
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
        // `List (Tuple2 i e)`: the index-typed (cell, value) association list.
        let assocs_ie = || list(pair(vec![tv("i"), tv("e")]));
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
                    vec![arr_ie(), assocs_ie()],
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
                        assocs_ie(),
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
                "listRange",
                forall_i(crate::ast::TypeExpr::TFunc(
                    vec![pair(vec![tv("i"), tv("i")])],
                    Box::new(list(tv("i"))),
                )),
            ),
            (
                "arrayFromListChecked",
                forall_ie(crate::ast::TypeExpr::TFunc(
                    vec![pair(vec![tv("i"), tv("i")]), tv("Int"), list(tv("e"))],
                    Box::new(arr_ie()),
                )),
            ),
        ] {
            let op = crate::ir::ValueBuiltinOp::of_name(name)
                .unwrap_or_else(|| panic!("storage primitive `{name}` must have a ValueBuiltinOp"));
            storage_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig,
                op,
                span: crate::error::Span::new(0, 0),
            });
        }

        // Turn the vocabulary into KINDS, once, here.
        let scalars = scalar_kinds(names);
        let mut kinds: Vec<(String, NameKind)> =
            Vec::with_capacity(BUILTIN_CTOR_KINDS.len() + out.len() + scalars.len());
        for (name, kind) in scalars {
            kinds.push((name, kind));
        }
        // The tuple family above arity 2 is generated (see
        // `TypeEnv::tuple_ctor_kinds`), not listed in `BUILTIN_CTOR_KINDS`.
        let tuple_extras = crate::types::ty::tuple_ctor_kinds().collect::<Vec<_>>();
        for (name, arity) in BUILTIN_CTOR_KINDS
            .iter()
            .map(|(n, a)| ((*n).to_string(), *a))
            .chain(tuple_extras)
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
        for (name, sig) in out {
            kinds.push((name, NameKind::Signature(sig)));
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
                    Box::new(crate::ast::TypeExpr::TApp(
                        "Tuple2".to_string(),
                        vec![
                            crate::ast::TypeExpr::TApp(
                                "State#".to_string(),
                                vec![crate::ast::TypeExpr::TName("s".to_string())],
                            ),
                            crate::ast::TypeExpr::TName("a".to_string()),
                        ],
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
                        Box::new(crate::ast::TypeExpr::TApp(
                            "Tuple2".to_string(),
                            vec![
                                crate::ast::TypeExpr::TApp(
                                    "State#".to_string(),
                                    vec![crate::ast::TypeExpr::TName("World".to_string())],
                                ),
                                crate::ast::TypeExpr::TName("a".to_string()),
                            ],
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
        // `show_list_render` is a `fold` + `__concat_string` and is measured to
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
        for (name, op, from) in [
            (
                "__show_int",
                crate::ir::ValueBuiltinOp::ShowInt,
                int_ty.clone(),
            ),
            (
                "__show_integer",
                crate::ir::ValueBuiltinOp::ShowInteger,
                integer_ty.clone(),
            ),
            (
                "__show_double",
                crate::ir::ValueBuiltinOp::ShowDouble,
                double_ty.clone(),
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![from], Box::new(string_ty.clone())),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        // ---- The COLLECTION primitives, as `Decl::Builtin` declarations ----
        //
        // Each of these was previously a NAME in a hand-written table, and its
        // TYPE lived somewhere else entirely:
        //   * `length`/`head`/`tail`/`map`/`foldl`/`filter`/`cons`/`concat_*` had
        //     NO signature at all — their types were the 444-line
        //     `infer_collection_call` plus `ValueBuiltinOp::arity()`;
        //   * the array primitives had a `NameKind::Signature` entry AND were
        //     matched again by name in `ValueBuiltinOp::of_name` and
        //     `Lowerer::value_builtin`.
        // A declaration states both facts ONCE: `length : List a -> Int` is the
        // whole of `length`'s typing, checked by the same rule a user definition
        // uses, so a `Double` operand is rejected because `Double` does not
        // unify with `List a` — not because a table compared a string.
        //
        // The signatures are the REPORT's (Haskell 2010 §9.1 `PreludeList`),
        // which types every one of these over LIST and nothing else. `foldl` is
        // the report's name for the left fold; the old spelling `fold` is not in
        // the report and collides with `Foldable`'s `fold :: Monoid m => t m -> m`
        // in GHC, so it is gone.
        let a = || tv("a");
        let b = || tv("b");
        let list = |t: crate::ast::TypeExpr| list_of(t);
        let int_ty2 = || crate::ast::TypeExpr::TName("Int".to_string());
        let bool_ty2 = || crate::ast::TypeExpr::TName("Bool".to_string());
        let mut collection_builtins: Vec<crate::ast::Decl> = Vec::new();
        let mut push_builtin = |name: &str, sig: crate::ast::TypeExpr, op| {
            collection_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig,
                op,
                span: crate::error::Span::new(0, 0),
            });
        };
        // `cons`/`head`/`tail`/`map`/`fold`/`filter`/`concatMap`/
        // `__append_list`/`__concat_string` used to live ONLY in two Rust tables
        // (`ValueBuiltinOp::of_name` for the operation and
        // `infer_collection_call` for the type), with NO declaration. MEASURED
        // consequence: `TypeEnv::resolve("map", Value, prelude)` was `Unknown`,
        // so `qualify_refs` could not attach an owner to a `map` inside an
        // inlined body, and every such body had to fall back on whichever
        // module happened to be compiling.
        //
        // A declaration states the type ONCE and puts the name under §5.2 like
        // every other primitive. The shapes are GHC's (§9.1 `PreludeList`),
        // which is the report's, so nothing here is invented.
        //
        // `foldl` IS the report's `foldl` (measured: the accumulator is the
        // closure's first parameter and the starting value the second argument,
        // so `foldl f z [x,y]` is `f (f z x) y`). Its §9.1 signature is
        // `(a -> b -> a) -> a -> [b] -> a`, which is what the entry below
        // states.
        //
        // `(:)` IS the list constructor (§3.7, §4.1.3), so its declared name is
        // the operator itself — the Report gives it no other spelling. Its
        // signature is `a -> List a -> List a`; `__append_list`/`__concat_string`
        // are the two monomorphic spellings of `(++)` (the second over `String`).
        for (name, sig) in [
            // `head : List a -> Maybe a`. NOT §9.1's `[a] -> a`: this language
            // has no partial function that faults, so an empty list is the
            // `Nothing` case rather than an error. The interpreter's own arm
            // states the same thing (`ValueTy::Con("Maybe", [elem])`).
            (
                "head",
                crate::ast::TypeExpr::TFunc(
                    vec![list(a())],
                    Box::new(crate::ast::TypeExpr::TApp("Maybe".to_string(), vec![a()])),
                ),
            ),
            (
                "tail",
                crate::ast::TypeExpr::TFunc(vec![list(a())], Box::new(list(a()))),
            ),
            (
                "map",
                crate::ast::TypeExpr::TFunc(
                    vec![
                        crate::ast::TypeExpr::TFunc(vec![a()], Box::new(b())),
                        list(a()),
                    ],
                    Box::new(list(b())),
                ),
            ),
            (
                "filter",
                crate::ast::TypeExpr::TFunc(
                    vec![
                        crate::ast::TypeExpr::TFunc(vec![a()], Box::new(bool_ty2())),
                        list(a()),
                    ],
                    Box::new(list(a())),
                ),
            ),
            // `foldl : (b -> a -> b) -> b -> List a -> b` — §9.1's signature
            // verbatim, with the accumulator as the closure's FIRST parameter
            // and the starting value as the SECOND argument.
            (
                "foldl",
                crate::ast::TypeExpr::TFunc(
                    vec![
                        crate::ast::TypeExpr::TFunc(vec![b(), a()], Box::new(b())),
                        b(),
                        list(a()),
                    ],
                    Box::new(b()),
                ),
            ),
        ] {
            let op = crate::ir::ValueBuiltinOp::of_name(name)
                .expect("every declared collection op has a ValueBuiltinOp");
            push_builtin(name, sig, op);
        }
        // `String` IS `[Char]` (§6.1.2), so the string concatenation is
        // `[Char] -> [Char] -> [Char]`.
        // `concatMap :: (a -> [b]) -> [a] -> [b]` (§9.1).
        push_builtin(
            "concatMap",
            crate::ast::TypeExpr::TFunc(
                vec![
                    crate::ast::TypeExpr::TFunc(vec![a()], Box::new(list(b()))),
                    list(a()),
                ],
                Box::new(list(b())),
            ),
            crate::ir::ValueBuiltinOp::ConcatMap,
        );
        // `(++) :: [a] -> [a] -> [a]` (§9.1).
        push_builtin(
            "__append_list",
            crate::ast::TypeExpr::TFunc(vec![list(a()), list(a())], Box::new(list(a()))),
            crate::ir::ValueBuiltinOp::AppendList,
        );
        // `__concat_string : [Char] -> [Char] -> [Char]`. `String` IS `[Char]`
        // (§6.1.2), so this is the SAME type as `__append_list`'s at `a = Char`;
        // it exists as its own name because the interpreter joins two strings
        // without building a list spine.
        push_builtin(
            "__concat_string",
            crate::ast::TypeExpr::TFunc(
                vec![
                    list(crate::ast::TypeExpr::TName("Char".to_string())),
                    list(crate::ast::TypeExpr::TName("Char".to_string())),
                ],
                Box::new(list(crate::ast::TypeExpr::TName("Char".to_string()))),
            ),
            crate::ir::ValueBuiltinOp::ConcatString,
        );
        // NO `length` HERE. §9.1 gives `length :: [a] -> Int`, but the modern
        // `Prelude` — which this project follows for the LIBRARY surface —
        // re-exports `Data.Foldable`'s `length :: Foldable t => t a -> Int`
        // (MEASURED: GHC 9.10.3 answers `length (Just 3)`). A list-only builtin
        // named `length` would SHADOW the class method, so the name belongs to
        // `Data.Foldable` and the `Length` OPERATION stays reachable through it.
        let _ = int_ty2;

        // NO `__show_bool`, `__show_char`, `__show_string` or `__show_list`.
        // All four are EXPRESSIBLE, and the prelude writes them:
        //   * a `Bool` is its constructor spelling (§6.3.3's derived `show`);
        //   * a character's rendering is a `case` over the §2.6 escape table,
        //     with `e : []` for the ordinary case;
        //   * the list structure is the class default `showList`, a `fold` +
        //     `__concat_string` that already produces `[1.0,2.0]`.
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
        for (name, params, ret, op) in [
            (
                "__gcd",
                vec![integer_t(), integer_t()],
                integer_t(),
                crate::ir::ValueBuiltinOp::Gcd,
            ),
            (
                "__integer_tag",
                vec![integer_t()],
                int_t(),
                crate::ir::ValueBuiltinOp::IntegerTag,
            ),
            (
                "__integer_magnitude_bytes",
                vec![integer_t()],
                int_t(),
                crate::ir::ValueBuiltinOp::IntegerMagnitudeBytes,
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(params, Box::new(ret)),
                op,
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
        for (name, op, ty) in [
            (
                "__negate_int",
                crate::ir::ValueBuiltinOp::NegateInt,
                int_t(),
            ),
            (
                "__negate_integer",
                crate::ir::ValueBuiltinOp::NegateInteger,
                integer_t(),
            ),
            (
                "__negate_double",
                crate::ir::ValueBuiltinOp::NegateDouble,
                crate::ast::TypeExpr::TName("Double".to_string()),
            ),
            ("__abs_int", crate::ir::ValueBuiltinOp::AbsInt, int_t()),
            (
                "__abs_integer",
                crate::ir::ValueBuiltinOp::AbsInteger,
                integer_t(),
            ),
            (
                "__abs_double",
                crate::ir::ValueBuiltinOp::AbsDouble,
                crate::ast::TypeExpr::TName("Double".to_string()),
            ),
            (
                "__signum_int",
                crate::ir::ValueBuiltinOp::SignumInt,
                int_t(),
            ),
            (
                "__signum_integer",
                crate::ir::ValueBuiltinOp::SignumInteger,
                integer_t(),
            ),
            (
                "__signum_double",
                crate::ir::ValueBuiltinOp::SignumDouble,
                crate::ast::TypeExpr::TName("Double".to_string()),
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty.clone()], Box::new(ty)),
                op,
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
        for (name, op, ty) in [
            ("__lt_int", crate::ir::ValueBuiltinOp::LtInt, int_t()),
            ("__eq_int", crate::ir::ValueBuiltinOp::EqInt, int_t()),
            (
                "__lt_integer",
                crate::ir::ValueBuiltinOp::LtInteger,
                integer_t(),
            ),
            (
                "__eq_integer",
                crate::ir::ValueBuiltinOp::EqInteger,
                integer_t(),
            ),
            (
                "__lt_double",
                crate::ir::ValueBuiltinOp::LtDouble,
                crate::ast::TypeExpr::TName("Double".to_string()),
            ),
            (
                "__eq_double",
                crate::ir::ValueBuiltinOp::EqDouble,
                crate::ast::TypeExpr::TName("Double".to_string()),
            ),
            (
                "__lt_char",
                crate::ir::ValueBuiltinOp::LtChar,
                crate::ast::TypeExpr::TName("Char".to_string()),
            ),
            (
                "__eq_char",
                crate::ir::ValueBuiltinOp::EqChar,
                crate::ast::TypeExpr::TName("Char".to_string()),
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(
                    vec![ty.clone(), ty.clone()],
                    Box::new(crate::ast::TypeExpr::TName("Bool".to_string())),
                ),
                op,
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
        for (name, op, ty) in [
            ("__quot_int", crate::ir::ValueBuiltinOp::QuotInt, int_t()),
            ("__rem_int", crate::ir::ValueBuiltinOp::RemInt, int_t()),
            ("__div_int", crate::ir::ValueBuiltinOp::DivInt, int_t()),
            ("__mod_int", crate::ir::ValueBuiltinOp::ModInt, int_t()),
            (
                "__quot_integer",
                crate::ir::ValueBuiltinOp::QuotInteger,
                integer_t(),
            ),
            (
                "__rem_integer",
                crate::ir::ValueBuiltinOp::RemInteger,
                integer_t(),
            ),
            (
                "__div_integer",
                crate::ir::ValueBuiltinOp::DivInteger,
                integer_t(),
            ),
            (
                "__mod_integer",
                crate::ir::ValueBuiltinOp::ModInteger,
                integer_t(),
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty.clone(), ty.clone()], Box::new(ty)),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        // `toInteger :: a -> Integer` at the two `Integral` types. One per
        // SOURCE type, because the argument's representation is what the
        // operation has to decode.
        for (name, op, ty) in [
            (
                "__to_integer_int",
                crate::ir::ValueBuiltinOp::ToIntegerInt,
                int_t(),
            ),
            (
                "__to_integer_integer",
                crate::ir::ValueBuiltinOp::ToIntegerInteger,
                integer_t(),
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty], Box::new(integer_t())),
                op,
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
        for (name, op, method) in [
            (
                "__negate_buffer",
                crate::ir::ValueBuiltinOp::NegateBuffer,
                "FixedBuffer",
            ),
            (
                "__abs_buffer",
                crate::ir::ValueBuiltinOp::AbsBuffer,
                "FixedBuffer",
            ),
            (
                "__signum_buffer",
                crate::ir::ValueBuiltinOp::SignumBuffer,
                "FixedBuffer",
            ),
        ] {
            let elem = crate::ast::TypeExpr::TName("a".to_string());
            let block = crate::ast::TypeExpr::TApp(method.to_string(), vec![elem]);
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TForall(
                    vec!["a".to_string()],
                    Box::new(crate::ast::TypeExpr::TFunc(
                        vec![block.clone()],
                        Box::new(block),
                    )),
                ),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        let double_t = || crate::ast::TypeExpr::TName("Double".to_string());
        let ratio_t = || crate::ast::TypeExpr::TApp("Ratio".to_string(), vec![integer_t()]);
        // The BUFFER family: one declaration per operation, because the element
        // type is a variable in `instance Num a => Num (FixedBuffer a)`.
        for (name, op) in [
            ("__add_buffer", crate::ir::ValueBuiltinOp::AddBuffer),
            ("__sub_buffer", crate::ir::ValueBuiltinOp::SubBuffer),
            ("__mul_buffer", crate::ir::ValueBuiltinOp::MulBuffer),
            ("__div_buffer", crate::ir::ValueBuiltinOp::DivBuffer),
        ] {
            let elem = crate::ast::TypeExpr::TName("a".to_string());
            let block = crate::ast::TypeExpr::TApp("FixedBuffer".to_string(), vec![elem]);
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TForall(
                    vec!["a".to_string()],
                    Box::new(crate::ast::TypeExpr::TFunc(
                        vec![block.clone(), block.clone()],
                        Box::new(block),
                    )),
                ),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        for (name, op) in [
            (
                "__from_integer_buffer",
                crate::ir::ValueBuiltinOp::FromIntegerBuffer,
            ),
            (
                "__from_rational_buffer",
                crate::ir::ValueBuiltinOp::FromRationalBuffer,
            ),
        ] {
            let elem = crate::ast::TypeExpr::TName("a".to_string());
            let block = crate::ast::TypeExpr::TApp("FixedBuffer".to_string(), vec![elem]);
            let arg = if name.contains("rational") {
                ratio_t()
            } else {
                integer_t()
            };
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TForall(
                    vec!["a".to_string()],
                    Box::new(crate::ast::TypeExpr::TFunc(vec![arg], Box::new(block))),
                ),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        // The conversions, one per TARGET track. `fromInteger :: Integer -> a`
        // (§6.4.1) and `fromRational :: Rational -> a` (§6.4.4) both take their
        // argument on ONE track and build the instance's — so the target is the
        // declaration's business, never a runtime guess.
        for (name, op, arg, ret) in [
            (
                "__from_integer_int",
                crate::ir::ValueBuiltinOp::FromIntegerInt,
                integer_t(),
                int_t(),
            ),
            (
                "__from_integer_integer",
                crate::ir::ValueBuiltinOp::FromIntegerInteger,
                integer_t(),
                integer_t(),
            ),
            (
                "__from_integer_double",
                crate::ir::ValueBuiltinOp::FromIntegerDouble,
                integer_t(),
                double_t(),
            ),
            (
                "__from_rational_double",
                crate::ir::ValueBuiltinOp::FromRationalDouble,
                ratio_t(),
                double_t(),
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![arg], Box::new(ret)),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        // The BINARY ring operations, one per type — the BODIES of `Num`'s
        // methods. `Int` and `Integer` are the same runtime shape, so the
        // declaration is what names the track; `(/)` exists only for `Double`
        // because §6.4.4 gives `Fractional` no integral instance.
        let ratio_t = || crate::ast::TypeExpr::TApp("Ratio".to_string(), vec![integer_t()]);
        for (name, op, ty) in [
            ("__add_int", crate::ir::ValueBuiltinOp::AddInt, int_t()),
            ("__sub_int", crate::ir::ValueBuiltinOp::SubInt, int_t()),
            ("__mul_int", crate::ir::ValueBuiltinOp::MulInt, int_t()),
            (
                "__add_integer",
                crate::ir::ValueBuiltinOp::AddInteger,
                integer_t(),
            ),
            (
                "__sub_integer",
                crate::ir::ValueBuiltinOp::SubInteger,
                integer_t(),
            ),
            (
                "__mul_integer",
                crate::ir::ValueBuiltinOp::MulInteger,
                integer_t(),
            ),
            (
                "__add_double",
                crate::ir::ValueBuiltinOp::AddDouble,
                double_t(),
            ),
            (
                "__sub_double",
                crate::ir::ValueBuiltinOp::SubDouble,
                double_t(),
            ),
            (
                "__mul_double",
                crate::ir::ValueBuiltinOp::MulDouble,
                double_t(),
            ),
            (
                "__div_double",
                crate::ir::ValueBuiltinOp::DivDouble,
                double_t(),
            ),
        ] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty.clone(), ty.clone()], Box::new(ty)),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        // `recip` (`Fractional`), one per type for the same reason as the `Num`
        // unaries: the DECLARATION fixes the result type, which is `Double` for
        // a scalar and the block itself for a buffer.
        for (name, op, ty) in [(
            "__recip_double",
            crate::ir::ValueBuiltinOp::RecipDouble,
            crate::ast::TypeExpr::TName("Double".to_string()),
        )] {
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TFunc(vec![ty.clone()], Box::new(ty)),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        for (name, op) in [("__recip_buffer", crate::ir::ValueBuiltinOp::RecipBuffer)] {
            let elem = crate::ast::TypeExpr::TName("a".to_string());
            let block = crate::ast::TypeExpr::TApp("FixedBuffer".to_string(), vec![elem]);
            show_builtins.push(crate::ast::Decl::Builtin {
                module: 0,
                name: name.to_string(),
                sig: crate::ast::TypeExpr::TForall(
                    vec!["a".to_string()],
                    Box::new(crate::ast::TypeExpr::TFunc(
                        vec![block.clone()],
                        Box::new(block),
                    )),
                ),
                op,
                span: crate::error::Span::new(0, 0),
            });
        }
        // `__fault :: forall a. String -> a`. BOTTOM has every type, so the
        // result is a quantified variable — declaring it `String` made
        // `show ((__fault "boom") :: Integer)` a type error instead of the fault
        // the language promises.
        show_builtins.push(crate::ast::Decl::Builtin {
            module: 0,
            name: "__fault".to_string(),
            sig: forall(
                &["a"],
                crate::ast::TypeExpr::TFunc(
                    vec![string_t()],
                    Box::new(crate::ast::TypeExpr::TName("a".to_string())),
                ),
            ),
            op: crate::ir::ValueBuiltinOp::Fault,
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
        show_builtins.push(crate::ast::Decl::Builtin {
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
            op: crate::ir::ValueBuiltinOp::RatioPercent,
            span: crate::error::Span::new(0, 0),
        });
        Compiler {
            kinds,
            defs: Vec::new()
                .into_iter()
                .chain(show_builtins)
                .chain(collection_builtins)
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
                .collect(),
        }
    }
}
