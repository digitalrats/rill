//! OD-66: a `typeclass` head takes exactly ONE type parameter.
//!
//! This is the Haskell 2010 rule, not a rill limitation. The Report §4.3.1
//! gives the class declaration as
//!
//! ```text
//! topdecl → class [scontext =>] tycls tyvar [where cdecls]
//! ```
//!
//! — a single `tyvar`, where a `tyvar` is one variable identifier. A relation
//! over two independent variables (`class Rel a b`) is the `MultiParamTypeClasses`
//! extension, which is not part of the standard.
//!
//! MEASURED on GHC 9.10.3: `class Rel a b where rel :: a -> b -> Bool` is
//!
//! ```text
//! error: [GHC-28349]
//!     • Too many parameters for class 'Rel'
//!     Suggested fix: Perhaps you intended to use MultiParamTypeClasses
//! ```
//!
//! so rill's rejection is CORRECT and this file pins it. (An earlier version
//! of this test asserted `GHC accepts 'class Rel a b'` and required an empty
//! error — a false premise, which is why it was failing. A test that states the
//! opposite of the standard is a defect in the test.)

use rill_lang::mode::Mode;
use rill_lang::types::ty::{TypeEnv, LIST_TY};

fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_two_parameter_class_head_is_rejected() {
    // Haskell 2010 §4.3.1: a class binds ONE type variable. GHC: `Too many
    // parameters for class 'Rel'`.
    let e = err("typeclass Rel a b where { rel: a -> b -> Bool; }\nmain = 1.0;");
    assert!(
        !e.is_empty(),
        "Haskell 2010 classes take ONE type variable; GHC rejects `class Rel a b` \
         with `Too many parameters for class 'Rel'`, so rill must reject it too"
    );
    // The diagnostic must be about the HEAD, not about something downstream:
    // "the module did not compile" would also be satisfied by an unrelated
    // error, which is how this test passed while asserting the wrong thing.
    assert!(
        e.contains("KwWhere") || e.contains("class") || e.contains("parameter"),
        "the error must name the class head, got: {e:?}"
    );
}

#[test]
fn a_single_parameter_class_head_still_works() {
    // The control: this must not regress when the head grows a parameter list.
    let e = err("module Test where\ntypeclass Box a where { unbox: a -> Double; }\nmain = 1.0;");
    assert!(
        e.is_empty(),
        "a one-parameter class must keep compiling; got: {e:?}"
    );
}

#[test]
fn a_class_over_a_type_constructor_is_the_standard_way_to_relate_two_arguments() {
    // The Report does NOT leave relations unexpressible: a higher-kinded
    // variable relates several arguments through ONE parameter
    // (`class Arrow a where arr :: (b -> c) -> a b c`, §4.3.1), and that is how
    // the Prelude's `Functor`/`Monad`/`Arrow` are written.
    let e =
        err("module Test where\ntypeclass Rel2 a where { rel2: a Int Int -> Bool; }\nmain = 1.0;");
    assert!(
        e.is_empty(),
        "a class over a type constructor must compile; got: {e:?}"
    );
}

#[test]
fn the_list_constructor_is_spelled_bracket_bracket() {
    // Pins that this file's premise is the Haskell 2010 spelling: §4.1.2 names
    // the list type constructor `[]`, and §4.2.2's own example is `type List = []`.
    let _ = LIST_TY;
    let mut env = TypeEnv::with_builtins_mode(Mode::Complete);
    let m = env.begin_named_module("Od66");
    let src = "module T where\ninstance Eq [] where { }";
    // A bare `[]` head is a legal constructor-class instance head.
    let toks = rill_lang::lexer::tokenize(src).unwrap();
    let prog = rill_lang::parser::parse(&toks, src.as_bytes()).unwrap();
    let _ = env.register_decls_into(m, &prog.decls);
}
