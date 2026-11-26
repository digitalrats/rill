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
    ConstructorField, ConstructorInfo, DataInfo, NameKind, ValueTy, BUILTIN_CTOR_KINDS,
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
    ]
}

/// The `Compiler` module's declarations, assembled.
#[derive(Debug, Clone, Default)]
pub struct Compiler {
    /// `(name, kind)` in declaration order.
    pub kinds: Vec<(String, NameKind)>,
    /// The DEFINITIONS the compiler supplies — assembled in Rust, never parsed.
    ///
    /// They exist because a kernel has a reserved SPELLING
    /// (`__integer_to_bytes`) but no user-facing NAME: `integerToBytes` is the
    /// wrapper that gives it a signature a program can call. Writing that
    /// wrapper in source text would need the UNLIFTED payloads in the text
    /// (`ByteArray#`), and `#` is not a lexeme of the language — so the
    /// definition is built here, where its body is an ordinary
    /// `Apply { Ref("__integer_to_bytes"), n }` and no lexer sees it.
    pub defs: Vec<crate::ast::Decl>,
}

/// The wrapper that gives a kernel a callable name and a signature.
///
/// `integerToBytes n :: Integer -> ByteArray# = __integer_to_bytes n` — an
/// ordinary definition whose BODY is the kernel's reserved spelling. Built in
/// Rust for one reason: the payload is the UNLIFTED `ByteArray#`, and `#` is
/// not a lexeme of the language (the lexer stops an identifier at an ASCII
/// alphanumeric), so that line cannot be parsed. Here the body is
/// `Apply { Ref("__integer_to_bytes"), Ref("n") }` — the parser never sees it,
/// and neither does any pass that compares names (`Expr::Kernel` is recognised
/// from the spelling at parse time only).
fn integer_bytes_wrapper(
    kernel: crate::ast::Kernel,
    name: &str,
    from: crate::ast::TypeExpr,
    to: crate::ast::TypeExpr,
) -> crate::ast::Decl {
    let span = crate::error::Span::new(0, 0);
    let param = crate::ast::Param {
        name: "n".to_string(),
        span,
        bang: false,
    };
    // An `Expr::Kernel`, NOT a `Ref` to the reserved spelling. A `Ref` would be
    // resolved as a value name and the kernel is not one — measured:
    // `unknown __integer_from_bytes in value lowering`. The parser builds this
    // node from the spelling, so building it directly is the same tree with no
    // text in between.
    let body = crate::ast::Expr::Kernel {
        kernel,
        args: vec![crate::ast::Expr::Ref("n".to_string(), span)],
        span,
    };
    crate::ast::Decl::Eval {
        module: 0,
        name: name.to_string(),
        body: crate::ast::Expr::Lambda {
            param: Box::new(param),
            body: Box::new(body),
            span,
        },
        where_decls: Vec::new(),
        sig: Some(crate::ast::TypeExpr::TFunc(vec![from], Box::new(to))),
        bang: false,
        wrote_params: true,
        span,
    }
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
pub fn is_unlifted_primitive(name: &str) -> bool {
    matches!(name, "Int#" | "Double#" | "Char#" | "ByteArray#")
}

/// Whether `name` is a REPRESENTATION name — an unlifted type or a primitive
/// value constructor — as opposed to a lifted type the LANGUAGE gives a program.
///
/// Haskell 2010 §6.1 lets a program write `Int` and never `Int#`, so these names
/// must not cross out of the compiler's own modules.
pub fn is_representation_name(name: &str) -> bool {
    name.ends_with('#')
        || name.starts_with("__")
        || matches!(name, "I#" | "D#" | "C#" | "IS" | "IP" | "IN")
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
            (
                "Maybe".to_string(),
                DataInfo::Data(vec![
                    ConstructorInfo {
                        name: "Just".to_string(),
                        fields: vec![ConstructorField {
                            name: None,
                            ty: ValueTy::Var(1),
                            strict: false,
                        }],
                    },
                    ConstructorInfo {
                        name: "Nothing".to_string(),
                        fields: vec![],
                    },
                ]),
            ),
            (
                "Either".to_string(),
                DataInfo::Data(vec![
                    ConstructorInfo {
                        name: "Left".to_string(),
                        fields: vec![ConstructorField {
                            name: None,
                            ty: ValueTy::Var(1),
                            strict: false,
                        }],
                    },
                    ConstructorInfo {
                        name: "Right".to_string(),
                        fields: vec![ConstructorField {
                            name: None,
                            ty: ValueTy::Var(2),
                            strict: false,
                        }],
                    },
                ]),
            ),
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
        out.push((
            "toList".to_string(),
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
        // The tuple is spelled `Tuple2`, the name the registry knows: `Pair` is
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
        out.push((
            "arrayFromList".to_string(),
            forall_ie(crate::ast::TypeExpr::TFunc(
                vec![pair(vec![tv("i"), tv("i")]), list(tv("e"))],
                Box::new(arr_ie()),
            )),
        ));
        out.push((
            "arrayBounds".to_string(),
            forall_ie(crate::ast::TypeExpr::TFunc(
                vec![arr_ie()],
                Box::new(pair(vec![tv("i"), tv("i")])),
            )),
        ));
        out.push((
            "arrayElems".to_string(),
            forall_ie(crate::ast::TypeExpr::TFunc(
                vec![arr_ie()],
                Box::new(list(tv("e"))),
            )),
        ));
        out.push((
            "arrayIndexFlat".to_string(),
            forall_ie(crate::ast::TypeExpr::TFunc(
                vec![arr_ie(), tv("Int")],
                Box::new(tv("e")),
            )),
        ));
        out.push((
            "arrayUpdate".to_string(),
            forall_ie(crate::ast::TypeExpr::TFunc(
                vec![arr_ie(), assocs_ie()],
                Box::new(arr_ie()),
            )),
        ));
        out.push((
            "arrayAccum".to_string(),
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
        ));
        // Index-typed construction ops (the M8 shape): `arrayFromAssocs` takes
        // an index-typed `List (Tuple2 i e)` association list whose offsets are
        // resolved against the construction bounds by the interpreter;
        // `arraySeed` fills every position with one value. Both are
        // UNCONSTRAINED like their siblings — the language decls carry the
        // `Ix i =>` context.
        // `arrayFromAssocs :: (i,i) -> Int -> [(Int, e)] -> Array i e` and
        // `arraySeed :: (i,i) -> Int -> e -> Array i e`: the SIZE is a separate
        // `Int` argument, and the associations carry FLAT `Int` offsets — both
        // computed in the language (`rangeSize b`, `index b i`), exactly as
        // `Data.Array.Base` hands `unsafeArray` a `[(Int, e)]`. The bounds are
        // passed only so the array can STORE them, which is why they keep the
        // `i` type while nothing else does.
        out.push((
            "arrayFromAssocs".to_string(),
            forall_ie(crate::ast::TypeExpr::TFunc(
                vec![
                    pair(vec![tv("i"), tv("i")]),
                    tv("Int"),
                    list(pair(vec![tv("Int"), tv("e")])),
                ],
                Box::new(arr_ie()),
            )),
        ));
        out.push((
            "arraySeed".to_string(),
            forall_ie(crate::ast::TypeExpr::TFunc(
                vec![pair(vec![tv("i"), tv("i")]), tv("Int"), tv("e")],
                Box::new(arr_ie()),
            )),
        ));
        // Buffer bridge: concrete over the `Int`-indexed `Double` array the
        // `FixedBuffer Double` maps to. The value-level type of a signal buffer is
        // `Buffer` (that is what the FFI apply path produces for a fully applied
        // generator and what a buffer-returning `main` yields), so these are
        // written against `Buffer` rather than the `FixedBuffer Double` spelling
        // used inside `foreign` declarations.
        // `Buffer` is a CLASS, not a type: a buffer value's type is the
        // constructor application `FixedBuffer Double` (the class's instance is
        // `instance Buffer (FixedBuffer Double)`). A signature naming `Buffer`
        // as a type would be `unknown type name` — measured.
        let buf = || {
            crate::ast::TypeExpr::TApp(
                "FixedBuffer".to_string(),
                vec![crate::ast::TypeExpr::TName("Double".into())],
            )
        };
        out.push((
            "arrayFromBuffer".to_string(),
            crate::ast::TypeExpr::TFunc(
                vec![buf()],
                Box::new(array(vec![tv("Int"), tv("Double")])),
            ),
        ));
        out.push((
            "bufferFromArray".to_string(),
            crate::ast::TypeExpr::TFunc(
                vec![array(vec![tv("Int"), tv("Double")])],
                Box::new(buf()),
            ),
        ));
        // The explicit `Double → Buffer` constructor. There is no implicit
        // widening in either direction (OD-69): a scalar reaches a buffer
        // parameter only through this name, exactly as an array does through
        // `bufferFromArray`.
        out.push((
            "bufferFromDouble".to_string(),
            crate::ast::TypeExpr::TFunc(vec![tv("Double")], Box::new(buf())),
        ));
        // The two primitives the language-level array surface needs but the
        // flat storage layer cannot express:
        //
        //   listRange           :: Tuple2 Int Int -> List Int
        //   arrayFromListChecked :: Tuple2 i i -> Int -> List e -> Array i e
        //
        // `listRange` is the only list-GENERATING primitive (strict mode bans
        // recursion and there is no `enumFromTo`), so `Ix.range` builds on it.
        // `arrayFromListChecked` is `arrayFromList` plus the strict length check
        // behind `listArray` (and `newArrayFromListFlat` is its ST twin).
        out.push((
            "listRange".to_string(),
            // `listRange : (i, i) -> List i` over the INTEGRAL index types the
            // `Ix` instances use: an `Int` pair and an `Integer` pair are the
            // same concept (an inclusive integral range) and the element type
            // follows the operand. The `Ix Integer` instance needs the
            // `Integer` form, and `default (Integer, Double)` is what makes an
            // unconstrained bounds literal arrive there.
            forall_i(crate::ast::TypeExpr::TFunc(
                vec![pair(vec![tv("i"), tv("i")])],
                Box::new(list(tv("i"))),
            )),
        ));
        out.push((
            "arrayFromListChecked".to_string(),
            forall_ie(crate::ast::TypeExpr::TFunc(
                vec![pair(vec![tv("i"), tv("i")]), tv("Int"), list(tv("e"))],
                Box::new(arr_ie()),
            )),
        ));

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
        // `show_list_render` is a `fold` + `concat_string` and is measured to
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
        //   * `length`/`head`/`tail`/`map`/`fold`/`filter`/`cons`/`concat_*` had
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
        // `length :: [a] -> Int` (§9.1).
        push_builtin(
            "length",
            crate::ast::TypeExpr::TFunc(vec![list(a())], Box::new(int_ty2())),
            crate::ir::ValueBuiltinOp::Length,
        );

        // NO `__show_bool`, `__show_char`, `__show_string` or `__show_list`.
        // All four are EXPRESSIBLE, and the prelude writes them:
        //   * a `Bool` is its constructor spelling (§6.3.3's derived `show`);
        //   * a character's rendering is a `case` over the §2.6 escape table,
        //     with `e : []` for the ordinary case;
        //   * the list structure is the class default `showList`, a `fold` +
        //     `concat_string` that already produces `[1.0,2.0]`.
        // Each was measured against GHC 9.10.3 and matched. Keeping a primitive
        // here would be representation access for something the language states.
        let _ = char_ty;
        Compiler {
            kinds,
            defs: vec![
                integer_bytes_wrapper(
                    crate::ast::Kernel::IntegerToBytes,
                    "integerToBytes",
                    crate::ast::TypeExpr::TName("Integer".to_string()),
                    crate::ast::TypeExpr::TName("ByteArray#".to_string()),
                ),
                integer_bytes_wrapper(
                    crate::ast::Kernel::IntegerFromBytes,
                    "integerFromBytes",
                    crate::ast::TypeExpr::TName("ByteArray#".to_string()),
                    crate::ast::TypeExpr::TName("Integer".to_string()),
                ),
            ]
            .into_iter()
            .chain(show_builtins)
            .chain(collection_builtins)
            .collect(),
        }
    }
}
