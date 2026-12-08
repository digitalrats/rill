//! Operator FIXITY — Haskell 2010 §4.4.2 Table 4.1, keyed by SPELLING.
//!
//! Fixity is a property of an ENTITY, and an operator's entity is identified by
//! its spelling (§2.4: an operator is a run of `symbol` characters). It is NOT a
//! property of a token: `+` is `infixl 6` because the Prelude declares `+` that
//! way, not because a lexer produced a `Plus` variant. Making the table keyed by
//! spelling is what lets `%%` parse (under the §4.4.2 default) without a
//! registration step, and it is why the PARSER and the RENDERER can share one
//! answer instead of keeping two tables that drift.
//!
//! The REPORT's levels, verbatim:
//!
//! ```text
//! 9  infixl  !!
//! 9  infixr  .
//! 8  infixr  ^ ^^ **
//! 7  infixl  * /  `div` `mod` `rem` `quot`
//! 6  infixl  + -
//! 5  infixl  : ++                       (the Report gives `:` `infixr 5`)
//! 4  infix   == /= < <= > >=  `elem` `notElem`
//! 3  infixr  &&
//! 2  infixr  ||
//! 1  infixl  >> >>=
//! 0  infixr  $ $!  `seq`
//! ```
//!
//! The Prelude additions rill carries (`<>`, `%`, `*>`, `<*`, `<*>`, `<+>`, `!`)
//! keep the level their own library gives them.

/// The associativity a fixity declaration states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assoc {
    /// `infixl` — left associative.
    Left,
    /// `infixr` — right associative.
    Right,
    /// `infix` — NON-associative: a chain at the same level is an error.
    None,
}

/// A fixity: the Report's precedence level (0–9) and the associativity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixity {
    /// The precedence, 0–9 (§4.4.2). Higher binds tighter.
    pub precedence: u8,
    /// The associativity.
    pub assoc: Assoc,
}

impl Fixity {
    /// The Pratt pair `(left_bp, right_bp)` for this fixity.
    ///
    /// The encoding makes the associative rules FALL OUT of the Pratt loop's
    /// `l_bp < min_bp` test, which is why the two numbers exist instead of a
    /// third "how to group" flag:
    ///
    /// * `infixl p` → `(2p+2, 2p+3)`: the right operand recurses with a HIGHER
    ///   minimum, so it STOPS at another operator of the same level and the
    ///   outer loop folds it — a left fold.
    /// * `infixr p` → `(2p+1, 2p+1)`: the right operand recurses with the SAME
    ///   minimum, so it ABSORBS the rest of the chain — a right fold.
    /// * `infix p` → `(2p+1, 2p+2)`: the right operand stops at the same level
    ///   (so the chain is not folded) AND the outer loop sees `l_bp < min_bp`
    ///   for the second operator, which the parser reports as the §4.4.2
    ///   non-associativity error.
    #[must_use]
    pub const fn binding_powers(self) -> (u8, u8) {
        match self.assoc {
            Assoc::Left => (2 * self.precedence + 2, 2 * self.precedence + 3),
            Assoc::Right => (2 * self.precedence + 1, 2 * self.precedence + 1),
            Assoc::None => (2 * self.precedence + 1, 2 * self.precedence + 2),
        }
    }
}

/// The fixity of an operator SPELLING.
///
/// §4.4.2: "Any operator lacking a fixity declaration is assumed to be
/// `infixl 9`". That default is what makes a USER operator parse: `%%` needs no
/// declaration to be an operator at the loosest-tight level.
#[must_use]
pub fn fixity_of(op: &str) -> Fixity {
    use Assoc::{Left, None as Non, Right};
    let (precedence, assoc) = match op {
        // 9  infixl  !!
        "!!" => (9, Left),
        // 9  infixr  .   (§4.4.2 Table 4.1)
        "." => (9, Right),
        // 8  infixr  ^ ^^ **
        "^" | "^^" | "**" => (8, Right),
        // 7  infixl  * / `div` `mod` `rem` `quot`
        "*" | "/" => (7, Left),
        // 6  infixl  + -
        "+" | "-" => (6, Left),
        // 5  infixr  : ++
        ":" | "++" => (5, Right),
        // 4  infix   == /= < <= > >= `elem` `notElem`
        "==" | "/=" | "<" | "<=" | ">" | ">=" | "!=" | "elem" | "notElem" => (4, Non),
        // 3  infixr  &&
        "&&" => (3, Right),
        // 2  infixr  ||
        "||" => (2, Right),
        // 1  infixl  >> >>=
        ">>" | ">>=" => (1, Left),
        // 0  infixr  $ $! `seq`
        "$" | "$!" => (0, Right),
        // `<>` — Semigroup append, `infixr 6` (Data.Semigroup).
        "<>" => (6, Right),
        // `%` — `Data.Ratio.%`, `infixl 7` (the same level as `* /`).
        "%" => (7, Left),
        // `*>`, `<*`, `<*>` — `infixl 4` (GHC's `Applicative`).
        "*>" | "<*" | "<*>" => (4, Left),
        // `<+>` — rill's Arrow-vocabulary operator, `infixl 4`.
        "<+>" => (4, Left),
        // `!` — rill's infix array access, the analog of `!!` at `infixl 9`.
        "!" => (9, Left),
        // §4.4.2's default.
        _ => (9, Left),
    };
    Fixity { precedence, assoc }
}

/// Whether a spelling is one of §4.4.2's non-associative operators.
///
/// The fixity pair already encodes it; this answers the question a caller asks
/// when it needs to NAME the rule in a diagnostic (an ordinary level-4 user
/// operator is non-associative by the default? no — the default is level 9, so
/// only a declared level-4 operator lands here).
#[must_use]
pub fn is_non_associative(op: &str) -> bool {
    fixity_of(op).assoc == Assoc::None
}
