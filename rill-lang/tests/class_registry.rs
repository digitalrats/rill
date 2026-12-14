//! One source of truth for the built-in classes.
//!
//! Every class is declared in the `PRELUDE` text — there is no second,
//! programmatic registry. The operator spellings ARE the method names, which is
//! what lets `a == b` and `(==)` resolve to the same binding.

use rill_lang::lexer;
use rill_lang::parser;
use rill_lang::types::ty::{ModuleId, TypeEnv};

/// The widest reading scope `with_builtins` builds: `lazy-prelude` imports
/// `prelude`, which imports `primitives` and `Compiler`, so it can name every
/// class the compiler declares. A program module (`Main`) exists only once a
/// program is compiled.
fn top_scope(env: &TypeEnv) -> ModuleId {
    env.module_named("lazy-prelude")
        .or_else(|| env.module_named("Prelude"))
        .expect("the registry has a top prelude module")
}

fn env_after_decls() -> TypeEnv {
    let mut env = TypeEnv::with_builtins_mode(rill_lang::mode::Mode::default());
    // `derive_eq_ord` runs at inference start in the real pipeline; call it here
    // so the derived structural instances are present, as a compiled program sees
    // them.
    env.derive_eq_ord();
    env
}

fn methods(env: &TypeEnv, class: &str) -> Vec<String> {
    env.class_of(class, top_scope(env))
        .unwrap_or_else(|| panic!("class {class} must be declared"))
        .methods
        .iter()
        .map(|(n, _)| n.clone())
        .collect()
}

fn class_of<'a>(env: &'a TypeEnv, class: &str) -> &'a rill_lang::types::ty::ClassInfo {
    env.class_of(class, top_scope(env))
        .unwrap_or_else(|| panic!("class {class} must be declared"))
}

#[test]
fn eq_declares_the_binary_operators() {
    let e = env_after_decls();
    let m = methods(&e, "Eq");
    assert!(
        m.contains(&"==".to_string()),
        "Eq must declare `==`; got {m:?}"
    );
    assert!(
        m.contains(&"/=".to_string()),
        "Eq must declare `/=`; got {m:?}"
    );
}

#[test]
fn ord_declares_compare_and_the_ordering_operators() {
    let e = env_after_decls();
    let m = methods(&e, "Ord");
    for expected in ["compare", "<", "<=", ">", ">=", "min", "max"] {
        assert!(
            m.contains(&expected.to_string()),
            "Ord must declare `{expected}`; got {m:?}"
        );
    }
    assert_eq!(
        class_of(&e, "Ord").superclasses,
        vec![("Eq".to_string(), "a".to_string())],
        "Haskell 2010: class Eq a => Ord a"
    );
}

#[test]
fn num_and_fractional_form_a_tower() {
    let e = env_after_decls();
    let num = methods(&e, "Num");
    for expected in ["+", "-", "*", "negate", "abs", "signum", "fromInteger"] {
        assert!(
            num.contains(&expected.to_string()),
            "Num must declare `{expected}`"
        );
    }
    assert_eq!(
        class_of(&e, "Fractional").superclasses,
        vec![("Num".to_string(), "a".to_string())],
        "Haskell 2010: class Num a => Fractional a"
    );
}

