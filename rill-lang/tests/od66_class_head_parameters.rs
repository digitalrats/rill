//! OD-66: a `typeclass` head takes exactly ONE type parameter, so a
//! multi-parameter relation cannot be declared (Haskell 2010 §4.3.1).

use rill_lang::mode::Mode;

fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_two_parameter_class_head_is_accepted() {
    let e = err("typeclass Rel a b where { rel: a -> b -> Bool; }\nmain = 1.0;");
    assert!(e.is_empty(), "GHC accepts `class Rel a b`; got: {e:?}");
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
