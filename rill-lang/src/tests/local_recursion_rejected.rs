//! Strict mode must REJECT recursion wherever it is written — including inside a
//! `where` or a `let` — with a clear message.
//!
//! Measured before this file: a recursive `where`/`let` function was ACCEPTED by
//! the static cycle check and then sent the COMPILER into runaway recursion
//! ("stack overflow"), because lowering inlines a local function by compiling its
//! body, whose self-call compiled the body again. A crash is never an acceptable
//! answer where a diagnostic is possible.
//!
//! The cause was positional in two places:
//!
//! - `fragment_valued_names` collected only TOP-LEVEL decls and their `where`
//!   decls, so a `let`-bound function was not a graph NODE at all;
//! - `collect_static_calls`' `Expr::Let` arm walked a bound def's body with the
//!   ENCLOSING definition's name as `src`, so `g`'s self-call was recorded as
//!   `f → g` instead of `g → g` — an edge that closes no cycle.
//!
//! Complete mode still ACCEPTS these programs (it has thunks for them); the
//! rejection is the Strict contract.
use crate::mode::Mode;

/// `Some(message)` when the program is rejected, `None` when it compiles.
fn reject_msg(src: &str, mode: Mode) -> Option<String> {
    let (decls, expr) = src.rsplit_once("probe = ").expect("source must bind probe");
    match crate::compile_eval::<f32, 256>(decls, expr.trim().trim_end_matches(';').trim(), mode) {
        Ok(_) => None,
        Err(e) => Some(format!("{e:?}")),
    }
}

fn strict_rejects(src: &str) {
    let msg = reject_msg(src, Mode::Realtime)
        .unwrap_or_else(|| panic!("Strict must REJECT this program:\n{src}"));
    assert!(
        msg.contains("recursive"),
        "the rejection must name the recursion, got: {msg}"
    );
}

/// A recursive `where` helper.
#[test]
fn a_recursive_where_helper_is_rejected_in_strict_mode() {
    strict_rejects("f n = g n where g x = if x == 0.0 then 1.0 else g (x - 1.0);\nprobe = f 5.0");
}

/// A recursive `let` function.
#[test]
fn a_recursive_let_function_is_rejected_in_strict_mode() {
    strict_rejects("probe = let f x = if x == 0.0 then 1.0 else f (x - 1.0) in f 5.0");
}

/// A `let` self-referential VALUE (`let xs = cons 1.0 xs`).
#[test]
fn a_recursive_let_value_is_rejected_in_strict_mode() {
    strict_rejects("probe = let xs = cons 1.0 xs in xs");
}

/// A `where` helper that calls a sibling `where` helper back.
#[test]
fn mutually_recursive_where_helpers_are_rejected_in_strict_mode() {
    strict_rejects("f n = a n where a x = b x; b x = a x;\nprobe = f 5.0");
}

/// Complete mode KEEPS these programs: thunks make the recursion productive.
#[test]
fn complete_mode_still_accepts_a_recursive_let_function() {
    let msg = reject_msg(
        "probe = let f x = if x == 0.0 then 1.0 else f (x - 1.0) in f 5.0",
        Mode::Complete,
    );
    assert!(
        msg.is_none(),
        "Complete mode allows recursion, got a rejection: {msg:?}"
    );
}

/// The rejection must not be over-eager: a NON-recursive `where` helper stays.
#[test]
fn a_non_recursive_where_helper_still_compiles_in_strict_mode() {
    let msg = reject_msg(
        "f n = g n where g x = x + 1.0;\nprobe = f 5.0",
        Mode::Realtime,
    );
    assert!(
        msg.is_none(),
        "a plain helper must not be rejected: {msg:?}"
    );
}
