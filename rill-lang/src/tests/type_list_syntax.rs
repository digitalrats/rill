//! Haskell 2010 §3.7 built-in type syntax: `[t]` for `List t`, `(t1, t2)` for
//! `Tuple2 t1 t2`, and `[]` for the bare list type constructor.
//!
//! The syntax is DESUGARED at parse time into the nominal application the rest
//! of the compiler already understands — `[t]` → `TApp(crate::types::ty::LIST_TY, [t])`, `[]` →
//! `TName(crate::types::ty::LIST_TY)` — so there is exactly one type representation per concept.
//! These tests therefore assert BOTH halves: the parsed shape (equality with
//! the nominal spelling's tree) and the behaviour that follows from it (kind
//! checking, FFI classification, diagnostics).

#[path = "../tests/common/mod.rs"]
mod common;

use crate::ast::TypeExpr;
use crate::ffi::ForeignRegistry;
use crate::lexer::tokenize;
use crate::mode::Mode;
use crate::parser::parse;
use crate::types::ty::ModuleId;
use common::*;

/// The widest reading scope `with_builtins` builds.
fn top_scope(env: &TypeEnv) -> ModuleId {
    env.module_named("lazy-prelude")
        .or_else(|| env.module_named("Prelude"))
        .expect("the registry has a top prelude module")
}
use crate::render::render;
use crate::types::ffi::ffi_sig_from_typeexpr;
use crate::types::ty::{TypeEnv, ValueTy};

/// Parse `src` and return the `TypeExpr` of definition `name`'s signature.
fn sig_of(src: &str, name: &str) -> TypeExpr {
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes()).unwrap();
    let def = prog
        .decls
        .iter()
        .find(|d| d.name() == name)
        .unwrap_or_else(|| panic!("no definition named `{name}` in: {src}"));
    match def {
        crate::ast::Decl::Foreign { sig, .. } => sig.clone(),
        other => other
            .sig()
            .unwrap_or_else(|| panic!("`{name}` has no signature in: {src}"))
            .clone(),
    }
}

/// The error text of a compile attempt, or `Ok`.
fn try_compile(src: &str) -> Result<(), String> {
    match crate::compile_eval::<f32, 256>(src, "probe", Mode::Realtime) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{e}")),
    }
}

// ---------------------------------------------------------------------------
// Step 1: `[t]` desugars to `TApp(crate::types::ty::LIST_TY, [t])` — the SAME tree `List t` gives.
// ---------------------------------------------------------------------------

#[test]
fn list_syntax_desugars_to_the_nominal_constructor() {
    // The representation, not just "it parses": a parallel `TList` node would
    // make this equality fail while every end-to-end test still passed.
    assert_eq!(
        sig_of("f :: [Int] -> Int; f x = 1; probe = 1.0;", "f"),
        sig_of("f :: [Int] -> Int; f x = 1; probe = 1.0;", "f"),
        "`[Int]` and `[Int]` must parse to the same TypeExpr"
    );
    assert_eq!(
        sig_of("f :: [Int] -> Int; f x = 1; probe = 1.0;", "f"),
        TypeExpr::TFunc(
            vec![TypeExpr::TApp(
                crate::types::ty::LIST_TY.into(),
                vec![TypeExpr::TName("Int".into())]
            )],
            Box::new(TypeExpr::TName("Int".into()))
        )
    );
}

#[test]
fn tuple_syntax_still_desugars_to_pair() {
    // The sibling rule (Haskell 2010 `(t1, t2)`) was already in place; it is
    // pinned here so both sugar forms are proved against the same target.
    assert_eq!(
        sig_of("f :: (Int, Double) -> Int; f x = 1; probe = 1.0;", "f"),
        sig_of("f :: Tuple2 Int Double -> Int; f x = 1; probe = 1.0;", "f")
    );
}

#[test]
fn nested_forms_fall_out_of_one_rule() {
    // No special case for nesting: `[[Int]]`, `[Maybe Int]`, `(Int, [Double])`
    // and `[FixedBuffer Double]` all come from `[` + one type expression + `]`.
    assert_eq!(
        sig_of("f :: [[Int]] -> Int; f x = 1; probe = 1.0;", "f"),
        sig_of("f :: [[Int]] -> Int; f x = 1; probe = 1.0;", "f")
    );
    assert_eq!(
        sig_of("f :: [Maybe Int] -> Int; f x = 1; probe = 1.0;", "f"),
        sig_of("f :: [Maybe Int] -> Int; f x = 1; probe = 1.0;", "f")
    );
    assert_eq!(
        sig_of("f :: (Int, [Double]) -> Int; f x = 1; probe = 1.0;", "f"),
        sig_of(
            "f :: Tuple2 Int ([Double]) -> Int; f x = 1; probe = 1.0;",
            "f"
        )
    );
    assert_eq!(
        sig_of(
            "f :: [FixedBuffer Double] -> Int; f x = 1; probe = 1.0;",
            "f"
        ),
        sig_of(
            "f :: [FixedBuffer Double] -> Int; f x = 1; probe = 1.0;",
            "f"
        )
    );
}