#[test]
fn buffer_is_a_marker_class_and_a_block_is_not_a_number() {
    // `Buffer` is a MARKER class: it declares no method and has NO superclass.
    //
    // It used to be `class Num b => Buffer b`, which said "a block of samples
    // is a number". That is false, and the falsehood was observable: `abs b`,
    // `negate b`, `b + b` and `5 :: FixedBuffer Double` all resolved through
    // the buffer's `Num` instance to whole-block kernels whose `Eq`/`Ord`
    // could not agree with them (measured: `value_cmp_ref` has no
    // `(Buffer, Buffer)` arm, so ANY two blocks compared equal).
    //
    // The NUMERIC vocabulary is therefore NOT reachable from `Buffer` any more,
    // and that is the property pinned here. A block is still an ordinary value
    // — it has `Eq`/`Ord`, it can be built, read and passed — but it is not a
    // number.
    let e = env_after_decls();
    assert!(
        methods(&e, "Buffer").is_empty(),
        "Buffer must not declare methods; got {:?}",
        methods(&e, "Buffer")
    );
    assert!(
        class_of(&e, "Buffer").superclasses.is_empty(),
        "`Buffer` must have NO superclass: a block is not a number. Got {:?}",
        class_of(&e, "Buffer").superclasses
    );
    // `Num` declares NO superclasses: Report §9 gives `(Eq a, Show a)`, GHC
    // gives none, and rill takes the intersection (measured:
    // `f :: Num a => a == x` is rejected by GHC with `Could not deduce Eq a`).
    assert!(
        class_of(&e, "Num").superclasses.is_empty(),
        "Num must have no superclasses; got {:?}",
        class_of(&e, "Num").superclasses
    );
    let from = top_scope(&e);
    for (class, op) in [
        ("Num", "+"),
        ("Num", "*"),
        ("Num", "abs"),
        ("Num", "fromInteger"),
        ("Fractional", "/"),
    ] {
        assert!(
            !e.entails("Buffer", class, from),
            "`Buffer` must NOT entail `{class}`, or `{op}` would be a buffer operator"
        );
    }
    // And the instances themselves are GONE, so no path reaches them.
    assert!(
        e.instance_of("Num", "FixedBuffer", from).is_none(),
        "`instance Num (FixedBuffer a)` must not exist"
    );
    assert!(
        e.instance_of("Fractional", "FixedBuffer", from).is_none(),
        "`instance Fractional (FixedBuffer a)` must not exist"
    );
    // The `Buffer` MARKER instances still exist: that is what the FFI boundary
    // and the element check ask about.
    let has = |k: &str| e.instance_of("Buffer", k, from).is_some();
    // The head is `Buffer (FixedBuffer a)` — §4.3.2 requires the argument to be
    // a type VARIABLE, so the element can no longer be named IN the head (GHC
    // 9.10.3 with -XHaskell2010 rejects `instance Buffer (FixedBuffer Double)`:
    // `All instance types must be of the form (T a1 ... an)`). The element is
    // therefore enforced where it is USED — `wrong_buffer_element_error`
    // (`types/ty.rs`), pinned by `tests/buffer_element.rs`.
    //
    // What this test still owns: the instance exists under the constructor's
    // own key, and no ELEMENT-QUALIFIED key is minted (a `Buffer (FixedBuffer
    // Int)` registry entry would mean the element had become part of the
    // instance identity, which it no longer is).
    assert!(has("FixedBuffer"), "`Buffer (FixedBuffer a)` is registered");
    assert!(has("Tape"), "`Buffer (Tape a)` is registered");
    assert!(!has("FixedBuffer Double"), "no element-qualified key");
    assert!(!has("FixedBuffer Int"), "no element-qualified key");
}

#[test]
fn every_operator_resolves_to_exactly_one_class() {
    // The reason `Buffer` must not re-declare the operators: `class_of_method`
    // reports `None` on a name declared by two classes, which silently made
    // every operator unresolvable.
    let e = env_after_decls();
    for (method, expected) in [
        ("+", "Num"),
        ("-", "Num"),
        ("*", "Num"),
        ("/", "Fractional"),
        ("abs", "Num"),
        ("min", "Ord"),
        ("max", "Ord"),
        ("==", "Eq"),
        ("/=", "Eq"),
        ("<", "Ord"),
        ("compare", "Ord"),
    ] {
        assert_eq!(
            e.class_of_method(method, top_scope(&e)).as_deref(),
            Some(expected),
            "`{method}` must resolve to exactly one class"
        );
    }
}

#[test]
fn not_equal_is_spelled_with_a_slash() {
    // Haskell 2010 spells it `/=`. Parsing the operator must produce the same
    // method name the Eq class declares.
    let src = "f a b = a /= b; main = 1.0;";
    let toks = lexer::tokenize(src).expect("lexes");
    parser::parse(&toks, src.as_bytes()).expect("`/=` must parse");
}

#[test]
fn no_second_registry_of_builtin_classes() {
    // Guards against reintroducing a programmatic `HashMap` of classes next to
    // the prelude text: every built-in class must be *parsed*, so a class with
    // no textual declaration simply does not exist.
    let src = "class Probe a where { probe :: a -> Bool; }; main = 1.0;";
    let toks = lexer::tokenize(src).expect("lexes");
    let program = parser::parse(&toks, src.as_bytes()).expect("parses");
    let mut env = TypeEnv::with_builtins_mode(rill_lang::mode::Mode::default());
    let probe_mod = env
        .register_decls(&program.decls)
        .expect("the probe class registers");
    assert!(
        env.class_of("Probe", probe_mod).is_some(),
        "a textual declaration registers the class"
    );
}