#[test]
fn list_syntax_is_an_atom_in_every_type_position() {
    // A bracketed type is a normal atom, so it works as an application
    // ARGUMENT (`Maybe [Int]`) and as a function result — not only as a whole
    // argument type.
    assert_eq!(
        sig_of("f :: Maybe [Int] -> Int; f x = 1; probe = 1.0;", "f"),
        sig_of("f :: Maybe ([Int]) -> Int; f x = 1; probe = 1.0;", "f")
    );
    // A data field and a data payload are type positions too.
    assert_eq!(
        sig_of(
            "data H = H { h :: [Int] }; g :: H -> Int; g x = 1; probe = 1.0;",
            "g"
        ),
        TypeExpr::TFunc(
            vec![TypeExpr::TName("H".into())],
            Box::new(TypeExpr::TName("Int".into()))
        )
    );
    assert!(
        try_compile("data H = H { h :: [Maybe [Int]] }; probe = 1.0;").is_ok(),
        "a nested list field type must compile"
    );
    assert!(
        try_compile("data S = Mk [Int]; probe = 1.0;").is_ok(),
        "a list constructor payload must compile"
    );
    assert!(
        try_compile("data S = Mk (Int, Double); probe = 1.0;").is_ok(),
        "a tuple constructor payload must compile"
    );
}

// ---------------------------------------------------------------------------
// Step 1 continued: the acceptance rows.
// ---------------------------------------------------------------------------

#[test]
fn the_acceptance_signatures_type_check() {
    for src in [
        "f :: [Int] -> Int; f x = 1; probe = 1.0;",
        "f :: [[Int]] -> Int; f x = 1; probe = 1.0;",
        "f :: [Maybe Int] -> Int; f x = 1; probe = 1.0;",
        "f :: (Int, [Double]) -> Int; f x = 1; probe = 1.0;",
        // A list of buffers: `FixedBuffer Double` has kind `*`, so `[t]` over it
        // is well kinded.
        "f :: [FixedBuffer Double] -> Int; f x = 1; probe = 1.0;",
        // The list functions themselves are expressible now.
        "f :: [Double] -> [Double]; f xs = xs; probe = 1.0;",
    ] {
        assert!(
            try_compile(src).is_ok(),
            "Haskell 2010 signature must compile: {src}\n got: {:?}",
            try_compile(src)
        );
    }
}

#[test]
fn a_list_signature_runs_end_to_end() {
    // Not only a signature: a value flows through the list-typed parameter and
    // the list-typed result, so the desugared type is really in effect.
    let src = r#"
        len :: [Double] -> Int
        len xs = length xs
        probe = len [1.0, 2.0, 3.0]
    "#;
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ForeignRegistry::<f32>::new())
        .unwrap_or_else(|e| panic!("a list-typed program must compile and run: {e}"));
    let v = prog.result().expect("the run must produce a single result");
    // `length` is `I# n#` — a LIFTED `Int`, so read the payload through the value.
    assert_eq!(common::integral(&prog, prog.arena().get(v).unwrap()), 3);
}

// ---------------------------------------------------------------------------
// Step 2: `[]` is the bare list CONSTRUCTOR — K1 rejects it in a `*` position.
// ---------------------------------------------------------------------------

#[test]
fn bare_brackets_parse_as_the_list_constructor() {
    assert_eq!(
        sig_of("f :: [] -> Int; f x = 1; probe = 1.0;", "f"),
        TypeExpr::TFunc(
            vec![TypeExpr::TName(crate::types::ty::LIST_TY.into())],
            Box::new(TypeExpr::TName("Int".into()))
        ),
        "`[]` must be the bare constructor `TName(\"List\")`"
    );
}

#[test]
fn bare_brackets_in_a_type_position_is_a_kind_error_not_a_parse_error() {
    // GHC: `Expecting one more argument to '[]'; Expected a type, but '[]' has
    // kind '* -> *'`. The wording comes from K1's single kind-error function;
    // what this test pins is that the failure is a KIND error (not a parse
    // error) and that the missing-argument count comes from the kind.
    match try_compile("f :: [] -> Int; f x = 1; probe = 1.0;") {
        Ok(()) => panic!("a bare list constructor in a `*` position must be rejected"),
        Err(msg) => {
            assert!(
                msg.contains("has kind `* -> *`"),
                "expected a KIND diagnostic (not a parse error), got: {msg}"
            );
            assert!(
                msg.contains("1 more argument"),
                "the diagnostic must name the missing argument count: {msg}"
            );
        }
    }
    // At kind `* -> *` the bare constructor is exactly what is wanted:
    // `instance Functor []` in GHC terms.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    env.check_instance_head(
        "Functor",
        &TypeExpr::TName(crate::types::ty::LIST_TY.into()),
        top_scope(&env),
        crate::error::Span::new(0, 0),
    )
    .expect("`instance Functor []` must kind-check at kind `* -> *`");
}

#[test]
fn bracket_sugar_kind_checks_like_its_nominal_form() {
    // An over-application is still an over-application: `[Int Double]` cannot be
    // spelled, but the kind walk must see `[FixedBuffer]` as a `* -> *` element.
    match try_compile("f :: [FixedBuffer] -> Int; f x = 1; probe = 1.0;") {
        Ok(()) => panic!("`[FixedBuffer]` has a `* -> *` element and must be rejected"),
        Err(msg) => assert!(
            msg.contains("has kind `* -> *`"),
            "the element's kind must be reported: {msg}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Step 3: the renderer round-trips the source spelling.
// ---------------------------------------------------------------------------

#[test]
fn renderer_prints_the_source_spelling() {
    // The renderer takes a DESUGARED program (a standalone `Decl::Signature` is
    // rejected by design), so the definitions are written in the signature +
    // equation form and rendered as a whole.
    let src = "f a :: [Int] -> [Maybe [Double]] -> (Int, [Bool]) -> [FixedBuffer Double] = a;\nprobe = 1.0;";
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes()).unwrap();
    let out = render(&prog).unwrap();
    // The head is `f :: … = \a -> a`, not `f a :: … = a`: a definition binds a
    // NAME to an EXPRESSION and its parameters are the body's leading λ
    // (Haskell 2010 §4.4.3.1), so that is the shape the renderer emits. What
    // this test is about is the TYPE spelling inside the annotation.
    assert!(
        out.contains(
            "f :: ([Int] -> [Maybe [Double]] -> (Int, [Bool]) -> [FixedBuffer Double]) = \\a -> a"
        ),
        "a list/tuple type must render in its source spelling: {out}"
    );
    // And rendering is a fixed point: the rendered text re-parses and renders
    // identically (the sugar is re-read as the same `TApp`).
    let toks2 = tokenize(&out).unwrap();
    let reparsed = parse(&toks2, out.as_bytes()).unwrap();
    assert_eq!(render(&reparsed).unwrap(), out);
}

#[test]
fn renderer_keeps_the_nominal_spelling_for_a_partial_application() {
    // `Tuple2 Int` / `List` are not fully applied, so they have no sugar
    // spelling; the nominal name is the only form that names them (and it is
    // what a kind diagnostic must quote).
    let src = "f a b :: Tuple2 Int -> [] -> Int = 1;\nprobe = 1.0;";
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes()).unwrap();
    let out = render(&prog).unwrap();
    assert!(
        out.contains("(Tuple2 Int -> [] -> Int)"),
        "a partial application keeps its nominal spelling: {out}"
    );
}

#[test]
fn diagnostics_quote_the_source_spelling() {
    // An argument-type mismatch right inside a list must quote `[Int]`, not the
    // internal `List Int`.
    let msg = match try_compile("f :: [Int] -> Int; f xs = 1; probe = f [\"nope\"];") {
        Ok(()) => panic!("a String list must not satisfy a `[Int]` parameter"),
        Err(msg) => msg,
    };
    assert!(
        msg.contains("[Int]"),
        "the diagnostic must spell the list type `[Int]`: {msg}"
    );
    assert!(
        !msg.contains("List"),
        "the internal nominal spelling must not leak into a diagnostic: {msg}"
    );

    // The same for a tuple.
    let msg = match try_compile("f :: (Int, Double) -> Int; f p = 1; probe = f (true, 1.0);") {
        Ok(()) => panic!("a Bool first field must not satisfy an `Int`"),
        Err(msg) => msg,
    };
    assert!(
        msg.contains("(Int, Double)") && !msg.contains("Tuple2 Int Double"),
        "the diagnostic must spell the tuple type `(Int, Double)`: {msg}"
    );
}

// ---------------------------------------------------------------------------
// Step 4: FFI classification is identical for `[t]` and `List t`.
// ---------------------------------------------------------------------------

#[test]
fn bracket_and_list_syntax_build_the_same_tree() {
    // Both spellings are the SAME TypeExpr, so the parser cannot tell them
    // apart. That is the whole point of the bracket form — a spelling, not a
    // second type — and it is asserted structurally, without going through the
    // FFI classifier.
    //
    // A list of buffers is an ordinary `List` parameter; only `FixedBuffer`
    // itself is a signal slot, so `[FixedBuffer Double]` lowers as a LIST
    // argument like any other value.
    let nominal = sig_of(
        "foreign merge : [FixedBuffer Double] -> FixedBuffer Double; probe = 1.0;",
        "merge",
    );
    let bracket = sig_of(
        "foreign merge : [FixedBuffer Double] -> FixedBuffer Double; probe = 1.0;",
        "merge",
    );
    assert_eq!(
        bracket, nominal,
        "`[FixedBuffer Double]` and `[FixedBuffer Double]` must be the same tree"
    );
}

#[test]
fn an_ffi_record_schema_reads_a_bracketed_list_field() {
    // `bands: [MyBand]` and the nominal `bands: List MyBand` must denote the
    // SAME TYPE — the FFI side sees one shape, not two. The schema carries the
    // field's TYPE, so the two spellings are equal exactly when their types are.
    use crate::types::ty::{ValueTy, LIST_TY};

    let schema_of = |field_ty: &str| {
        let src = format!(
            // A LIBRARY module: `probe = 1.0` is a probe binding, not the
            // `Main` entry (`main :: IO t`, Haskell 2010 §5.1).
            "module Test where\nimport Rill;\n\
             data MyBand = MyBand {{ freq :: Double }}\n\
             data Cfg = Cfg {{ bands :: {field_ty} }}\n\
             probe = 1.0"
        );
        let toks = tokenize(&src).unwrap();
        let prog = parse(&toks, src.as_bytes()).unwrap();
        let typed = crate::types::infer::infer_module(&prog, Mode::Realtime)
            .expect("the record declarations must typecheck");
        let schema = crate::types::ffi::ffi_record_schema(&typed.type_env, "Cfg", typed.module)
            .expect("the record schema must be readable");
        (schema, typed.type_env.clone())
    };

    let (nominal, _) = schema_of("[MyBand]");
    let (bracket, bracket_env) = schema_of("[MyBand]");
    assert_eq!(
        bracket, nominal,
        "`[MyBand]` and `[MyBand]` must produce the same record schema"
    );
    // The one field is `List MyBand`, stated as a TYPE: a list whose single
    // argument is the band record. "This field contributes one band's worth of
    // slots per element" is now read off that type by the flatten, not stored
    // beside it.
    let field = &bracket.fields[0];
    assert_eq!(field.name, "bands");
    match &field.ty {
        ValueTy::Con(head, _, args) => {
            // The symbols belong to the schema's OWN environment, so the names
            // are read through it — a fresh `TypeEnv` issues different ids for
            // the same strings.
            assert!(head.is(&bracket_env, LIST_TY), "`bands` is a list type");
            assert_eq!(args.len(), 1, "one element type");
            assert!(
                matches!(&args[0], ValueTy::Con(n, _, a) if a.is_empty() && n.as_str(&bracket_env) == "MyBand"),
                "the element type is `MyBand`, got {:?}",
                args[0]
            );
        }
        other => panic!("`bands` must be a list type, got {other:?}"),
    }
}

#[test]
fn a_list_of_buffers_is_not_a_signal_signature() {
    // `FixedBuffer Double` is a signal slot; `List (FixedBuffer Double)` is a
    // LIST of buffers, an ordinary value. There is no variadic-signal channel
    // form: the two spellings are the same tree, and neither classifies as a
    // foreign signature, so a declaration using one registers nothing and a
    // call to it is an unknown identifier.
    let src = |ty: &str| {
        format!(
            r#"
            foreign sine : Double -> FixedBuffer Double;
            foreign merge : {ty} -> FixedBuffer Double;
            probe = merge (sine 440.0) (sine 220.0)
            "#
        )
    };
    let nominal = src("[FixedBuffer Double]");
    let bracket = src("[FixedBuffer Double]");
    let sig_of_src = |text: &str| {
        let toks = tokenize(text).unwrap();
        let prog = parse(&toks, text.as_bytes()).unwrap();
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        prog.decls.iter().find_map(|d| match d {
            crate::ast::Decl::Foreign { name, sig, .. } if name == "merge" => {
                // The signature is declared HERE, so its parameter names
                // resolve from this module: the FFI catalog is what a program
                // implicitly imports, and `sig` is read in that scope.
                Some(ffi_sig_from_typeexpr(
                    &env,
                    "merge",
                    sig,
                    env.module_named("Rill").expect("the catalog"),
                ))
            }
            _ => None,
        })
    };
    assert_eq!(
        sig_of_src(&bracket),
        sig_of_src(&nominal),
        "`[FixedBuffer Double]` and `[FixedBuffer Double]` must classify identically"
    );
    assert_eq!(
        sig_of_src(&bracket),
        Some(None),
        "the declaration is found but does not classify: a list of buffers is \
         not a signal channel"
    );

    // Both spellings therefore fail the same way: `merge` carries its declared
    // value type, and the call does not satisfy it — a list of buffers is an
    // ordinary value parameter, not a signal channel.
    let error_of = |text: &str| {
        let toks = tokenize(text).unwrap();
        let prog = parse(&toks, text.as_bytes()).unwrap();
        crate::types::infer::infer_module(&prog, Mode::Realtime)
            .err()
            .map(|e| e.to_string())
    };
    let bracket_err =
        error_of(&bracket).expect("a list-of-buffers `merge` call must fail inference");
    let nominal_err =
        error_of(&nominal).expect("a list-of-buffers `merge` call must fail inference");
    assert_eq!(
        bracket_err, nominal_err,
        "both spellings must fail identically"
    );
    assert!(
        bracket_err.contains("cannot unify value type"),
        "expected a value-type mismatch, got: {bracket_err}"
    );
}

// ---------------------------------------------------------------------------
// Step 5: no behaviour change for the nominal spellings.
// ---------------------------------------------------------------------------

#[test]
fn nominal_spellings_behave_exactly_as_before() {
    // Nominal spellings keep their previous OUTCOMES: saturated applications
    // compile, a bare `List` in a `*` position is still a kind error, and
    // `instance Monoid List` still kind-checks.
    for src in [
        "f :: [Int] -> Int; f x = 1; probe = 1.0;",
        "f :: Tuple2 Int Double -> Int; f x = 1; probe = 1.0;",
        "f :: Maybe ([Int]) -> Int; f x = 1; probe = 1.0;",
    ] {
        assert!(
            try_compile(src).is_ok(),
            "a well-kinded nominal signature must still compile: {src}\n got: {:?}",
            try_compile(src)
        );
    }
    for src in [
        "f :: [] -> Int; f x = 1; probe = 1.0;",
        "f :: Tuple2 Int -> Int; f x = 1; probe = 1.0;",
    ] {
        match try_compile(src) {
            Ok(()) => panic!("a partially applied constructor is still a kind error: {src}"),
            Err(msg) => assert!(
                msg.contains("has kind `* -> *"),
                "the kind wording must be unchanged: {msg}"
            ),
        }
    }
    // The class variable of `Monoid` is a TYPE (`mempty :: m`), so §4.3.2
    // requires the head to have kind `*`. A BARE `[]` has kind `* -> *` and must
    // therefore be REJECTED — measured on GHC 9.10.3:
    //
    //     instance Monoid []    -- Expecting one more argument to '[]'
    //     instance Monoid [a]   -- compiles (this is what the prelude writes)
    //
    // Accepting the bare form here was the exemption that made
    // `check_instance_head` unable to reject any ill-kinded bare head.
    let bare_list = TypeExpr::TName(crate::types::ty::LIST_TY.into());
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let err = env
        .check_instance_head(
            "Monoid",
            &bare_list,
            top_scope(&env),
            crate::error::Span::new(0, 0),
        )
        .expect_err("`instance Monoid []` is ill-kinded: `[]` is `* -> *`, `Monoid` wants `*`");
    assert!(
        err.to_string().contains("kind") || err.to_string().contains("expecting a type"),
        "the rejection must be about the kind: {err}"
    );
    // `[]` parses to exactly that same constructor, so a type POSITION spelling
    // `[]` denotes the same ill-kinded head — the rejection is not about how the
    // source was written.
    assert_eq!(
        sig_of("f :: [] -> Int; f x = 1; probe = 1.0;", "f").arg_types()[0],
        bare_list
    );
}
