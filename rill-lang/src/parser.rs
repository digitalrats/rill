//! Recursive-descent + Pratt (operator-precedence) parser.

use crate::ast::{Decl, Expr, MatchArm, Module, Param, Pattern, TypeExpr};
use crate::error::{CompileError, Span};
use crate::lexer::{Tok, Token};
use crate::mode::Mode;

/// The sentinel spelling `peek_infix` reports for a BACKTICK infix application.
///
/// A backtick has no operator spelling of its own — the name sits BETWEEN the
/// backticks (`` x `f` y `` ≡ `f x y`, §3.4) — so the loop reads it after
/// consuming the opening backtick. The sentinel is a name no source can write
/// (`$` is not a symbol character in a `varid`).
const BACKTICK_OP: &'static str = "$backtick";

struct Parser<'a> {
    toks: &'a [Token],
    pos: usize,
    section_stop: Option<usize>,
    /// The module this parse is producing, stamped onto every `Decl`.
    ///
    /// A source file IS one module (Haskell 2010 §5.1), so the id is decided
    /// once by the caller that registers it and every declaration it yields
    /// carries that one id. Named `module_id` because `Module::module` already
    /// means the module's NAME.
    module_id: crate::types::ty::ModuleId,
    group_depth: usize,
    brace_value_ok: bool,
    brace_atom_licensed: bool,
    /// How many implicit `let`-guard layout blocks have been left unclosed
    /// because the guard terminator (`=`/`->`) ended them on the same line.
    /// Each such block's closing `}` appears later in the token stream (the
    /// layout pass emits it at the next line boundary), so the parser skips one
    /// stray `}` when it meets it.
    pending_guard_rbrace: usize,
}

/// The infix operator a token denotes, as a NAME plus its fixity.
///
/// THIS IS THE RULE THE PRATT LOOP SHOULD USE (Haskell 2010 §2.4, §4.4.2): an
/// operator is a SPELLING — a maximal run of symbol characters — and its fixity
/// is a property of that spelling, not of a pre-declared token. `a %% b` is
/// `(%%) a b` because `%%` is a name like any other, and `%%` binds `infixl 9`
/// because §4.4.2 gives that to any operator without a declaration.
///
/// `#[allow(dead_code)]` marks the migration: `ADD_NEW_SYMBOL_TABLE` is switched
/// on below once the old per-token cascade is deleted, and both paths must
/// answer the same fixity until then.
fn symbol_op(t: &Tok) -> Option<(&str, u8, u8)> {
    match t {
        Tok::Symbol(s) => {
            let (l, r) = crate::fixity::fixity_of(s).binding_powers();
            Some((s.as_str(), l, r))
        }
        // The structural spellings keep their tokens (`=`, `->`, `::`, `<-`,
        // `\`, `|`), so they never reach the operator loop as names. A `Symbol`
        // that HAPPENS to spell a reserved operator (`..`, `@`, `~`) is refused
        // by the parser when it is used as a NAME, not here — §2.4's exclusion
        // is about binding names, and the loop only sees infix positions.
        _ => None,
    }
}

/// Desugar one infix application `lhs op rhs` into the call the operator names.
///
/// THE OPERATOR'S IDENTITY IS ITS SPELLING (Haskell 2010 §2.4, §3.4): `a + b`
/// is `(+) a b`, and `a %% b` is `(%%) a b`, for every operator alike. There is
/// no operator node in the core and no per-operator arm — the spelling IS the
/// function name, which is also why a user operator needs no registration.
fn desugar_infix_op(op: &str, lhs: Expr, rhs: Expr, owner: crate::types::ty::ModuleId) -> Expr {
    let span = lhs.span().merge(rhs.span());
    Expr::apply_chain(op.to_string(), vec![lhs, rhs], owner, span)
}

/// The parameter name a section lambda binds.
///
/// `$` cannot start or appear in a source identifier (the lexer rejects it), so
/// this name can never collide with a variable the user wrote in the section's
/// operand — a section must not shadow anything.
fn implicit_section_param() -> String {
    "$section".to_string()
}

/// The operator NAME for a token that can be a bare parenthesized operator
/// reference (`(++)`, `(+)`, `(:)`, …) — Haskell 2010 §3.5. Returns `None` for
/// anything that is not an operator, so the caller parses the parenthesized
/// expression normally.
///
/// Only the BARE form is supported: `(++)` is a `Ref("++")`. Operator
/// sections (`(+ 1.0)`, `(1.0 +)`) are a separate construct.
fn bare_operator_name(tok: &Tok) -> Option<String> {
    // A `Tok::Symbol` CARRIES its spelling (Haskell 2010 §2.4), so it answers
    // itself: `(%%)`, `(.)`, `(^)` and every other symbol run are ordinary
    // names, and a parenthesized one is a first-class operator reference.
    if let Tok::Symbol(s) = tok {
        return Some(s.clone());
    }
    // The STRUCTURAL tokens that survive the closed-set removal. Every operator
    // spelling now arrives as `Tok::Symbol` and answers itself above, so this
    // table holds only the reserved/wiring forms the parser still tokenizes:
    // `:` (§3.7 list constructor), `!` (rill's index/bang), `.` (projection vs
    // `(.)`), and rill's own `<->`.
    Some(match tok {
        Tok::Colon => ":".to_string(),
        Tok::Bang => "!".to_string(),
        // `.` is `(.)` — functional composition, `infixr 9` (§4.4.2). The same
        // token also spells a field projection, and ADJACENCY separates them
        // (`p.x` vs `f . g`); as a parenthesized NAME it is always `(.)`.
        Tok::Dot => ".".to_string(),
        Tok::LArrowGt => "<->".to_string(),
        _ => return None,
    })
}

/// Check if a token kind can start an atom (for juxtaposed application args).
fn is_atom_start(tok: &Tok) -> bool {
    matches!(
        tok,
        Tok::Ident(_)
            | Tok::Int(_)
            | Tok::FractionalLit(..)
            | Tok::Str(_)
            | Tok::Ch(_)
            | Tok::LParen
            | Tok::LBrace
            | Tok::LBracket
            | Tok::Question
    ) || matches!(tok, Tok::Symbol(s) if s == "-")
}

/// Whether a token SPELLS `-`.
///
/// `-` is an ordinary `varsym` (Haskell 2010 §2.4 — it is NOT in `reservedop`),
/// so the lexer may report it as a `Tok::Symbol`. The prefix/`infix` distinction
/// is positional (a `-` with no left operand is negation), so every place that
/// asks "is this a minus?" must ask the SPELLING, never a token variant.
fn is_minus_tok(t: &Tok) -> bool {
    matches!(t, Tok::Symbol(s) if s == "-")
}

/// Whether the token at `pos + 1` is a number directly attached to the
/// current `-` (a negative literal: `-1.0`, no whitespace).
fn peek_is_negative_literal(toks: &[Token], pos: usize) -> bool {
    if !is_minus_tok(&toks[pos].tok) {
        return false;
    }
    let Some(next) = toks.get(pos + 1) else {
        return false;
    };
    matches!(next.tok, Tok::Int(_) | Tok::FractionalLit(..))
        && next.span.start == toks[pos].span.end
}

/// Whether the `!` at `pos` is a bang marker rather than the infix indexing
/// operator. Mirroring [`peek_is_negative_literal`]'s adjacency model, a bang
/// is the marker `!pat` only when the following token is directly attached (no
/// whitespace) AND can begin a pattern; a separated `!` is infix indexing
/// (`a ! i`).
fn is_attached_bang(toks: &[Token], pos: usize) -> bool {
    if !matches!(toks[pos].tok, Tok::Bang) {
        return false;
    }
    let Some(next) = toks.get(pos + 1) else {
        return false;
    };
    is_pattern_start(&next.tok) && next.span.start == toks[pos].span.end
}

/// Whether a juxtaposed application argument may start here.
///
/// `-` is NEVER such an argument. Haskell 2010 §3.4: prefix negation is
/// "the special syntax for prefix negation", and GHC 9.10.3 measures
/// `g x 5 -3` as `(g x 5) - 3` — the `-` is INFIX even when it is directly
/// attached to the numeral. Treating the attached form as an argument made
/// `smooth (square 0 1 0) 5.0 -48000.0` pass `-48000.0` as a fourth argument
/// (MEASURED: `cannot unify a -> a -> a with Double`).
///
/// The one place an attached `-` IS negation is a PREFIX position (no left
/// operand), which `parse_prefix` handles by spelling, not this predicate.
fn is_juxtaposition_arg_start(toks: &[Token], pos: usize, in_group: bool) -> bool {
    // A `Newline` may precede the argument. Haskell 2010 §3 makes the offside
    // rule govern LAYOUT STRUCTURES (`do`/`where`/`let`/`of`); inside a bracket
    // group a line break is whitespace, so
    //
    //     atomically (orElse
    //            (return 3.0)
    //            (return 7.0))
    //
    // is ONE application of three arguments — GHC 9.10.3 accepts it (measured).
    // Looking at the raw token stopped the argument loop at the break, so rill
    // rejected every multi-line application with "expected RParen, found …".
    //
    // The `Newline` tokens reach this predicate only inside a bracket group:
    // `peek`/`bump` already skip them elsewhere, and the layout paths test
    let mut i = pos;
    if in_group {
        while i < toks.len() && toks[i].tok == Tok::Newline {
            i += 1;
        }
    }
    let Some(t) = toks.get(i) else {
        return false;
    };
    // A `-` here is INFIX (§3.4, measured on GHC): `g x 5 -3` is `(g x 5) - 3`.
    // Prefix negation is recognised in `parse_prefix` by SPELLING, where there
    // is no left operand to be infix against.
    if is_minus_tok(&t.tok) {
        return false;
    }
    is_atom_start(&t.tok)
}

/// Check if a token can begin a (sub)pattern.
fn is_pattern_start(tok: &Tok) -> bool {
    matches!(
        tok,
        Tok::Ident(_)
            | Tok::Int(_)
            | Tok::FractionalLit(..)
            | Tok::Str(_)
            | Tok::Ch(_)
            | Tok::Wire
            | Tok::LParen
            | Tok::Bang
            // `~pat` is an irrefutable pattern (Haskell 2010 §3.17).
            | Tok::Tilde
            // `[]` is a nullary constructor pattern, so it STARTS one
            // (Haskell 2010 §3.7). Without it `f (x : xs) = …; f [] = …` split
            // into two single-equation declarations — each with one arm — and
            // the totality check then reported the group as non-exhaustive.
            | Tok::LBracket
    )
}

/// Whether a type expression is a bare type VARIABLE (Haskell 2010: a lowercase
/// name). Used to tell a partial instance head (`(Kleisli m)`) from a fully
/// concrete one (`(Tuple2 Int Int)`).
fn is_type_var(te: &TypeExpr) -> bool {
    matches!(te, TypeExpr::TName(n) if n.chars().next().is_some_and(char::is_lowercase))
}
pub(crate) fn instance_head_key(head: &TypeExpr) -> (String, Vec<String>) {
    let ctor = match head {
        TypeExpr::TName(n) => n.clone(),
        TypeExpr::TApp(h, _) => h.clone(),
        _ => crate::render::render_type_key(head),
    };
    match head {
        TypeExpr::TApp(_, args) if args.iter().any(is_type_var) => (
            ctor,
            args.iter().map(crate::render::render_type_key).collect(),
        ),
        _ => (crate::render::render_type_key(head), Vec::new()),
    }
}

/// One statement inside a `do { … }` block.
enum DoStmt {
    Bind(crate::ast::Pattern, Expr),
    Let(Vec<crate::ast::Decl>),
    Stmt(Expr),
}

/// The classic `f x y = body` shape of an equation group, if that is what the
/// group spells.
///
/// Returns the parameter list (with each argument's own source span and bang
/// marker) and the right-hand side. Any other shape — several equations, a
/// guarded alternative, or a non-variable argument pattern — yields `None`, and
/// the group stays in the intermediate [`Decl::Equations`] form for the desugar
/// pass.
fn plain_definition(
    equations: &[crate::ast::Equation],
    spans: &[Span],
) -> Option<(Vec<Param>, Expr)> {
    let [eq] = equations else {
        return None;
    };
    let [(guards, body)] = eq.guards.as_slice() else {
        return None;
    };
    if !guards.is_empty() {
        return None;
    }
    if eq.patterns.len() != spans.len() {
        return None;
    }
    let mut params = Vec::with_capacity(eq.patterns.len());
    let mut seen: Vec<&str> = Vec::with_capacity(eq.patterns.len());
    for (pat, span) in eq.patterns.iter().zip(spans) {
        let (bang, inner) = match pat {
            Pattern::Bang(inner) => (true, inner.as_ref()),
            other => (false, other),
        };
        let Pattern::Var(name) = inner else {
            return None;
        };
        // A plain definition's arguments form ONE tuple pattern in Haskell
        // 2010 §4.4.3.1's translation, so a repeated variable (`f x x = …`) is
        // not linear (§3.17). Leave the group for the desugar pass, which
        // reports the linearity error like any other pattern binding.
        if seen.contains(&name.as_str()) {
            return None;
        }
        seen.push(name.as_str());
        params.push(Param {
            name: name.clone(),
            span: *span,
            bang,
        });
    }
    Some((params, body.clone()))
}

impl<'a> Parser<'a> {
    fn new(toks: &'a [Token], _src: &'a [u8]) -> Self {
        Self {
            toks,
            pos: 0,
            section_stop: None,
            module_id: 0,
            group_depth: 0,
            brace_value_ok: false,
            brace_atom_licensed: false,
            pending_guard_rbrace: 0,
        }
    }
    fn peek(&self) -> &Token {
        // Skip layout newlines: the parser is whitespace-agnostic outside
        // layout blocks (offside rule in Task 11). Newline tokens are kept in
        // the stream for layout analysis but skipped here by default.
        let mut i = self.pos;
        while i < self.toks.len() && self.toks[i].tok == Tok::Newline {
            i += 1;
        }
        if i < self.toks.len() {
            &self.toks[i]
        } else {
            &self.toks[self.toks.len() - 1]
        }
    }
    /// The infix operator at the cursor, as `(spelling, left_bp, right_bp)`.
    ///
    /// ONE answer for both token worlds while the migration runs: a
    /// `Tok::Symbol` carries its own spelling (Haskell 2010 §2.4), and the
    /// remaining structural tokens (`+`, `::`-style pairs that still have a
    /// variant) map to their spelling. The fixity comes from the SPELLING in
    /// both cases, so the two paths cannot disagree about precedence.
    fn peek_infix(&self) -> Option<(String, u8, u8)> {
        // A BACKTICK is an infix application whose NAME is read after the
        // opening backtick (§3.4: ``x `f` y`` ≡ `f x y`). It has no spelling of
        // its own, so it answers a sentinel that the loop recognises.
        if self.peek().tok == Tok::Backtick {
            // §4.4.2: a backtick operator has the DEFAULT fixity `infixl 9`, the
            // same level as `!!`/rill's `!`. Reading the level from the SAME
            // table as `!` is what keeps the two on one level; a hand-written
            // pair put the backtick one step tighter and `xs `f` ys ! 0`
            // grouped the wrong way (MEASURED).
            let (l, r) = crate::fixity::fixity_of("!").binding_powers();
            return Some((BACKTICK_OP.to_string(), l, r));
        }
        // `.` IS TWO THINGS, decided by ADJACENCY exactly as GHC decides it:
        // `p.x` (touching) is a field projection, while `f . g` (spaced) is the
        // functional-composition operator `(.)` at `infixr 9` (§4.4.2). The
        // Report's `.` is qualified-name punctuation, so whitespace is the only
        // signal and both readings must exist.
        if self.peek().tok == Tok::Dot {
            let dot = self.peek().span;
            // The neighbours are read from the RAW stream at `self.pos`, which is
            // where `peek` starts (any skipped `Newline`s are between here and
            // the `Dot`, and a `Newline` is what makes the dot SPACED, so
            // `f\n. g` is composition). Walking back past newlines is wrong: a
            // newline IS the separation. So the LEFT neighbour is taken from the
            // tokens BEFORE the dot, and the RIGHT one from after it.
            let left_end = self
                .toks
                .get(self.pos.saturating_sub(1))
                .map(|t| t.span.end);
            let right_start = self.toks.get(self.pos + 1).map(|t| t.span.start);
            let touches_left = left_end == Some(dot.start);
            let touches_right = right_start == Some(dot.end);
            if !(touches_left && touches_right) {
                let (l, r) = crate::fixity::fixity_of(".").binding_powers();
                return Some((".".to_string(), l, r));
            }
        }
        // ONE FIXITY SCALE. A `Tok::Symbol` carries its spelling; the structural
        // tokens that still exist (`:`, `!`) map to the same spelling. BOTH then
        // read `symbol_fixity`, because the old per-token table used a DIFFERENT
        // numbering (a bare `l_bp`/`r_bp`), and mixing the two made `:` (7) bind
        // LOOSER than `++` (11) even though §4.4.2 puts both at `infixr 5` —
        // MEASURED: `xs ++ ys : zs` parsed as `(xs ++ ys) : zs`.
        let spelling = match &self.peek().tok {
            Tok::Symbol(s) => s.clone(),
            other => bare_operator_name(other)?,
        };
        let (l, r) = crate::fixity::fixity_of(&spelling).binding_powers();
        Some((spelling, l, r))
    }

    fn bump(&mut self) -> Token {
        // Return the current non-newline token, then advance past it and any
        // following layout newlines.
        let mut i = self.pos;
        while i < self.toks.len() && self.toks[i].tok == Tok::Newline {
            i += 1;
        }
        let t = self.toks[i.min(self.toks.len() - 1)].clone();
        self.pos = (i + 1).min(self.toks.len() - 1);
        // Track bracket nesting so a line break INSIDE a group is whitespace
        // while one at statement level still ends the statement.
        match t.tok {
            Tok::LParen | Tok::LBracket | Tok::LBrace => self.group_depth += 1,
            Tok::RParen | Tok::RBracket | Tok::RBrace => {
                self.group_depth = self.group_depth.saturating_sub(1);
            }
            _ => {}
        }
        t
    }
    fn eat(&mut self, want: &Tok) -> Result<Token, CompileError> {
        if &self.peek().tok == want {
            Ok(self.bump())
        } else {
            let p = self.peek();
            Err(CompileError::Parse {
                msg: format!("expected {want:?}, found {:?}", p.tok),
                span: p.span,
            })
        }
    }

    fn expect_ident(&mut self) -> Result<(String, Span), CompileError> {
        let t = self.peek().clone();
        match t.tok {
            Tok::Ident(name) => {
                self.bump();
                Ok((name, t.span))
            }
            _ => Err(CompileError::Parse {
                msg: format!("expected identifier, found {:?}", t.tok),
                span: t.span,
            }),
        }
    }

    fn pos(&self) -> usize {
        self.pos
    }

    /// Index of the next non-newline token — the token [`Self::peek`] reports.
    /// Span-adjacency checks must use this index, not the raw `pos`, or a bang
    /// marker that begins a line (after a layout newline) looks separated.
    fn cur(&self) -> usize {
        self.skip_newlines(self.pos)
    }

    fn seek(&mut self, pos: usize) {
        self.pos = pos;
    }

    /// The operator name when the tokens at the cursor are `( op )` — a bare
    /// parenthesized operator reference (Haskell 2010 §3.5). `None` otherwise,
    /// leaving the cursor untouched.
    ///
    /// The caller has already consumed the `(`, so the cursor is on the
    /// operator itself: the operator is `toks[cur]` and the `)` is `toks[cur +
    /// 1]`.
    fn bare_operator_ref(&self) -> Option<String> {
        let cur = self.cur();
        let close = self.toks.get(cur + 1).map(|t| &t.tok)?;
        if *close != Tok::RParen {
            return None;
        }
        bare_operator_name(&self.toks.get(cur)?.tok)
    }

    /// The operator name when the tokens at the cursor OPEN a right section —
    /// `( op expr )`, e.g. `(+ 1.0)` ≡ `\x -> x + 1.0` (Haskell 2010 §3.5).
    /// `None` otherwise, leaving the cursor untouched.
    ///
    /// `-` is excluded: `(- e)` is unary negation in Haskell (§3.5), never a
    /// subtraction section, so it falls through to the ordinary expression
    /// parser.
    fn right_section_operator(&self) -> Option<String> {
        let cur = self.cur();
        let op = bare_operator_name(&self.toks.get(cur)?.tok)?;
        if op == "-" {
            return None;
        }
        // A `)` straight after the operator is the BARE reference `(op)`,
        // handled by `bare_operator_ref`; sections need an operand.
        let next = self.toks.get(cur + 1).map(|t| &t.tok)?;
        if *next == Tok::RParen {
            return None;
        }
        Some(op)
    }

    /// Detect a LEFT section `(e op)` — `(1.0 +)`, `(++ xs)`'s mirror,
    /// `(xs ++)` — by scanning from the cursor to the matching `)` at paren
    /// depth 0. When the token immediately before that `)` is a bare operator,
    /// the group is a section: returns `(operator_name, operator_token_index)`.
    /// `None` for an ordinary parenthesized expression.
    ///
    /// The scan is necessary because the operator has no right operand, so no
    /// expression parser can consume the group; it also means the section is
    /// recognised before `e` is parsed, never after a failed parse.
    fn left_section_shape(&self) -> Option<(String, usize)> {
        let mut i = self.cur();
        let mut depth = 0usize;
        loop {
            let tok = self.toks.get(i)?;
            match tok.tok {
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen if depth == 0 => {
                    let op_idx = self.skip_newlines_back(i);
                    if op_idx <= self.cur() {
                        return None;
                    }
                    let op = bare_operator_name(&self.toks.get(op_idx)?.tok)?;
                    return Some((op, op_idx));
                }
                Tok::RParen | Tok::RBracket | Tok::RBrace => {
                    depth = depth.checked_sub(1)?;
                }
                Tok::Eof => return None,
                _ => {}
            }
            i += 1;
        }
    }

    /// The index of the last non-newline token before `i`, or `0`.
    fn skip_newlines_back(&self, i: usize) -> usize {
        let mut j = i;
        while j > 0 {
            j -= 1;
            if self.toks[j].tok != Tok::Newline {
                return j;
            }
        }
        0
    }

    /// Wrap a section's desugared body in the unary lambda that gives it a
    /// value, and — when the section is not itself an application argument —
    /// absorb any following atoms as its arguments, exactly like the bare
    /// `(op)` path does.
    fn finish_section(
        &mut self,
        start: usize,
        param: String,
        body: Expr,
        arg_list: bool,
    ) -> Result<Expr, CompileError> {
        let span = self.span_from(start);
        let callee = Expr::Lambda {
            param: Box::new(Param {
                name: param,
                span,
                bang: false,
            }),
            body: Box::new(body),
            span,
        };
        if !arg_list && is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0) {
            let mut args = Vec::new();
            while is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0) {
                args.push(self.parse_atom(true)?);
            }
            let span = self.span_from(start);
            return Ok(Expr::apply_to(callee, args, span));
        }
        Ok(callee)
    }

    /// One pattern, INCLUDING the infix cons form.
    ///
    /// `:` is `infixr 5` (Haskell 2010 §4.4.2), so `a : b : c` parses as
    /// `a : (b : c)`. It is handled HERE, above the atom, because it must work
    /// wherever a pattern is expected: the parenthesised case, a tuple component
    /// (`([], qa : qb)`), a λ parameter, a `case` alternative. Handling it only
    /// inside the `(`-arm — where it started — made `([], qa : qb)` a parse error
    /// ("expected RParen, found Colon"), which is exactly the shape a generated
    /// `Eq` arm for `data [a] = [] | a : [a]` produces.
    fn parse_pattern(&mut self) -> Result<Pattern, CompileError> {
        self.parse_pattern_infix(0)
    }

    /// Pattern-level infix operator parsing (Haskell 2010 §3.17/§4.4.2).
    /// Handles `:` (the list constructor, `infixr 5`) and user-defined
    /// constructor operators like `:*:` or `` `Pair` `` with their fixity.
    fn parse_pattern_infix(&mut self, min_bp: u8) -> Result<Pattern, CompileError> {
        let mut lhs = self.parse_pattern_atom()?;
        loop {
            let Some((op, l_bp, r_bp)) = self.peek_pattern_infix() else {
                break;
            };
            if l_bp < min_bp {
                break;
            }
            self.bump_pattern_op(&op)?;
            let rhs = self.parse_pattern_infix(r_bp)?;
            lhs = Pattern::Ctor(op, 0, vec![lhs, rhs]);
        }
        Ok(lhs)
    }

    /// The infix CONSTRUCTOR operator at the cursor, as `(spelling, l_bp, r_bp)`.
    /// Only a constructor operator can appear in a pattern: `:` or a symbol
    /// starting with `:` (Haskell 2010 §2.4 `consym`), or a backticked
    /// constructor identifier.
    fn peek_pattern_infix(&self) -> Option<(String, u8, u8)> {
        if self.peek().tok == Tok::Backtick {
            // The constructor name sits BETWEEN the backticks: read it from the
            // raw stream at `cur()`.
            let cur = self.cur();
            let name = match self.toks.get(cur + 1).map(|t| &t.tok) {
                Some(Tok::Ident(n)) => n.clone(),
                _ => return None,
            };
            let (l, r) = crate::fixity::fixity_of("!").binding_powers();
            return Some((name, l, r));
        }
        let spelling = match &self.peek().tok {
            Tok::Symbol(s) => s.clone(),
            Tok::Colon => ":".to_string(),
            _ => return None,
        };
        // Only constructor operators (`consym`: starts with `:`) may appear
        // in a pattern; `+`, `*` etc. are varsyms and invalid in patterns.
        if !spelling.starts_with(':') {
            return None;
        }
        let (l, r) = crate::fixity::fixity_of(&spelling).binding_powers();
        Some((spelling, l, r))
    }

    fn bump_pattern_op(&mut self, op: &str) -> Result<(), CompileError> {
        // A backticked operator is consumed as three tokens: backtick, name,
        // backtick. A symbolic one is a single token.
        if self.peek().tok == Tok::Backtick {
            self.bump(); // opening backtick
            let (name, _) = self.expect_ident()?;
            debug_assert_eq!(name, op);
            self.eat(&Tok::Backtick)?;
            Ok(())
        } else {
            self.bump();
            Ok(())
        }
    }

    fn parse_pattern_atom(&mut self) -> Result<Pattern, CompileError> {
        let t = self.peek().clone();
        match &t.tok {
            Tok::Wire => {
                self.bump();
                Ok(Pattern::Wild)
            }
            // `~pat` — irrefutable pattern (Haskell 2010 §3.17.2). Always
            // written attached (like `!pat`).
            Tok::Tilde => {
                let next = self.toks.get(self.cur() + 1).map(|x| x.span.start);
                if next != Some(t.span.end) {
                    return Err(self.error(
                        "an irrefutable pattern must be written `~pat` (no space after `~`)",
                    ));
                }
                self.bump();
                Ok(Pattern::Irrefutable(Box::new(self.parse_pattern_atom()?)))
            }
            // A negative literal pattern `-1` / `-1.5` (Haskell 2010 §3.17).
            Tok::Symbol(s) if s == "-" => {
                let next = self.toks.get(self.cur() + 1).cloned();
                match next {
                    Some(Token {
                        tok: Tok::Int(v), ..
                    }) => {
                        self.bump();
                        self.bump();
                        Ok(Pattern::NumericLit(crate::ast::NumericLit::Integer(
                            match v {
                                crate::ast::IntLit::Small(i) => crate::ast::IntLit::Small(-i),
                                crate::ast::IntLit::Big(b) => {
                                    crate::ast::IntLit::from_bigint(-(*b))
                                }
                            },
                        )))
                    }
                    Some(Token {
                        tok: Tok::FractionalLit(v, text),
                        ..
                    }) => {
                        self.bump();
                        self.bump();
                        Ok(Pattern::NumericLit(crate::ast::NumericLit::Fractional(
                            Box::new(-v.clone()),
                            format!("-{text}"),
                        )))
                    }
                    _ => Err(CompileError::Parse {
                        msg: "expected a numeric literal after `-` in a pattern".into(),
                        span: t.span,
                    }),
                }
            }
            Tok::Int(v) => {
                let v = v.clone();
                self.bump();
                Ok(Pattern::NumericLit(crate::ast::NumericLit::Integer(v)))
            }
            Tok::FractionalLit(v, text) => {
                self.bump();
                Ok(Pattern::NumericLit(crate::ast::NumericLit::Fractional(
                    Box::new(v.clone()),
                    text.clone(),
                )))
            }
            Tok::Str(s) => {
                // `String` is `[Char]`, and a string literal pattern is a
                // literal at that lifted type — matched by `(==)` at `[Char]`
                // (Haskell 2010 §3.17.2), never by constructor arms over its
                // characters.
                self.bump();
                Ok(Pattern::StrLit(s.clone()))
            }
            Tok::Ch(c) => {
                self.bump();
                Ok(Pattern::CharLit(*c))
            }
            Tok::Ident(name) => {
                // `true` / `false` are ALIASES of the constructors `True` /
                // `False`, so they are constructor patterns here — a lowercase
                // spelling must not silently become a fresh variable binding.
                let name = ctor_alias(name);
                let is_ctor = name.chars().next().is_some_and(|c| c.is_uppercase());
                self.bump();
                if is_ctor {
                    // A record pattern `R { f = p, … }` / `R {}` names fields
                    // by label; the written order is the match order (§3.17.2).
                    if self.peek().tok == Tok::LBrace {
                        return self.parse_record_pattern(&name);
                    }
                    let mut args = Vec::new();
                    while is_pattern_start(&self.peek().tok) {
                        args.push(self.parse_pattern()?);
                    }
                    Ok(Pattern::Ctor(name.to_string(), 0, args))
                } else {
                    // `xs@pat` — as-pattern (GHC spelling; adjacency required:
                    // no whitespace around `@`).
                    if self.peek().tok == Tok::At {
                        let at = self.peek().span;
                        let prev_end = t.span.end;
                        if at.start != prev_end {
                            return Err(CompileError::Parse {
                                msg: "there must be no whitespace before `@` in an as-pattern"
                                    .into(),
                                span: at,
                            });
                        }
                        self.bump(); // `@`
                        let next_start = self.toks.get(self.cur()).map(|x| x.span.start);
                        if next_start != Some(at.end) {
                            return Err(CompileError::Parse {
                                msg: "there must be no whitespace after `@` in an as-pattern"
                                    .into(),
                                span: at,
                            });
                        }
                        let inner = self.parse_pattern_atom()?;
                        return Ok(Pattern::As(name.to_string(), Box::new(inner)));
                    }
                    Ok(Pattern::Var(name.to_string()))
                }
            }
            Tok::LParen => {
                self.bump();
                // `()` — the UNIT constructor (Haskell 2010 §3.9: the empty tuple
                // IS the constructor of `data Unit = ()`). A pattern, so
                // `case () of { () -> … }` matches as `Just x` does.
                if self.peek().tok == Tok::RParen {
                    self.bump();
                    return Ok(Pattern::Ctor("()".to_string(), 0, Vec::new()));
                }
                // `(,) a b`, `(,,) a b c` — a TUPLE CONSTRUCTOR in PREFIX
                // position (Haskell 2010 §3.8: "Thus `(a,b,c)` and `(,,) a b c`
                // denote the same value"). The same spelling is accepted in
                // EXPRESSIONS already; a pattern needs it too, because a
                // generated `deriving` body matches the components
                // (`((,) a b, (,) qa qb)` is one way to write it).
                //
                // MEASURED before this arm: `case (1,2) of { (,) a b -> a }`
                // reported `expected RParen, found Identifier`, because the
                // parenthesised commas were read as a GROUPING and the
                // component names then had nowhere to go. The silent cost was
                // higher: `deriving (Eq)` for a tuple produced an instance with
                // NO methods, since its generated body did not parse.
                if self.peek().tok == Tok::Comma {
                    let mut commas = 0usize;
                    while self.peek().tok == Tok::Comma {
                        self.bump();
                        commas += 1;
                    }
                    self.eat(&Tok::RParen)?;
                    let ctor = crate::types::ty::tuple_ctor_name(commas + 1);
                    let mut args = Vec::new();
                    while is_pattern_start(&self.peek().tok) {
                        args.push(self.parse_pattern()?);
                    }
                    return Ok(Pattern::Ctor(ctor, 0, args));
                }
                // `((:) x xs)` — an OPERATOR used in PREFIX position as a
                // CONSTRUCTOR. Haskell 2010 §4.4.1 lets any operator stand in
                // prefix position when parenthesised, but in a PATTERN only a
                // `consym` can be a constructor, and `consym → : {symbol}`
                // (§4.2.1). So the spelling must START WITH `:`; `((!) x xs)`
                // is `Parse error in pattern: !` on GHC 9.10.3 (measured),
                // because `!` is a `varsym`.
                //
                // The unparenthesised `(: x xs)` is also a parse error on GHC —
                // the parentheses around the operator are what make it a
                // constructor reference.
                //
                // MEASURED on GHC 9.10.3: `((:) x xs)` parses as a PATTERN and
                // `((:+:) x y)` does too. rill accepted only the infix spelling,
                // so a generated `deriving` body for `data [a] = [] | a : [a]`
                // (§6.1.3) had no way to name the cons constructor.
                if let Some(op) =
                    bare_operator_name(&self.peek().tok).filter(|o| o.starts_with(':'))
                {
                    self.bump();
                    self.eat(&Tok::RParen)?;
                    let mut args = Vec::new();
                    while is_pattern_start(&self.peek().tok) {
                        args.push(self.parse_pattern()?);
                    }
                    return Ok(Pattern::Ctor(op.to_string(), 0, args));
                }
                let p = self.parse_pattern()?;
                // `(x, y)` — a TUPLE pattern (Haskell 2010 §3.17.3). It is a
                // constructor pattern on the pair type, which rill spells
                // `Tuple2`; the components are the constructor's fields, so
                // `\(x, y) -> x` and `f (x, y) = x` bind exactly what the
                // `Tuple2` record's selectors would read.
                if self.peek().tok == Tok::Comma {
                    let mut items = vec![p];
                    while self.peek().tok == Tok::Comma {
                        self.bump();
                        items.push(self.parse_pattern()?);
                    }
                    self.eat(&Tok::RParen)?;
                    // Each arity is its OWN constructor (Haskell 2010 §6.1.6),
                    // so `(a, b, c)` is `Tuple3 a b c`, never a nested pair.
                    let arity = items.len();
                    if arity > crate::types::ty::TUPLE_MAX_ARITY {
                        return Err(self.error(&format!(
                            "a tuple pattern may have at most {} components (Haskell 2010 \
                             §6.1.6 requires an arity of at least 15 and rill provides no \
                             constructor above it); this one has {arity}",
                            crate::types::ty::TUPLE_MAX_ARITY
                        )));
                    }
                    return Ok(Pattern::Ctor(
                        crate::types::ty::tuple_ctor_name(arity),
                        0,
                        items,
                    ));
                }
                // `(x : xs)` needs no arm here: the infix `:` is consumed by
                // `parse_pattern` before this atom returns.
                self.eat(&Tok::RParen)?;
                Ok(p)
            }
            // `[...]` — a LIST pattern: `[]` is the empty list, `[p1, p2]` is
            // the right-nested `:` chain `p1 : p2 : []` (Haskell 2010 §3.17).
            Tok::LBracket => {
                self.bump();
                if self.peek().tok == Tok::RBracket {
                    self.bump();
                    return Ok(Pattern::Ctor("[]".to_string(), 0, Vec::new()));
                }
                let mut items = Vec::new();
                loop {
                    items.push(self.parse_pattern()?);
                    if self.peek().tok == Tok::Comma {
                        self.bump();
                        continue;
                    }
                    break;
                }
                self.eat(&Tok::RBracket)?;
                let mut acc = Pattern::Ctor("[]".to_string(), 0, Vec::new());
                for item in items.into_iter().rev() {
                    acc = Pattern::Ctor(":".to_string(), 0, vec![item, acc]);
                }
                Ok(acc)
            }
            Tok::Bang => {
                // A bang pattern is always written attached: `!x`, `!Just y`.
                if !is_attached_bang(self.toks, self.cur()) {
                    return Err(
                        self.error("a bang pattern must be written `!pat` (no space after `!`)")
                    );
                }
                self.bump();
                Ok(Pattern::Bang(Box::new(self.parse_pattern()?)))
            }
            _ => Err(CompileError::Parse {
                msg: format!("expected a pattern, found {:?}", t.tok),
                span: t.span,
            }),
        }
    }

    /// Parse one λ-parameter: the `Param` the λ binds, plus the PATTERN when
    /// the parameter is not a bare variable.
    ///
    /// Haskell 2010 §3.3 gives a λ the form `\apat -> e`, so `\(x, y) -> …`
    /// is legal and destructures. A variable parameter answers `None` — the
    /// ordinary λ case — and a destructuring one answers `Some(pattern)` along
    /// with the `$`-prefixed name the λ binds, which the caller turns into the
    /// `case` the pattern denotes.
    fn parse_lambda_param(&mut self) -> Result<(Param, Option<Pattern>), CompileError> {
        let starts_pattern = match &self.peek().tok {
            Tok::LParen
            | Tok::LBracket
            | Tok::Int(_)
            | Tok::FractionalLit(..)
            | Tok::Str(_)
            | Tok::Ch(_)
            | Tok::Tilde => true,
            Tok::Symbol(s) if s == "-" => true,
            // `!x` is a BANG PARAMETER (parse_param), not a bang PATTERN: the
            // marker belongs on `Param.bang` so the fragment forces on entry
            // and the parameter keeps its name (`\!x -> …`). Routing it through
            // `parse_apat` renamed the parameter to `$\…` and lost the bang.
            Tok::Bang => false,
            Tok::Ident(n) if n.chars().next().is_some_and(char::is_uppercase) => true,
            Tok::Ident(_) => {
                // `xs@pat` is an as-pattern PARAMETER, not a plain variable
                // followed by a stray `@`.
                self.toks
                    .get(self.cur() + 1)
                    .map(|t| t.tok == Tok::At)
                    .unwrap_or(false)
            }
            _ => false,
        };
        if !starts_pattern {
            let param = self.parse_param()?;
            return Ok((param, None));
        }
        let span = self.peek().span;
        let pat = self.parse_apat()?;
        // `$` cannot begin a source identifier, so the binding name is
        // unreachable from the program text.
        let name = format!("$\\{}", span.start);
        let param = Param {
            name,
            span,
            bang: false,
        };
        Ok((param, Some(pat)))
    }

    /// Parse one parameter: `x` or a bang parameter `!x`. The argument of a
    /// bang parameter is forced to WHNF on application entry.
    fn parse_param(&mut self) -> Result<Param, CompileError> {
        if self.peek().tok == Tok::Bang && !is_attached_bang(self.toks, self.cur()) {
            return Err(self.error("a bang parameter must be written `!name` (no space after `!`)"));
        }
        let bang_span = if self.peek().tok == Tok::Bang {
            Some(self.bump().span)
        } else {
            None
        };
        let (name, name_span) = if self.peek().tok == Tok::Wire {
            // `_` is a WILDCARD pattern (Haskell 2010 §3.17), legal wherever a
            // pattern is: `\_ -> e` and `f _ = e` bind nothing. `_` is a
            // reserved identifier, never a usable name, so it needs no fresh
            // spelling here — `Param { name: "_" }` already means "binds
            // nothing" to every consumer (the fragment skips it, `reduce`
            // refuses to substitute into it).
            let t = self.bump();
            ("_".to_string(), t.span)
        } else {
            self.expect_ident()?
        };
        let span = match bang_span {
            Some(s) => s.merge(name_span),
            None => name_span,
        };
        Ok(Param {
            name,
            span,
            bang: bang_span.is_some(),
        })
    }

    /// True when a `Newline` layout separator sits immediately after the last
    /// consumed token, i.e. the next non-newline token begins a new line. The
    /// offside rule compares that token's column against the enclosing layout
    /// context to decide whether it continues the block or closes it.

    /// True when the next token opens a fresh layout item in an offside block
    /// whose first item starts at `layout_col`: it begins a new line at the
    /// same column (or deeper).

    /// True when an offside block's layout context closes before the next
    /// token: a line indented less than the block's column.

    /// Whether the next token closes the enclosing layout context because it
    /// starts a new line indented less than the declaration's offside column.
    ///
    /// Used by the type parser while a top-level `::` signature is being read:
    /// a signature ends at the next declaration, so a juxtaposed type
    /// application (`Double f x` out of `f :: Double` followed by `f x = …`) must
    /// not swallow that declaration's head. Inside one source LINE a type may
    /// still continue (`Tuple2 Int\n    Int` stays one application).

    fn span_from(&self, start: usize) -> Span {
        if self.pos > 0 {
            Span::new(start, self.toks[self.pos - 1].span.end)
        } else {
            Span::new(start, start)
        }
    }

    fn error(&self, msg: &str) -> CompileError {
        CompileError::Parse {
            msg: msg.into(),
            span: self.peek().span,
        }
    }

    fn parse_module(&mut self) -> Result<Module, CompileError> {
        let mut mode = Mode::default();
        let mut mode_explicit = false;
        loop {
            if !matches!(self.peek().tok, Tok::Pragma { .. }) {
                break;
            }
            let token = self.bump();
            match token.tok {
                Tok::Pragma { name, value } => {
                    if name == "MODE" {
                        mode_explicit = true;
                        // `realtime` turns the hard real-time restrictions ON;
                        // it is the ONLY pragma that changes anything, because
                        // Haskell 2010 (no restrictions) is the default.
                        //
                        // `complete` is accepted as an explicit way to say "the
                        // default". `strict` is NOT: it was the old name of the
                        // restriction, and keeping it would name one mode two
                        // ways — the ambiguity this rename exists to remove.
                        match value.as_str() {
                            "realtime" => mode = Mode::Realtime,
                            // Eager evaluation WITHOUT the recursion ban: the
                            // bound is the pre-allocated arena (a clean fault on
                            // overflow), not the call stack.
                            "relaxed-rt" => mode = Mode::RelaxedRT,
                            "complete" => mode = Mode::Complete,
                            other => {
                                return Err(CompileError::Pragma {
                                    msg: format!(
                                        "unknown MODE value `{other}` (expected `realtime` or \
                                         `complete`)"
                                    ),
                                    span: token.span,
                                })
                            }
                        }
                    } else {
                        return Err(CompileError::Pragma {
                            msg: format!("unknown pragma `{name}` (expected `MODE`)"),
                            span: token.span,
                        });
                    }
                }
                _ => unreachable!("pragma token expected"),
            }
        }
        // THE MODULE HEADER (Haskell 2010 §5.1): `module Main where …`.
        //
        // Parsed for its NAME only — the export list is not enforced yet, and
        // `where` after the name is consumed as the block opener. A source with
        // no header has `module: None`, which the runner reads as `Main` (GHC
        // 9.10.3 measures that: a headerless file compiles as `Main`).
        // The header's EXPORT LIST, when written (`module M (x, y) where …`).
        // `None` = no list (export everything, §5.2); `Some(vec![])` = an empty
        // list (`module M () where`), which exports nothing. Parsed for real:
        // it is the module's SURFACE, so a name it lists must be a declaration
        // of this module (checked at lowering).
        let mut exports: Option<Vec<String>> = None;
        // §5.2 form 2: the members each written entry attaches to its name.
        // `exports` keeps one flat string per entry, so this is where
        // `Foldable(length, sum)` keeps its METHOD LIST.
        let mut export_members: Vec<crate::ast::ImportItem> = Vec::new();
        let module = if self.peek().tok == Tok::KwModule {
            self.bump();
            let (name, _) = self.expect_ident()?;
            // A dotted name (`Data.List`) is one module NAME; rill has no
            // hierarchy, so the dots join into the name the diagnostics report.
            let mut name = name;
            while self.peek().tok == Tok::Dot {
                self.bump();
                let (part, _) = self.expect_ident()?;
                name.push('.');
                name.push_str(&part);
            }
            // The EXPORT LIST (`module M (x, y) where`). Each entry is a name;
            // `Type (..)` and `Type (a, b)` forms list the name plus its
            // constructors/methods, and only the NAME is what an importer
            // selects (the members travel with it, as §5.2 defines).
            if self.peek().tok == Tok::LParen {
                self.bump();
                let mut listed: Vec<String> = Vec::new();
                if self.peek().tok != Tok::RParen {
                    loop {
                        // A PARENTHESISED OPERATOR is a name: `(!)` is the
                        // array accessor, spelled with brackets because an
                        // operator cannot start an identifier (§4.4.2). §5.2's
                        // list names entities, and an operator is one.
                        if self.peek().tok == Tok::LParen {
                            self.bump();
                            let op = if let Some(spelled) = bare_operator_name(&self.peek().tok) {
                                self.bump();
                                spelled.to_string()
                            } else {
                                self.expect_ident()?.0
                            };
                            self.eat(&Tok::RParen)?;
                            listed.push(op);
                            if self.peek().tok == Tok::Comma {
                                self.bump();
                                continue;
                            }
                            break;
                        }
                        // §5.2 form 3: `module M` re-exports EVERY entity `M`
                        // exports. The entry is recorded with the marker
                        // `exports_name` recognises, so one list holds both
                        // declared names and re-exports.
                        if self.peek().tok == Tok::KwModule {
                            self.bump();
                            let (mname, _) = self.expect_ident()?;
                            let mut full = mname;
                            while self.peek().tok == Tok::Dot {
                                self.bump();
                                let (part, _) = self.expect_ident()?;
                                full.push('.');
                                full.push_str(&part);
                            }
                            listed.push(crate::types::ty::reexport_entry(&full));
                            if self.peek().tok == Tok::Comma {
                                self.bump();
                                continue;
                            }
                            break;
                        }
                        let (name, _) = self.expect_ident()?;
                        let mut name = name;
                        while self.peek().tok == Tok::Dot {
                            self.bump();
                            let (part, _) = self.expect_ident()?;
                            name.push('.');
                            name.push_str(&part);
                        }
                        listed.push(name.clone());
                        // §5.2 form 2 — `T(..)` and `T(m1, …, mn)` — is READ,
                        // not skipped. It used to be consumed token by token
                        // and discarded, so the surface it states was lost:
                        // a written `Foldable(length, sum)` exported the class
                        // and NOT ONE METHOD. §5.2 turns the parenthesised part
                        // into the entity's subordinate names, which is exactly
                        // what an importer's `T(..)` spec means, so the same
                        // shape is used here.
                        let mut all_members = false;
                        let mut members: Vec<String> = Vec::new();
                        if self.peek().tok == Tok::LParen {
                            self.bump();
                            if self.peek().tok == Tok::Dot
                                || matches!(&self.peek().tok, Tok::Symbol(s) if s == "..")
                            {
                                // `(..)` — accept both the single `..` symbol
                                // and two `.` tokens.
                                if self.peek().tok == Tok::Dot {
                                    self.bump();
                                    self.bump();
                                } else {
                                    self.bump();
                                }
                                all_members = true;
                                self.eat(&Tok::RParen)?;
                            } else {
                                loop {
                                    // A member may be an OPERATOR
                                    // (`Num((+), (-))`), so the parenthesised
                                    // spelling is accepted here too.
                                    if self.peek().tok == Tok::LParen {
                                        self.bump();
                                        let op = match bare_operator_name(&self.peek().tok) {
                                            Some(op) => op,
                                            None => {
                                                return Err(self.error(
                                                    "an export list may name an operator here",
                                                ))
                                            }
                                        };
                                        self.bump();
                                        self.eat(&Tok::RParen)?;
                                        members.push(op.to_string());
                                    } else {
                                        let (m, _) = self.expect_ident()?;
                                        members.push(m);
                                    }
                                    if self.peek().tok == Tok::Comma {
                                        self.bump();
                                        continue;
                                    }
                                    break;
                                }
                                self.eat(&Tok::RParen)?;
                            }
                            export_members.push(crate::ast::ImportItem {
                                name: name.clone(),
                                all_members,
                                members,
                            });
                        }
                        if self.peek().tok == Tok::Comma {
                            self.bump();
                            continue;
                        }
                        break;
                    }
                }
                self.eat(&Tok::RParen)?;
                exports = Some(listed);
            }
            self.eat(&Tok::KwWhere)?;
            Some(name)
        } else {
            None
        };
        // THE IMPORT DECLARATIONS (Haskell 2010 §5.1: `impdecls` precede
        // `topdecls`). They are a MODULE-HEADER form, so they are parsed here
        // rather than as `Decl`s: §5.3 forbids one inside a `let`/`where`, and
        // keeping them out of `Decl` means no walk over declarations must skip
        // them.
        // THE MODULE BODY IS A BRACED BLOCK by now (Haskell 2010 §10.3): the
        // layout pass inserted `{`/`;`/`}` for it whether the file had a
        // `module … where` header or not, so this reads ONE form.
        //
        // The brace comes BEFORE the imports: §5.1 puts `impdecls` INSIDE the
        // module body, so the layout context opens first and its items are the
        // imports followed by the declarations.
        let body_braced = self.peek().tok == Tok::LBrace;
        if body_braced {
            self.bump();
        }
        let mut imports: Vec<crate::ast::ImportDecl> = Vec::new();
        while self.peek_import_keyword() {
            imports.push(self.parse_import_decl()?);
            if self.peek().tok == Tok::Semi {
                self.bump();
            }
        }
        let mut decls = Vec::new();
        loop {
            self.skip_pending_guard_rbrace();
            if self.peek().tok == Tok::Eof || self.peek().tok == Tok::RBrace {
                break;
            }
            decls.push(self.parse_top_def()?);
            if self.peek().tok == Tok::Semi {
                self.bump();
            }
        }
        if body_braced && self.peek().tok == Tok::RBrace {
            self.bump();
        }
        // AN EMPTY MODULE IS LEGAL (Haskell 2010 §5.1: a module declares what it
        // declares, and declaring nothing is not an error). This check used to
        // reject it, and the compiler's own modules worked around the rejection
        // by ending their text with a dummy binding (`__prelude_end = ()`) whose
        // only purpose was to make the list non-empty. A requirement that exists
        // only to satisfy the parser is not a requirement of the language.
        Ok(Module {
            module,
            exports,
            export_members,
            imports,
            mode,
            mode_explicit,
            decls,
        })
    }

    /// Whether the next token begins an `import` declaration.
    ///
    /// `import` is NOT a reserved identifier (Haskell 2010 §5.3: "the terminal
    /// symbols `as`, `qualified` and `hiding` are each a varid rather than a
    /// reservedid" — and `import` itself is a module-header keyword, so §5.1
    /// places it where no expression can occur). Keeping it an IDENTIFIER means
    /// a program may still define a value named `import`, exactly as GHC allows
    /// one named `as`; the position, not the spelling, decides which it is.
    fn peek_import_keyword(&self) -> bool {
        matches!(&self.peek().tok, Tok::Ident(n) if n == "import")
    }

    /// One `import` declaration — Haskell 2010 §5.3:
    ///
    ///     impdecl -> import [qualified] modid [as modid] [impspec]
    ///
    /// `qualified`, `as` and `hiding` are varids (§5.3), so they are matched by
    /// SPELLING here and remain usable as ordinary identifiers elsewhere.
    fn parse_import_decl(&mut self) -> Result<crate::ast::ImportDecl, CompileError> {
        let start = self.peek().span.start;
        self.bump(); // `import`
        let mut qualified = false;
        if matches!(&self.peek().tok, Tok::Ident(n) if n == "qualified") {
            self.bump();
            qualified = true;
        }
        let module = self.parse_module_name()?;
        // `as A` — the local qualifier (§5.3.3). Legal on an unqualified import
        // too, where it brings in BOTH `x` and `A.x`.
        let mut alias = None;
        if matches!(&self.peek().tok, Tok::Ident(n) if n == "as") {
            self.bump();
            alias = Some(self.parse_module_name()?);
        }
        let mut spec = None;
        let mut hiding = false;
        if matches!(&self.peek().tok, Tok::Ident(n) if n == "hiding") {
            self.bump();
            hiding = true;
        }
        if self.peek().tok == Tok::LParen {
            self.bump();
            let mut items: Vec<crate::ast::ImportItem> = Vec::new();
            if self.peek().tok != Tok::RParen {
                loop {
                    // §5.2/§5.3.1: an import or export item is a `qvarid`, and
                    // a `qvarid` includes a SYMBOLIC name in parentheses —
                    // `hiding ((%))`, `(++)`. Only `expect_ident` was consulted,
                    // so an operator could not be named at all: MEASURED,
                    // `import Prelude hiding ((%))` was `expected identifier,
                    // found Percent`, which left no way for a program to hide
                    // the `%` it redefines (this is the very case §5.6.2's
                    // `hiding (null)` prescribes for ordinary names).
                    let name = if self.peek().tok == Tok::LParen {
                        self.bump();
                        let op = match bare_operator_name(&self.peek().tok) {
                            Some(op) => op,
                            None => {
                                return Err(
                                    self.error("an import/export list may name an operator here")
                                )
                            }
                        };
                        self.bump();
                        self.eat(&Tok::RParen)?;
                        op.to_string()
                    } else {
                        self.expect_ident()?.0
                    };
                    let mut all_members = false;
                    let mut members: Vec<String> = Vec::new();
                    // `T(..)` or `T(C1, C2)`: the members are §5.2's subordinate
                    // names and they travel WITH the entity, which is why the
                    // list is parsed and only `all_members` changes meaning.
                    if self.peek().tok == Tok::LParen {
                        self.bump();
                        if self.peek().tok == Tok::Dot
                            || matches!(&self.peek().tok, Tok::Symbol(s) if s == "..")
                        {
                            // `(..)` — the lexer may spell the two dots as one
                            // symbol token `..` or as two `Dot` tokens.
                            if self.peek().tok == Tok::Dot {
                                self.bump();
                                self.bump();
                            } else {
                                self.bump();
                            }
                            all_members = true;
                            self.eat(&Tok::RParen)?;
                        } else {
                            loop {
                                let (m, _) = self.expect_ident()?;
                                members.push(m);
                                if self.peek().tok == Tok::Comma {
                                    self.bump();
                                    continue;
                                }
                                break;
                            }
                            self.eat(&Tok::RParen)?;
                        }
                    }
                    items.push(crate::ast::ImportItem {
                        name,
                        all_members,
                        members,
                    });
                    if self.peek().tok == Tok::Comma {
                        self.bump();
                        continue;
                    }
                    break;
                }
            }
            self.eat(&Tok::RParen)?;
            spec = Some(crate::ast::ImportSpec { hiding, items });
        } else if hiding {
            return Err(self.error("`hiding` must be followed by an import list"));
        }
        Ok(crate::ast::ImportDecl {
            module,
            qualified,
            alias,
            spec,
            span: Span::new(start, self.peek().span.start),
        })
    }

    /// A module NAME — one or more upper-case identifiers joined by dots
    /// (Haskell 2010 §5: `modid -> {conid .} conid`).
    fn parse_module_name(&mut self) -> Result<String, CompileError> {
        let (first, _) = self.expect_ident()?;
        let mut name = first;
        while self.peek().tok == Tok::Dot {
            self.bump();
            let (part, _) = self.expect_ident()?;
            name.push('.');
            name.push_str(&part);
        }
        Ok(name)
    }

    fn parse_top_def(&mut self) -> Result<Decl, CompileError> {
        let t = self.peek().clone();
        match t.tok {
            Tok::KwData => return self.parse_data_def(),
            Tok::KwType => return self.parse_type_alias_def(),
            Tok::KwNewtype => return self.parse_newtype_def(),
            Tok::KwClass => return self.parse_class_def(),
            Tok::KwInstance => return self.parse_instance_def(),
            Tok::KwForeign => return self.parse_foreign_def(),
            _ => {}
        }
        let start = self.peek().span.start;
        // A leading bang marker (`let !x = e`) marks the binding itself: the
        // right-hand side is forced to WHNF at the binding point.
        let bang = if self.peek().tok == Tok::Bang {
            if !is_attached_bang(self.toks, self.cur()) {
                return Err(
                    self.error("a bang binding must be written `!name` (no space after `!`)")
                );
            }
            self.bump();
            true
        } else {
            false
        };
        let mut head_was_parenthesized_op = false;
        // A PATTERN BINDING: the left-hand side is a pattern, not a name.
        //
        // Haskell 2010 §4.4.3 makes `pat = rhs` one of the two forms a binding
        // takes, and the general one: `x = e` binds the variable pattern `x`,
        // `f p = e` is a name applied to a pattern, and `(q, r) = e` binds a
        // constructor pattern. Only the third was not expressible, and it is
        // what the Report's `Integral` defaults use
        // (`where (q, r) = quotRem n d`).
        //
        // Decided by LOOKAHEAD because `(a, b)` and `(++)` start alike: an
        // operator head closes its parens right after the operator
        // (`(++) x y = e`), while a pattern head has a separator or an
        // argument after the first name (`(q, r) = e`). Only `Tok::LParen`
        // needs the decision; every other pattern form (a constructor, a
        // literal) cannot be confused with an operator head.
        // A PATTERN BINDING: `pat = rhs` where `pat` is a CONSTRUCTOR
        // application (`Just x`, `R { f = g }`) or a parenthesized pattern.
        // A VAR pattern (`x = e`) is the ordinary function/value form handled
        // below, so only a non-variable head reaches here.
        //
        // Decided by LOOKAHEAD: `Just x = e` and `just x = e` are identical in
        // shape, so the HEAD'S SPELLING decides — an upper-case head is a
        // CONSTRUCTOR (Haskell 2010 §4.1.2), and a constructor cannot be the
        // name of a binding.
        // A CONSTRUCTOR head means the binding's pattern is the whole head:
        // `Just x = e`. Everything after the constructor name is the pattern's
        // own arguments, so no separate decision is needed.
        //
        // A lower-case head stays a definition (`f x = e`), even though `f x`
        // is ALSO a valid pattern — the two are distinguished by §4.1.2's
        // constructor convention, which is the only thing that can tell them
        // apart.
        let is_ctor_head = matches!(&self.peek().tok, Tok::Ident(n)
            if n.chars().next().is_some_and(|c| c.is_ascii_uppercase()));
        if (self.peek().tok == Tok::LParen && !self.looks_like_operator_head()) || is_ctor_head {
            // ONE binding per call: the enclosing block loop (`where`, `let`,
            // a top level) owns the separator, exactly as it does for an
            // equation. Consuming `;` here as well would eat the next
            // declaration's lead.
            let start = self.peek().span.start;
            // The WHOLE pattern, with a constructor's arguments: `Just x` is
            // `Ctor("Just", [Var "x"])`, and stopping at one `apat` left the
            // `x` to be read as an EQUATION argument (which is how
            // `let Just x = e` used to become a function named `Just`).
            let pat = self.parse_pattern()?;
            // The right-hand side stops at `in`: a `let` body is delimited by
            // it, and `parse_expr` would otherwise keep consuming (`in` is not
            // an operator, but the CST's application chain reads it as an
            // argument position). `false` keeps the top-level tuple operator.
            let eq = self.parse_one_equation(Vec::new(), self.peek().span.start)?;
            // The RHS is an ordinary equation body — `= e`, guarded
            // alternatives, a `where` block. A guard can fail, so the body is
            // the `Match` those alternatives denote; an unconditional body has
            // exactly one `None` guard and needs no match at all.
            let rhs = if eq.guards.len() == 1 && eq.guards[0].0.is_empty() {
                let mut body = eq.guards[0].1.clone();
                if !eq.where_decls.is_empty() {
                    body = crate::ast::Expr::Let {
                        decls: eq.where_decls.clone(),
                        body: Box::new(body),
                        span: eq.span,
                    };
                }
                body
            } else {
                crate::ast::Expr::Match {
                    scrutinee: Box::new(crate::ast::Expr::Void(Span::new(0, 0))),
                    arms: vec![crate::ast::MatchArm {
                        pattern: crate::ast::Pattern::Wild,
                        guards: eq.guards.clone(),
                        span: eq.span,
                    }],
                    span: eq.span,
                }
            };
            return Ok(Decl::PatternBinding {
                module: self.module_id,
                bindings: vec![(pat, rhs)],
                span: self.span_from(start),
            });
        }
        let name = match &self.peek().tok {
            Tok::Ident(n) => {
                let n = n.clone();
                self.bump();
                n
            }
            // A parenthesized operator definition head — `(++) a b = …`
            // (Haskell 2010 §4.4.2 defines `++` as an ordinary function, so a
            // program must be able to bind and reference it by that name).
            Tok::LParen => {
                self.bump();
                let op = match bare_operator_name(&self.peek().tok) {
                    Some(name) => name.to_string(),
                    None => {
                        let found = self.peek().tok.clone();
                        return Err(CompileError::Parse {
                            msg: format!(
                                "expected an operator name between parentheses, found {found:?}"
                            ),
                            span: self.peek().span,
                        });
                    }
                };
                self.bump();
                self.eat(&Tok::RParen)?;
                head_was_parenthesized_op = true;
                op
            }
            other => {
                return Err(CompileError::Parse {
                    msg: format!("expected definition name, found {other:?}"),
                    span: self.peek().span,
                })
            }
        };
        // A SIGNATURE binds no arguments: `f :: T` is a type annotation, and the
        // name is complete as soon as `::` follows. Gathering patterns first
        // consumed the type's own opening tokens — `f :: [] Int -> Int` read the
        // `[]` as a PATTERN ARGUMENT and then reported `expected Eq, found
        // ThinArrow`. Haskell 2010 §4.4.1 makes `f :: T` and `f pat = e`
        // distinct productions, so the check belongs before the pattern loop.
        let starts_with_sig = self.peek().tok == Tok::DoubleColon;
        // An INFIX equation head: `a <+> b = e` (Haskell 2010 §4.4.3.1 gives
        // `funlhs → pat varop pat`). The rule is total for exactly TWO atom
        // operands — `(qop) a b = e` is what it means — so it needs NO fixity
        // table: there is nothing to group.
        //
        // Only a BARE name head can start this form. A parenthesized head
        // (`(++) a b = …`) has already named the operator, and an operator
        // arriving after argument patterns has no `apat` to its right that the
        // grammar could accept (GHC 9.10.3: `Parse error in pattern: f`).
        let (name, patterns, pattern_spans) = if !head_was_parenthesized_op
            && !starts_with_sig
            && self.peek().tok != Tok::Eq
            && self.peek().tok != Tok::Pipe
        {
            if let Some(op) = self.infix_equation_operator()? {
                // Right operand: exactly ONE `apat`, so a chain such as
                // `x + y * z = e` stops at the second operator and is rejected
                // below (GHC rejects the same program as a pattern error).
                let span = self.peek().span;
                let right = self.parse_apat()?;
                if self.peek().tok != Tok::Eq && self.peek().tok != Tok::Pipe {
                    return Err(self.error(&format!(
                        "`{}` here is not a pattern: an infix equation takes exactly \
                         two argument patterns (`pat op pat = …`)",
                        op
                    )));
                }
                (
                    op,
                    vec![Pattern::Var(name), right],
                    vec![Span::new(start, start), span],
                )
            } else {
                let (patterns, pattern_spans) = self.parse_equation_arg_patterns()?;
                (name, patterns, pattern_spans)
            }
        } else {
            // Argument patterns of the equation (Haskell 2010 §4.4.3): any pattern,
            // not only a bare name — `f 0.0 = …`, `f (Just x) = …`, `f _ = …`.
            let (patterns, pattern_spans) = if starts_with_sig {
                (Vec::new(), Vec::new())
            } else {
                self.parse_equation_arg_patterns()?
            };
            (name, patterns, pattern_spans)
        };
        // An operator arriving AFTER argument patterns cannot form an infix head:
        // `funlhs → pat varop pat` wants a pattern on the left, and `f x` is a
        // function head. GHC 9.10.3 reports `Parse error in pattern: f`.
        let bang_marker = self.peek().tok == Tok::Bang && is_attached_bang(self.toks, self.cur());
        if !bang_marker
            && !patterns.is_empty()
            && (bare_operator_name(&self.peek().tok).is_some() || self.peek().tok == Tok::Backtick)
        {
            return Err(self.error(
                "an operator here is not a pattern: a definition head is either \
                 `name pats = …` or the infix form `pat op pat = …`, not both",
            ));
        }
        // A separated `!` cannot appear in a definition head (the head is a
        // name plus patterns, never an operator expression), so it is always a
        // mistyped bang parameter.
        if self.peek().tok == Tok::Bang {
            return Err(self.error("a bang parameter must be written `!name` (no space after `!`)"));
        }
        // A bang binding marks a single variable, not a function: the force
        // applies to the bound VALUE, and a curried `\x -> …` RHS has none to
        // force at the binding point (GHC rejects `!f x = e` for the same
        // reason).
        if bang && !patterns.is_empty() {
            return Err(CompileError::Parse {
                msg: "a bang binding must bind a single variable (`!x = e`), not a function (`!f x = e`)"
                    .into(),
                span: Span::new(start, self.span_from(start).end),
            });
        }
        // Optional `:: TypeExpr` signature annotation (Haskell 2010). Typing is
        // still inferred (HM); the signature is a hint/constraint checked by a
        // later task.
        let mut sig = None;
        if self.peek().tok == Tok::DoubleColon {
            self.bump();
            // A signature ends where the next declaration begins (Haskell
            // layout). Track the declaration's offside column so a juxtaposed
            // type application cannot swallow the following head.
            sig = Some(self.parse_sig_type()?);
            // A STANDALONE signature — `f :: T;` with no `=` — declares the type
            // of the binding(s) that follow. It carries no body, so it is
            // recorded separately and attached to its group by the desugar pass
            // (Haskell 2010 §4.4.1).
            if self.peek().tok != Tok::Eq && self.peek().tok != Tok::Pipe {
                if !patterns.is_empty() {
                    return Err(CompileError::Parse {
                        msg: "a standalone signature has no argument patterns before `::` \
                              (write `f :: T;` on its own line)"
                            .into(),
                        span: Span::new(start, self.span_from(start).end),
                    });
                }
                return Ok(Decl::Signature {
                    module: self.module_id,
                    name,
                    sig: sig.expect("the signature was just parsed"),
                    span: self.span_from(start),
                });
            }
        }
        self.parse_equations(bang, name, patterns, pattern_spans, sig, start)
    }

    /// The argument patterns of a definition head, in source order, with each
    /// argument's own span.
    ///
    /// The head is one or more patterns terminated by `=`, `|`, or `::`. A
    /// parenthesized pattern (`f (Just x) = …`) is one argument, so the
    /// pattern parser consumes it whole.
    fn parse_equation_arg_patterns(&mut self) -> Result<(Vec<Pattern>, Vec<Span>), CompileError> {
        let mut patterns = Vec::new();
        let mut spans = Vec::new();
        while self.at_equation_arg_start() {
            let span = self.peek().span;
            patterns.push(self.parse_apat()?);
            spans.push(span);
        }
        Ok((patterns, spans))
    }

    /// The operator token that makes this head an INFIX equation (Haskell 2010
    /// §4.4.3.1: `funlhs → pat varop pat`), consumed, or `None` when the head is
    /// an ordinary function definition.
    ///
    /// Backticks name the operator themselves (`` a `plus` b = … ``), so they
    /// consume three tokens and answer the name between them.
    fn infix_equation_operator(&mut self) -> Result<Option<String>, CompileError> {
        if self.peek().tok == Tok::Backtick {
            self.bump();
            let (name, _) = self.expect_ident()?;
            self.eat(&Tok::Backtick)?;
            return Ok(Some(name));
        }
        // `!` is BOTH the infix index operator and the strictness marker, and the
        // ATTACHMENT decides which: `f !x = …` has a bang PARAMETER (one space
        // before `!`, none after), while `a ! i = …` has the operator. Reading
        // the attached form as an operator made every bang parameter unbound.
        if self.peek().tok == Tok::Bang && is_attached_bang(self.toks, self.cur()) {
            return Ok(None);
        }
        Ok(bare_operator_name(&self.peek().tok).map(|op| {
            let op = op.to_string();
            self.bump();
            op
        }))
    }

    /// One equation LHS argument: an **atomic** pattern (Haskell 2010 §4.4.3.1
    /// gives each argument position an `apat`).
    ///
    /// The distinction matters because a constructor pattern with ARGUMENTS must
    /// be parenthesized: `f (Just x) = …` is one argument, while `f Just x = …`
    /// is two (a bare nullary-shaped `Just` and `x`, which the constructor's
    /// arity then rejects). `myAnd True y = …` is therefore two arguments, with
    /// `True` a nullary constructor pattern.
    fn parse_apat(&mut self) -> Result<Pattern, CompileError> {
        let t = self.peek().clone();
        match &t.tok {
            Tok::Bang => {
                if !is_attached_bang(self.toks, self.cur()) {
                    return Err(
                        self.error("a bang pattern must be written `!pat` (no space after `!`)")
                    );
                }
                self.bump();
                Ok(Pattern::Bang(Box::new(self.parse_apat()?)))
            }
            Tok::Tilde => {
                let next = self.toks.get(self.cur() + 1).map(|x| x.span.start);
                if next != Some(t.span.end) {
                    return Err(self.error(
                        "an irrefutable pattern must be written `~pat` (no space after `~`)",
                    ));
                }
                self.bump();
                Ok(Pattern::Irrefutable(Box::new(self.parse_apat()?)))
            }
            Tok::LParen => {
                // A parenthesized pattern is ONE `apat`; `parse_pattern_atom`
                // handles unit, tuples, parenthesized operator refs, and
                // grouping (its inner `parse_pattern` handles infix forms).
                self.parse_pattern_atom()
            }
            // `[]` / `[p1, p2]` — list patterns.
            Tok::LBracket => {
                self.bump();
                if self.peek().tok == Tok::RBracket {
                    self.bump();
                    return Ok(Pattern::Ctor("[]".to_string(), 0, Vec::new()));
                }
                let mut items = Vec::new();
                loop {
                    items.push(self.parse_pattern()?);
                    if self.peek().tok == Tok::Comma {
                        self.bump();
                        continue;
                    }
                    break;
                }
                self.eat(&Tok::RBracket)?;
                let mut acc = Pattern::Ctor("[]".to_string(), 0, Vec::new());
                for item in items.into_iter().rev() {
                    acc = Pattern::Ctor(":".to_string(), 0, vec![item, acc]);
                }
                Ok(acc)
            }
            Tok::Int(_) | Tok::FractionalLit(..) | Tok::Str(_) | Tok::Ch(_) | Tok::Wire => {
                self.parse_pattern_atom()
            }
            Tok::Symbol(s) if s == "-" => self.parse_pattern_atom(),
            Tok::Ident(name) => {
                // An uppercase name is a CONSTRUCTOR pattern here, and a
                // constructor's arguments are not part of one atom: `f Just x`
                // is `f` applied to two patterns. A lowercase name is a
                // variable — unless it is the boolean alias, which names the
                // `True`/`False` constructors. `xs@pat` is an as-pattern.
                let name = ctor_alias(name);
                let is_ctor = name.chars().next().is_some_and(|c| c.is_uppercase());
                if is_ctor {
                    // In an `apat` position a constructor pattern is NULLARY
                    // unless it is a record pattern (`qcon { fpat }`); a
                    // constructor WITH arguments must be parenthesized, so
                    // `f Just x = …` is two arguments (`Just`, `x`), not one.
                    let name = name.to_string();
                    self.bump();
                    if self.peek().tok == Tok::LBrace {
                        return self.parse_record_pattern(&name);
                    }
                    return Ok(Pattern::Ctor(name, 0, Vec::new()));
                }
                let name = name.to_string();
                self.bump();
                if self.peek().tok == Tok::At {
                    let at = self.peek().span;
                    if at.start != t.span.end {
                        return Err(CompileError::Parse {
                            msg: "there must be no whitespace before `@` in an as-pattern".into(),
                            span: at,
                        });
                    }
                    self.bump();
                    let next_start = self.toks.get(self.cur()).map(|x| x.span.start);
                    if next_start != Some(at.end) {
                        return Err(CompileError::Parse {
                            msg: "there must be no whitespace after `@` in an as-pattern".into(),
                            span: at,
                        });
                    }
                    let inner = self.parse_apat()?;
                    return Ok(Pattern::As(name, Box::new(inner)));
                }
                Ok(Pattern::Var(name))
            }
            _ => Err(CompileError::Parse {
                msg: format!("expected a pattern, found {:?}", t.tok),
                span: t.span,
            }),
        }
    }

    /// Parse a RECORD pattern after the constructor name, cursor on `{`:
    /// `R { a = x, b = y }` or `R {}` (Haskell 2010 §3.17.2). The written
    /// field order is kept — the Report matches fields "in the order they are
    /// named in the field list".
    fn parse_record_pattern(&mut self, ctor: &str) -> Result<Pattern, CompileError> {
        self.eat(&Tok::LBrace)?;
        let mut fields: Vec<(String, Pattern)> = Vec::new();
        if self.peek().tok == Tok::RBrace {
            self.bump();
            return Ok(Pattern::Record(ctor.to_string(), 0, fields));
        }
        loop {
            let (field, fspan) = self.expect_ident()?;
            // Record pattern syntax is `f = pat` (Haskell 2010 §3.17.2).
            self.eat(&Tok::Eq)?;
            let pat = self.parse_pattern()?;
            if fields.iter().any(|(n, _)| n == &field) {
                return Err(CompileError::Parse {
                    msg: format!("duplicate field `{field}` in `{ctor}` pattern"),
                    span: fspan,
                });
            }
            fields.push((field, pat));
            if self.peek().tok == Tok::Comma {
                self.bump();
                continue;
            }
            break;
        }
        self.eat(&Tok::RBrace)?;
        Ok(Pattern::Record(ctor.to_string(), 0, fields))
    }

    /// Whether an equation argument pattern may start here. Adjacency rules
    /// mirror [`Parser::at_param_start`]: a bare `!` is only a bang marker when
    /// attached to what follows, and a `-` is never a pattern (unary negation is
    /// an expression, not a pattern constructor).
    fn at_equation_arg_start(&self) -> bool {
        match self.peek().tok {
            Tok::Bang => is_attached_bang(self.toks, self.cur()),
            Tok::Tilde => {
                // `~pat` as an argument pattern.
                let next = self.toks.get(self.cur() + 1).map(|x| x.span.start);
                next == Some(self.peek().span.end)
            }
            Tok::Ident(_)
            | Tok::Int(_)
            | Tok::FractionalLit(..)
            | Tok::Str(_)
            | Tok::Ch(_)
            | Tok::Wire
            | Tok::LParen
            // `[]` is a pattern argument: `f [] = …` (Haskell 2010 §3.7).
            | Tok::LBracket => true,
            _ => false,
        }
    }

    /// Record every equation of one binding name.
    ///
    /// The whole Haskell 2010 equation surface is accepted here: argument
    /// patterns (§4.4.3), guard alternatives (§4.4.3.1), and a per-equation
    /// `where` block. The plain `f x = e` shape stays a `Decl::Eval` (its `where`
    /// clause included) so the long-standing AST contract is untouched; any
    /// other shape becomes the intermediate [`Decl::Equations`] form, and
    /// exactly one place turns an equation group into core AST nodes: the
    /// [`crate::desugar`] pass.
    fn parse_equations(
        &mut self,
        bang: bool,
        name: String,
        patterns: Vec<Pattern>,
        pattern_spans: Vec<Span>,
        sig: Option<TypeExpr>,
        start: usize,
    ) -> Result<Decl, CompileError> {
        // A bang binding (`!x = e`) is a single variable binding, not a function
        // equation; its shape is the plain `Decl::Eval`, which carries the
        // binding-point force.
        if bang {
            self.eat(&Tok::Eq)?;
            let body = self.parse_expr(0, false)?;
            let where_decls = self.parse_trailing_where()?;
            let span = Span::new(start, body.span().end);
            return Ok(Decl::Eval {
                module: self.module_id,
                name,
                body,
                where_decls,
                sig,
                bang: true,
                wrote_params: false,
                span,
            });
        }
        let mut equations = vec![self.parse_one_equation(patterns, start)?];
        // Following equations of the SAME name continue the group:
        // `f 0.0 = 1.0; f x = x`. `parse_module` consumes the separating `;`,
        // so the lookahead starts at the next definition head.
        while let Some(next) = self.peek_equation_continuation(&name) {
            self.seek(next);
            let eq_start = self.cur_token_start();
            let (pats, _) = self.parse_equation_arg_patterns()?;
            equations.push(self.parse_one_equation(pats, eq_start)?);
        }
        // The plain shape — one equation, every argument a (possibly bang)
        // variable, one unconditional alternative — becomes the classic
        // `Decl::Eval`, with its parameters as the body's leading λ-nest
        // (Haskell 2010 §4.4.3.1: `f x = e` IS `f = \x -> e`).
        if let Some((params, body)) = plain_definition(&equations, &pattern_spans) {
            let span = Span::new(start, body.span().end);
            let wrote_params = !params.is_empty();
            return Ok(Decl::Eval {
                module: self.module_id,
                name,
                body: Param::lambda_wrap(&params, body),
                where_decls: equations[0].where_decls.clone(),
                sig,
                bang: false,
                // §4.4.3.1: the spelling is recorded because §4.5.5 treats
                // `f x = e` (funlhs) and `f = \x -> e` (pat) differently.
                wrote_params,
                span,
            });
        }
        let span = equations
            .first()
            .map(|e| e.span)
            .unwrap_or_else(|| Span::new(start, start));
        Ok(Decl::Equations {
            module: self.module_id,
            name,
            equations,
            sig,
            span,
        })
    }

    /// Whether the `(` at the cursor opens a parenthesized OPERATOR head
    /// (`(++) x y = e`) rather than a pattern (`(q, r) = e`).
    ///
    /// An operator head is `( <operator> )` with nothing between the operator
    /// and the closing paren; a pattern head has a separator, a constructor
    /// argument, or an argument pattern after its first name. Deciding by the
    /// token AFTER the first name is what keeps `(q, r)` and `(++)` apart
    /// without a full parse-and-backtrack.
    fn looks_like_operator_head(&self) -> bool {
        // `(` `Ident` `)` — a section would be `(op arg)`, not this.
        // `(` `op` `)` — an operator head.
        // SKIP LAYOUT NEWLINES: `self.pos` may stand on one before the `(` (a
        // module header ends with `where`, and the first declaration starts on
        // the next line). Reading `pos + 1` raw then looked at the wrong token
        // and answered "operator head" for `(&&)` only in a headerless file —
        // MEASURED: `(&&) True y = y` parsed alone but `expected a pattern,
        // found AndAnd` after `module M where`.
        let mut i = self.pos;
        while i < self.toks.len() && self.toks[i].tok == Tok::Newline {
            i += 1;
        }
        let after_lparen = match self.toks.get(i + 1).map(|t| &t.tok) {
            Some(t) => t,
            None => return false,
        };
        // An operator token is never an Ident here: a parenthesized operator is
        // spelled with the operator's own token (`++`, `:`, …). An Ident after
        // `(` with a `)` immediately after is `(x)` — a variable pattern in
        // parens, NOT an operator head.
        let is_op_token = bare_operator_name(after_lparen).is_some();
        if !is_op_token {
            return false;
        }
        // Operator head: the very next token closes the parens.
        matches!(self.toks.get(i + 2).map(|t| &t.tok), Some(Tok::RParen))
    }

    /// Parse one equation body: `= e [where { … }]` or the guarded form
    /// `| g1 = e1 | g2 = e2 [where { … }]`.
    /// Parse one comma-separated guard sequence (Haskell 2010 §3.13/§4.4.3):
    /// `pat <- infixexp` (pattern guard), `let decls` (local declarations), or
    /// a boolean `infixexp`. Stops before the token that ends the alternative
    /// (`=` for equations, `->` for case arms).
    fn parse_guard_sequence(&mut self) -> Result<Vec<crate::ast::Guard>, CompileError> {
        let mut guards = Vec::new();
        loop {
            if self.peek().tok == Tok::KwLet {
                self.bump();
                let decls = self.parse_let_guard_decls()?;
                guards.push(crate::ast::Guard::Let(decls));
            } else {
                // Pattern guard `pat <- expr` or boolean guard `expr`.
                // A pattern guard's left side is a pattern followed by `<-`;
                // try a pattern speculatively and fall back to an expression.
                let save = self.pos();
                let mut parsed_pat_guard = None;
                if is_pattern_start(&self.peek().tok) {
                    if let Ok(pat) = self.parse_pattern() {
                        if self.peek().tok == Tok::LArrow {
                            self.bump();
                            let e = self.parse_expr(0, true)?;
                            parsed_pat_guard = Some(crate::ast::Guard::Pat(pat, e));
                        }
                    }
                }
                if let Some(g) = parsed_pat_guard {
                    guards.push(g);
                } else {
                    self.seek(save);
                    let e = self.parse_expr(0, true)?;
                    guards.push(crate::ast::Guard::Bool(e));
                }
            }
            if self.peek().tok == Tok::Comma {
                self.bump();
                continue;
            }
            break;
        }
        Ok(guards)
    }

    /// Parse the declarations of a `let` guard (Haskell 2010 §3.13:
    /// `guard → let decls`).
    ///
    /// The layout pass opens the block with `{`; it closes it with `}` only at
    /// a layout boundary. A one-line `f x | let y = 5.0 = y` has no boundary,
    /// so the declaration list ends where the guard itself ends — the `=` (or
    /// `->`) that follows the last declaration. GHC accepts the same input
    /// through the Report's parse-error(t) rule (§10.3); this reads the same
    /// shape without a parse-error feedback loop.
    fn parse_let_guard_decls(&mut self) -> Result<Vec<Decl>, CompileError> {
        self.eat(&Tok::LBrace)?;
        let mut decls = Vec::new();
        loop {
            if self.peek().tok == Tok::RBrace {
                self.bump();
                break;
            }
            // The guard's own terminator: the `=` of an equation or the `->` of
            // a case alternative ends the implicit declaration block. The
            // layout pass opened it with `{` and will still close it with `}`
            // later on the same logical line (when the outer block closes), so
            // consume that `}` when it is already the next token, and otherwise
            // leave the synthetic `{` to be swallowed by the caller's own
            // `LBrace` handling... the block was opened by the layout pass, so
            // consume the closing brace opportunistically.
            if matches!(
                self.peek().tok,
                Tok::Eq | Tok::ThinArrow | Tok::Comma | Tok::RBracket | Tok::RParen | Tok::RBrace
            ) {
                break;
            }
            decls.push(self.parse_def()?);
            if self.peek().tok == Tok::Semi {
                self.bump();
            }
        }
        if self.peek().tok == Tok::RBrace {
            self.bump();
        } else {
            self.pending_guard_rbrace += 1;
        }
        Ok(decls)
    }

    /// Skip a stray `}` emitted by layout for a `let` guard that already ended
    /// at its `=`/`->` terminator.
    fn skip_pending_guard_rbrace(&mut self) {
        loop {
            if self.pending_guard_rbrace > 0 && self.peek().tok == Tok::RBrace {
                self.pending_guard_rbrace -= 1;
                self.bump();
                continue;
            }
            break;
        }
        // The layout pass put the delayed `}` after an item separator; that
        // `;` now leads the next item and must be skipped with it.
        if self.peek().tok == Tok::Semi {
            self.bump();
        }
    }

    fn parse_one_equation(
        &mut self,
        patterns: Vec<Pattern>,
        start: usize,
    ) -> Result<crate::ast::Equation, CompileError> {
        let mut guards = Vec::new();
        if self.peek().tok == Tok::Pipe {
            // Guarded equation: every alternative is written `| guards = body`.
            while self.peek().tok == Tok::Pipe {
                self.bump();
                let g = self.parse_guard_sequence()?;
                self.eat(&Tok::Eq)?;
                let b = self.parse_expr(0, true)?;
                guards.push((g, b));
            }
        } else {
            // Plain equation: one unconditional alternative — no guard at all.
            // The right-hand side is a full expression, so the top-level `,`
            // tuple operator stays available (`main = 1.0, 2.0`).
            self.eat(&Tok::Eq)?;
            let body = self.parse_expr(0, false)?;
            guards.push((Vec::new(), body));
        }
        let end = guards.last().map(|(_, b)| b.span().end).unwrap_or(start);
        let where_decls = self.parse_trailing_where()?;
        Ok(crate::ast::Equation {
            patterns,
            guards,
            where_decls,
            span: Span::new(start, end.max(start)),
        })
    }

    /// Whether the next definition head spells another equation of `name`, and
    /// the token index of that equation's FIRST ARGUMENT PATTERN (just past the
    /// repeated name) when it does.
    ///
    /// Looks past the separating `;` and layout newlines for `name` followed by
    /// at least one argument pattern, or a guard (`f | g = e`). A bare
    /// `name = e` is a SEPARATE binding, not a further equation, and so is a
    /// standalone signature `name :: T` — neither continues the group.
    fn peek_equation_continuation(&self, name: &str) -> Option<usize> {
        let mut i = self.pos;
        while matches!(
            self.toks.get(i).map(|t| &t.tok),
            Some(Tok::Semi) | Some(Tok::Newline)
        ) {
            i += 1;
        }
        // A parenthesized OPERATOR head (`(&&) True y = y`) continues its group
        // exactly like an identifier head: Haskell 2010 §4.4.2 defines an
        // operator as an ordinary function, so it takes multiple equations.
        let head = match self.toks.get(i)?.tok.clone() {
            Tok::Ident(head) => head,
            Tok::LParen => {
                let op_name = bare_operator_name(&self.toks.get(i + 1)?.tok)?;
                if !matches!(self.toks.get(i + 2).map(|t| &t.tok), Some(Tok::RParen)) {
                    return None;
                }
                // Consume nothing: the caller seeks to the ARGUMENT start, which
                // for a parenthesized head is three tokens further on.
                if op_name != name {
                    return None;
                }
                i += 2;
                op_name.to_string()
            }
            _ => return None,
        };
        if head != name {
            return None;
        }
        let after = self.skip_newlines(i + 1);
        match self.toks.get(after).map(|t| &t.tok) {
            // The head is followed by a body: a fresh binding or a standalone
            // signature, not a further equation.
            Some(Tok::Eq) | Some(Tok::DoubleColon) => None,
            // A guard with no patterns (`f | g = e`).
            Some(Tok::Pipe) => Some(after),
            Some(tok) if is_pattern_start(tok) => Some(after),
            _ => None,
        }
    }

    /// The start offset of the next non-newline token.
    fn cur_token_start(&self) -> usize {
        self.peek().span.start
    }

    /// Parse the `where` clause that trails an equation, if present.
    fn parse_trailing_where(&mut self) -> Result<Vec<Decl>, CompileError> {
        if self.peek().tok == Tok::KwWhere {
            self.bump();
            self.parse_where_block()
        } else {
            Ok(Vec::new())
        }
    }

    fn parse_def(&mut self) -> Result<Decl, CompileError> {
        self.parse_top_def()
    }

    /// Whether the cursor is at an INFIX constructor declaration
    /// (`data T = Double :*: Double`): a type (with optional type
    /// application) followed by a `consym` or a backticked identifier.
    fn is_infix_ctor_decl_start(&self) -> bool {
        let mut i = self.cur();
        let skip_type_atom = |toks: &[crate::lexer::Token], mut i: usize| -> usize {
            // Skip one type atom: a name, or a parenthesized/bracketed group.
            match toks.get(i).map(|t| &t.tok) {
                Some(Tok::Ident(_)) => i += 1,
                Some(Tok::LParen) => {
                    let mut depth = 0usize;
                    while i < toks.len() {
                        match toks[i].tok {
                            Tok::LParen => depth += 1,
                            Tok::RParen => {
                                depth -= 1;
                                i += 1;
                                if depth == 0 {
                                    break;
                                }
                                continue;
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                }
                Some(Tok::LBracket) => {
                    let mut depth = 0usize;
                    while i < toks.len() {
                        match toks[i].tok {
                            Tok::LBracket => depth += 1,
                            Tok::RBracket => {
                                depth -= 1;
                                i += 1;
                                if depth == 0 {
                                    break;
                                }
                                continue;
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                }
                _ => return i,
            }
            i
        };
        // Skip optional type arguments (type application): keep skipping type
        // atoms for as long as the next token is not an operator.
        loop {
            let next = self.toks.get(i).map(|t| &t.tok);
            match next {
                Some(Tok::Ident(_)) | Some(Tok::LParen) | Some(Tok::LBracket) => {
                    i = skip_type_atom(self.toks, i);
                }
                None => return false,
                _ => break,
            }
        }
        match self.toks.get(i).map(|t| &t.tok) {
            Some(Tok::Backtick) => {
                // `Ident` between backticks starts with uppercase (conid).
                matches!(self.toks.get(i + 1).map(|t| &t.tok), Some(Tok::Ident(n)) if n.chars().next().is_some_and(|c| c.is_uppercase()))
            }
            Some(Tok::Symbol(s)) if s.starts_with(':') => true,
            _ => false,
        }
    }

    /// `data Name = ...` — product or sum type declaration.
    fn parse_data_def(&mut self) -> Result<Decl, CompileError> {
        let start = self.bump().span.start;
        let (name, _) = self.expect_ident()?;
        let mut tyvars = Vec::new();
        while matches!(self.peek().tok, Tok::Ident(_)) {
            let (tv, _) = self.expect_ident()?;
            tyvars.push(tv);
        }
        // An abstract (opaque) type declaration has no `= …` body:
        // `data World;` / `data STRef s a;`.
        if self.peek().tok == Tok::Semi {
            return Ok(Decl::Abstract {
                module: self.module_id,
                name,
                tyvars,
                span: self.span_from(start),
            });
        }
        self.eat(&Tok::Eq)?;
        // Haskell 2010 §4.1.2: EVERY data declaration names its constructor, and
        // each constructor's fields may be named (a record) or positional — even
        // when siblings differ (`data R = R { num: Int } | S` is legal on GHC
        // 9.10.3). One loop collects them all into the declaration's `ctors`.
        let mut ctors: Vec<crate::ast::Constructor> = Vec::new();
        loop {
            // INFIX CONSTRUCTOR declaration (Haskell 2010 §4.1.2/§4.2.1):
            // `data T = Double :*: Double` or `data B = Double `Pair` Double`.
            // The first token is the LEFT FIELD type, then a consym or a
            // backticked constructor name, then the RIGHT FIELD type.
            if self.is_infix_ctor_decl_start() {
                let left = self.parse_type_single()?;
                let op = if self.peek().tok == Tok::Backtick {
                    self.bump();
                    let (n, _) = self.expect_ident()?;
                    self.eat(&Tok::Backtick)?;
                    n
                } else {
                    match &self.peek().tok {
                        Tok::Symbol(s) if s.starts_with(':') => {
                            let n = s.clone();
                            self.bump();
                            n
                        }
                        Tok::Colon => {
                            self.bump();
                            ":".to_string()
                        }
                        _ => {
                            return Err(self.error("expected an infix constructor operator"));
                        }
                    }
                };
                let right = self.parse_type_single()?;
                ctors.push(crate::ast::Constructor {
                    name: op,
                    fields: vec![(None, left, false), (None, right, false)],
                    is_record: false,
                });
                if self.peek().tok == Tok::Pipe {
                    self.bump();
                    continue;
                }
                break;
            }
            // `()` is a CONSTRUCTOR name, not a pun: Haskell 2010 §3.9 makes the
            // empty tuple the constructor of `data Unit = ()`, and it is that
            // type's only spelling. Every other constructor is an identifier.
            let cname = if self.peek().tok == Tok::LParen
                && self.toks.get(self.pos + 1).map(|t| &t.tok) == Some(&Tok::RParen)
            {
                self.pos += 2;
                "()".to_string()
            } else {
                self.expect_ident()?.0
            };
            if self.peek().tok == Tok::LBrace {
                let fields = self.parse_record_fields()?;
                ctors.push(crate::ast::Constructor {
                    name: cname,
                    fields: fields
                        .into_iter()
                        .map(|(f, t, s)| (Some(f), t, s))
                        .collect(),
                    is_record: true,
                });
            } else {
                let mut payload: Vec<(Option<String>, TypeExpr, bool)> = Vec::new();
                // A payload type stops at a newline boundary: `peek` skips layout
                // newlines, so without this check the NEXT definition's name (e.g.
                // `main` on the following line) would be swallowed as one more
                // payload type. The renderer's decl separator is the bare newline
                // — the same boundary a definition would hit.
                //
                // Every token that can START a type is accepted here, not only a
                // name: a payload may be a parenthesized tuple (`Mk (Int,
                // Double)`) or a list (`Mk [Int]`), which are ordinary type atoms
                // (Haskell 2010 §4.1.2).
                // A POSITIONAL payload ends at the declaration's boundary, which
                // the layout pass made a `;`/`|`/`}` — the old test was
                while matches!(
                    self.peek().tok,
                    Tok::Ident(_) | Tok::Int(_) | Tok::Bang | Tok::LParen | Tok::LBracket
                ) {
                    let strict = if self.peek().tok == Tok::Bang {
                        self.bump();
                        true
                    } else {
                        false
                    };
                    let t = self.parse_type_single()?;
                    payload.push((None, t, strict));
                }
                ctors.push(crate::ast::Constructor {
                    name: cname,
                    fields: payload,
                    is_record: false,
                });
            }
            // A declaration ends when no further constructor follows (`|`): a
            // bare newline (the renderer's decl separator) or `;` terminates it
            // exactly like a definition boundary would.
            if self.peek().tok == Tok::Pipe {
                self.bump();
            } else {
                break;
            }
        }
        // `deriving Eq` / `deriving (Eq, Ord)` — Haskell 2010 §4.3.3. The
        // clause is OPTIONAL and its absence is meaningful: without it the
        // declaration gets no derived instances, which is what GHC reports
        // (`No instance for (Eq P)`).
        let deriving = self.parse_deriving_clause()?;
        Ok(Decl::Data {
            module: self.module_id,
            name,
            tyvars,
            ctors,
            deriving,
            span: self.span_from(start),
        })
    }

    /// Parse an optional `deriving` clause: `deriving Eq` (one class, no
    /// parentheses) or `deriving (Eq, Ord)` (a parenthesized list).
    ///
    /// Returns an EMPTY list when the clause is absent, which is how a caller
    /// tells "no deriving written" from "deriving of nothing" — Haskell 2010
    /// §4.3.3 makes the clause optional, and its absence means no derived
    /// instances at all.
    fn parse_deriving_clause(&mut self) -> Result<Vec<String>, CompileError> {
        if self.peek().tok != Tok::KwDeriving {
            return Ok(Vec::new());
        }
        self.bump();
        let mut classes = Vec::new();
        if self.peek().tok == Tok::LParen {
            self.bump();
            while self.peek().tok != Tok::RParen {
                let (c, _) = self.expect_ident()?;
                classes.push(c);
                if self.peek().tok == Tok::Comma {
                    self.bump();
                } else {
                    break;
                }
            }
            self.eat(&Tok::RParen)?;
        } else {
            let (c, _) = self.expect_ident()?;
            classes.push(c);
        }
        Ok(classes)
    }

    /// Parse `{ f1: T1, f2: T2 }` — a record constructor's fields. The opening
    /// `LBrace` must already be peeked; this eats it and the closing one.
    fn parse_record_fields(&mut self) -> Result<Vec<(String, TypeExpr, bool)>, CompileError> {
        self.eat(&Tok::LBrace)?;
        let mut fields = Vec::new();
        while self.peek().tok != Tok::RBrace {
            let (fname, _) = self.expect_ident()?;
            // Haskell 2010 §4.2.1: a field is DECLARED `x :: T` and a VALUE is
            // bound with `=`. A bare `:` is the list constructor, so accepting it
            // here shadowed that operator and hid the typo from a program that
            // meant `::`.
            self.eat(&Tok::DoubleColon)?;
            let strict = if self.peek().tok == Tok::Bang {
                self.bump();
                true
            } else {
                false
            };
            let t = self.parse_type_expr()?;
            fields.push((fname, t, strict));
            if self.peek().tok == Tok::Comma {
                self.bump();
            }
        }
        self.eat(&Tok::RBrace)?;
        Ok(fields)
    }

    /// Parse the inside of a `(…)` type grouping: a single grouped type
    /// expression, or `(b, d)` tuple sugar desugared to `TApp("Tuple2", [b, d])`.
    /// Only the binary tuple is supported. The opening `LParen` must already be
    /// consumed; this eats the closing `RParen`.
    fn parse_paren_type(&mut self) -> Result<TypeExpr, CompileError> {
        // `()` — the unit TYPE, and `()` is its NAME: Haskell 2010 §4.1.2 puts
        // it in the `gtycon` production ("The trivial type is written as `()` …
        // it denotes the 'nullary tuple' type"), and §3.9 makes `()` its only
        // value. The Report never gives this type another spelling — measured:
        // the word `Unit` occurs in the whole Report once, in the §3.9 section
        // TITLE, never as a type name. (`Unit` is GHC's internal name, in
        // ghc-prim:GHC.Tuple, and out of scope for user code.)
        if self.peek().tok == Tok::RParen {
            self.bump();
            return Ok(TypeExpr::TName("()".into()));
        }
        // `(->)` — the function-type constructor as a first-class type
        // constructor (Haskell 2010 §4.1.2: `gtycon → (->)`), so
        // `g :: (->) Double Double` names the same type as `Double -> Double`.
        if self.peek().tok == Tok::ThinArrow {
            self.bump();
            self.eat(&Tok::RParen)?;
            return Ok(TypeExpr::TName("(->)".into()));
        }
        // `(,)`, `(,,)`, … — the tuple type CONSTRUCTOR spelled as a section
        // with no operands (Haskell 2010 §3.10: `(,)` is `Tuple2`, `(,,)` is
        // `Tuple3`). A comma chain with no type before it can only mean that.
        //
        // Its kind differs from a tuple TYPE: `(,) Int` is `* -> *` (one of the
        // two parameters still open), so it is legal as a constructor-class
        // instance head — MEASURED on GHC 9.10.3:
        //
        //     class F f where fm :: f Int
        //     instance F ((,) Int) where …        -- accepts
        //
        // while `f :: (,) Int` rejects. rill answered `expected type
        // expression, found Comma` for both.
        if self.peek().tok == Tok::Comma {
            let start = self.peek().span.start;
            let mut arity = 0usize;
            while self.peek().tok == Tok::Comma {
                self.bump();
                arity += 1;
            }
            self.eat(&Tok::RParen)?;
            // `(,)` has TWO components (one comma), so the arity is commas + 1.
            let name = crate::types::ty::tuple_name(arity + 1);
            return Ok(TypeExpr::TName(name));
        }
        let first = self.parse_type_expr()?;
        if self.peek().tok == Tok::Comma {
            let mut items = vec![first];
            while self.peek().tok == Tok::Comma {
                self.bump();
                items.push(self.parse_type_expr()?);
            }
            // Each arity is a separate type constructor (Haskell 2010 §6.1.6),
            // so `(a, b, c)` is `Tuple3 a b c` — not a nested pair.
            if items.len() > crate::types::ty::TUPLE_MAX_ARITY {
                return Err(self.error(&format!(
                    "a tuple type may have at most {} components (Haskell 2010 §6.1.6 \
                     requires an arity of at least 15 and rill provides no constructor \
                     above it); this one has {}",
                    crate::types::ty::TUPLE_MAX_ARITY,
                    items.len()
                )));
            }
            self.eat(&Tok::RParen)?;
            return Ok(TypeExpr::TApp(
                crate::types::ty::tuple_name(items.len()),
                items,
            ));
        }
        self.eat(&Tok::RParen)?;
        Ok(first)
    }

    /// Parse a single, non-absorbing type atom: a bare type or type-variable
    /// name, a parenthesized type expression, or a bracketed list type. It does
    /// not consume following juxtaposed atoms — the caller's application and
    /// currying loops collect those.
    fn parse_type_single(&mut self) -> Result<TypeExpr, CompileError> {
        let t = self.peek().clone();
        match t.tok {
            Tok::LParen => {
                self.bump();
                self.parse_paren_type()
            }
            Tok::LBracket => {
                self.bump();
                self.parse_bracket_type()
            }
            Tok::KwForall => self.parse_forall_type(),
            Tok::Ident(name) => {
                self.bump();
                Ok(TypeExpr::TName(name))
            }
            other => Err(self.error(&format!("expected type expression, found {other:?}"))),
        }
    }

    /// Parse the inside of a `[…]` type: Haskell 2010 §3.7's built-in list
    /// syntax. `[t]` desugars to `TApp(crate::types::ty::LIST_TY, [t])` and the bare `[]` — the
    /// list type CONSTRUCTOR — to `TName(crate::types::ty::LIST_TY)`, so a bracketed type IS the
    /// nominal `List` application and needs no second AST shape. The kind
    /// checker then rejects `[]` in a `*` position (`List` has arity 1) and
    /// accepts `[t]` exactly as it accepts `List t`. The opening `LBracket`
    /// must already be consumed; this eats the closing `RBracket`.
    fn parse_bracket_type(&mut self) -> Result<TypeExpr, CompileError> {
        if self.peek().tok == Tok::RBracket {
            self.bump();
            return Ok(TypeExpr::TName(crate::types::ty::LIST_TY.into()));
        }
        // The element is a full type expression, so `[Int -> Double]`,
        // `[Maybe Int]` and `[[Int]]` all follow from this one rule: the
        // `RBracket` terminates the enclosed expression like any other atom
        // boundary.
        let elem = self.parse_type_expr()?;
        self.eat(&Tok::RBracket)?;
        Ok(TypeExpr::TApp(crate::types::ty::LIST_TY.into(), vec![elem]))
    }

    /// Parse a type atom: a single atom, or a name applied to juxtaposed atoms
    /// (`List Double`, `f a`). Juxtaposed arguments stay flat — each is one
    /// non-absorbing [`Parser::parse_type_single`]. A bracketed list type is an
    /// atom in its own right (`[Int] -> Int`, `Maybe [Int]`).
    fn parse_type_atom(&mut self) -> Result<TypeExpr, CompileError> {
        let t = self.peek().clone();
        match t.tok {
            Tok::LParen => {
                self.bump();
                let head = self.parse_paren_type()?;
                // A TUPLE CONSTRUCTOR in head position — `(,)`, `(,,)` — is a
                // type constructor that may carry its arguments AFTER the
                // parentheses: `((,) Int)` is `Tuple2 Int`, whose kind is
                // `* -> *`. MEASURED on GHC 9.10.3: that spelling is legal as a
                // constructor-class instance head
                // (`class F f where fm :: f Int; instance F ((,) Int)`), while
                // the same in a type position rejects.
                //
                // Only a filled tuple type (`(a, b)`) absorbs its arguments
                // inside the parens, so this applies to the bare-constructor
                // form alone — which `parse_paren_type` reports as a `TName`.
                if let TypeExpr::TName(n) = &head {
                    if (crate::types::ty::is_tuple_name(n) || n == "(->)")
                        && matches!(self.peek().tok, Tok::Ident(_) | Tok::LParen | Tok::LBracket)
                    {
                        let mut args = Vec::new();
                        while matches!(self.peek().tok, Tok::Ident(_) | Tok::LParen | Tok::LBracket)
                        {
                            args.push(self.parse_type_single()?);
                        }
                        return Ok(TypeExpr::TApp(n.clone(), args));
                    }
                }
                Ok(head)
            }
            Tok::LBracket => {
                self.bump();
                let head = self.parse_bracket_type()?;
                // `[] Int` — the list type CONSTRUCTOR applied to its element
                // AFTER the brackets, exactly as GHC 9.10.3 accepts it
                // (`f :: [] Int -> Int` compiles, alongside `f :: [Int] -> Int`).
                // `[t]` absorbs its element INSIDE the brackets, so only the
                // bare `[]` form has arguments left to collect.
                if let TypeExpr::TName(n) = &head {
                    if n == crate::types::ty::LIST_TY
                        && matches!(self.peek().tok, Tok::Ident(_) | Tok::LParen | Tok::LBracket)
                    {
                        let mut args = Vec::new();
                        while matches!(self.peek().tok, Tok::Ident(_) | Tok::LParen | Tok::LBracket)
                        {
                            args.push(self.parse_type_single()?);
                        }
                        return Ok(TypeExpr::TApp(n.clone(), args));
                    }
                }
                Ok(head)
            }
            Tok::KwForall => self.parse_forall_type(),
            Tok::Ident(name) => {
                self.bump();
                let mut args = Vec::new();
                while matches!(self.peek().tok, Tok::Ident(_) | Tok::LParen | Tok::LBracket) {
                    args.push(self.parse_type_single()?);
                }
                if args.is_empty() {
                    Ok(TypeExpr::TName(name))
                } else {
                    Ok(TypeExpr::TApp(name, args))
                }
            }
            other => Err(self.error(&format!("expected type expression, found {other:?}"))),
        }
    }

    /// `forall a b. T` — explicit universal quantification. Reads one or more
    /// type-variable names, then a `.`, then the inner type expression, which
    /// may carry a Haskell 2010 class context (`Ix i => T`) exactly like a `::`
    /// signature body.
    fn parse_forall_type(&mut self) -> Result<TypeExpr, CompileError> {
        self.bump(); // consume `forall`
        let mut names = Vec::new();
        while let Tok::Ident(name) = self.peek().tok.clone() {
            self.bump();
            names.push(name);
        }
        if names.is_empty() {
            return Err(self.error("expected at least one type variable after `forall`"));
        }
        self.eat(&Tok::Dot)?;
        let inner = self.parse_sig_type()?;
        Ok(TypeExpr::TForall(names, Box::new(inner)))
    }

    /// Parse a `::` signature type: an optional Haskell 2010 class context
    /// (`Ix i => T`, `(Ix i, Ix j) => T`) wrapping the body type.
    fn parse_sig_type(&mut self) -> Result<TypeExpr, CompileError> {
        match self.parse_sig_constraints()? {
            Some(constraints) => {
                let body = self.parse_type_expr()?;
                Ok(TypeExpr::TConstrained(constraints, Box::new(body)))
            }
            None => self.parse_type_expr(),
        }
    }

    /// Parse a signature's constraint context, if one is present. A constraint
    /// is a class name applied to a single type variable — `C v`, or a
    /// comma-separated parenthesized list `(C v, C w)`. The representation is
    /// generic over the class name (`Ix` is not special).
    fn parse_sig_constraints(&mut self) -> Result<Option<Vec<(String, String)>>, CompileError> {
        if !self.at_sig_constraints() {
            // `C v, C w => T` would otherwise parse `C v` as a type application
            // and fail later on the comma with an unrelated message.
            if self.at_unparenthesized_multi_constraints() {
                return Err(self
                    .error("a multi-constraint context must be parenthesized: `(C v, C w) => T`"));
            }
            return Ok(None);
        }
        let parenthesized = self.peek().tok == Tok::LParen;
        if parenthesized {
            self.bump();
        }
        let mut constraints = Vec::new();
        loop {
            let (class, _) = self.expect_ident()?;
            let (var, _) = self.expect_ident()?;
            constraints.push((class, var));
            if !parenthesized {
                break;
            }
            if self.peek().tok == Tok::Comma {
                self.bump();
            } else {
                self.eat(&Tok::RParen)?;
                break;
            }
        }
        self.eat(&Tok::FatArrow)?;
        Ok(Some(constraints))
    }

    /// Whether the next tokens spell a signature class context. Decided by
    /// lookahead because a parenthesized TYPE opens with the same `(`: only the
    /// shape `C v` / `(C v, …)` followed by `=>` is a context, so
    /// `(Tuple2 i i) -> …` falls through to the ordinary type parser.
    fn at_sig_constraints(&self) -> bool {
        let mut i = self.skip_newlines(self.pos);
        match self.toks.get(i).map(|t| &t.tok) {
            Some(Tok::Ident(_)) => {
                i = self.skip_newlines(i + 1);
                matches!(self.toks.get(i).map(|t| &t.tok), Some(Tok::Ident(_)))
                    && matches!(
                        self.toks.get(self.skip_newlines(i + 1)).map(|t| &t.tok),
                        Some(Tok::FatArrow)
                    )
            }
            Some(Tok::LParen) => {
                i = self.skip_newlines(i + 1);
                loop {
                    if !matches!(self.toks.get(i).map(|t| &t.tok), Some(Tok::Ident(_))) {
                        return false;
                    }
                    i = self.skip_newlines(i + 1);
                    if !matches!(self.toks.get(i).map(|t| &t.tok), Some(Tok::Ident(_))) {
                        return false;
                    }
                    i = self.skip_newlines(i + 1);
                    match self.toks.get(i).map(|t| &t.tok) {
                        Some(Tok::Comma) => i = self.skip_newlines(i + 1),
                        Some(Tok::RParen) => {
                            return matches!(
                                self.toks.get(self.skip_newlines(i + 1)).map(|t| &t.tok),
                                Some(Tok::FatArrow)
                            );
                        }
                        _ => return false,
                    }
                }
            }
            _ => false,
        }
    }

    /// Whether the next tokens spell the INVALID unparenthesized form of a
    /// multi-constraint context: `C v, C w => T`. Used only to report a
    /// deliberate diagnostic; a valid context is always parenthesized.
    fn at_unparenthesized_multi_constraints(&self) -> bool {
        let mut i = self.skip_newlines(self.pos);
        if !matches!(self.toks.get(i).map(|t| &t.tok), Some(Tok::Ident(_))) {
            return false;
        }
        i = self.skip_newlines(i + 1);
        if !matches!(self.toks.get(i).map(|t| &t.tok), Some(Tok::Ident(_))) {
            return false;
        }
        matches!(
            self.toks.get(self.skip_newlines(i + 1)).map(|t| &t.tok),
            Some(Tok::Comma)
        )
    }

    /// The first non-newline token index at or after `i`, clamped to the last
    /// token. [`Self::peek`]/[`Self::bump`] skip layout newlines, so lookahead
    /// must skip them too. Also backs [`Self::cur`], so the newline-skipping
    /// rule lives in exactly one place.
    fn skip_newlines(&self, mut i: usize) -> usize {
        while i < self.toks.len() && self.toks[i].tok == Tok::Newline {
            i += 1;
        }
        i.min(self.toks.len().saturating_sub(1))
    }

    /// Parse a type expression: a chain of juxta-applied type names and type
    /// variables, `(T -> U -> V)` curried function types, and capacity ints.
    fn parse_type_expr(&mut self) -> Result<TypeExpr, CompileError> {
        let first = self.parse_type_atom()?;
        if self.peek().tok == Tok::ThinArrow {
            let mut args = vec![first];
            while self.peek().tok == Tok::ThinArrow {
                self.bump();
                args.push(self.parse_type_atom()?);
            }
            let ret = args.pop().expect("function type needs a result");
            Ok(TypeExpr::TFunc(args, Box::new(ret)))
        } else {
            Ok(first)
        }
    }

    /// `type Name = T` — synonym (pure substitution). Haskell 2010 §4.1.2 puts
    /// no restriction on `T`: it is a full type, so a synonym may name a
    /// parameterized type (`type IntBox = Box Int`) or a function type.
    fn parse_type_alias_def(&mut self) -> Result<Decl, CompileError> {
        let start = self.bump().span.start;
        let (name, _) = self.expect_ident()?;
        self.eat(&Tok::Eq)?;
        // The target type ends where the next declaration begins (Haskell
        // layout): the same offside guard a `::` signature uses keeps `type
        // IntBox = Box Int` followed by `f :: IntBox -> Int` from reading the
        // next declaration's head as a further type argument.
        let target = self.parse_type_expr()?;
        Ok(Decl::TypeAlias {
            module: self.module_id,
            name,
            target,
            span: self.span_from(start),
        })
    }

    /// `newtype Name tv… = Ctor T` — distinct wrapper (Haskell 2010 §4.2.3).
    ///
    /// The constructor is MANDATORY: `newtype N = T` is not Haskell, and GHC
    /// 9.10.3 rejects it (`A newtype constructor must have exactly one field /
    /// but 'Double' has none`). The field is exactly one type — a parenthesised
    /// arrow (`Fn (Double -> Double)`) and a record form
    /// (`Age { unAge :: Int }`) are both legal. A second positional field is
    /// rejected here, at the declaration.
    fn parse_newtype_def(&mut self) -> Result<Decl, CompileError> {
        let start = self.bump().span.start;
        let (name, _) = self.expect_ident()?;
        // Type parameters, exactly as `data` reads them.
        let mut tyvars = Vec::new();
        while matches!(self.peek().tok, Tok::Ident(_)) {
            let (tv, _) = self.expect_ident()?;
            tyvars.push(tv);
        }
        self.eat(&Tok::Eq)?;
        let (ctor, _) = self.expect_ident()?;
        // Record form: `Age { unAge :: Int }` — the constructor has one named
        // field, and its type is the payload.
        let mut field_name: Option<String> = None;
        let target = if self.peek().tok == Tok::LBrace {
            self.bump();
            // `newtype N = N {}` has NO field. GHC 9.10.3 rejects it with the
            // same message as the nullary form — "A newtype constructor must
            // have exactly one field, but 'N' has none" — never a syntax error.
            if self.peek().tok == Tok::RBrace {
                return Err(self
                    .error("a newtype constructor must have exactly one field, but it has none"));
            }
            let (fname, _) = self.expect_ident()?;
            field_name = Some(fname);
            // The record form may spell the field with `::` (Haskell 2010
            // §4.1.2) — the same token a `data` field uses.
            // Haskell 2010 §4.2.3: a newtype field is declared `f :: T`.
            self.eat(&Tok::DoubleColon)?;
            if self.peek().tok == Tok::Bang {
                // Haskell 2010: a newtype cannot declare a strict field.
                return Err(self.error("a newtype field cannot be strict"));
            }
            let t = self.parse_type_expr()?;
            self.eat(&Tok::RBrace)?;
            t
        } else if matches!(self.peek().tok, Tok::Semi | Tok::RBrace | Tok::Eof) {
            // `newtype N = N` — a nullary constructor. This is a newtype with
            // NO field, not a syntax error: GHC 9.10.3 reports "A newtype
            // constructor must have exactly one field, but 'N' has none".
            // `data D = D` stays legal, so the rule is `newtype`'s alone.
            return Err(
                self.error("a newtype constructor must have exactly one field, but it has none")
            );
        } else {
            self.parse_type_single()?
        };
        // A second positional field is not a newtype: the report gives every
        // newtype exactly one field.
        if matches!(self.peek().tok, Tok::Ident(_) | Tok::LParen | Tok::LBracket) {
            return Err(self.error("a newtype constructor must have exactly one field"));
        }
        let deriving = self.parse_deriving_clause()?;
        Ok(Decl::Newtype {
            module: self.module_id,
            name,
            tyvars,
            ctor,
            field: field_name,
            target,
            deriving,
            span: self.span_from(start),
        })
    }

    /// `typeclass C a where { m: sig; }` — method dictionary. A method may
    /// declare a class-level default body after its signature:
    /// `second: sig = k body;` — the default instances omit (precedence:
    /// instance body > default > error).
    ///
    /// The Haskell 2010 superclass form carries a context before the class
    /// head: `typeclass (C1 a, C2 a) => D a where { … }`. The context is
    /// stored on the declaration; the plain form leaves it empty.
    fn parse_class_def(&mut self) -> Result<Decl, CompileError> {
        let start = self.bump().span.start;
        // Superclass context. The `(C1 a, C2 a) =>` prefix is a class context
        // exactly like a signature's, so it reuses the same reader. A
        // parenthesized TYPE never opens a `typeclass` head (the head is a
        // plain class name), so an unparenthesized `C a =>` is accepted too —
        // Haskell 2010 allows a one-element context without parentheses.
        let supers = self.parse_sig_constraints()?.unwrap_or_default();
        let (name, _) = self.expect_ident()?;
        let (var, _) = self.expect_ident()?;
        self.eat(&Tok::KwWhere)?;
        self.eat(&Tok::LBrace)?;
        let mut methods = Vec::new();
        let mut defaults = Vec::new();
        while self.peek().tok != Tok::RBrace {
            let (mname, _) = self.expect_method_name()?;
            // TWO legal method spellings (both measured on GHC 9.10.3):
            //
            //     m  : a -> a -> a;            -- signature only
            //     m  : a -> a -> a;  m x y = e; -- signature, then a default
            //     m x y = e;                   -- a default whose signature the
            //                                     class already declared above
            //
            // The third form is what a real Prelude writes for one method after
            // declaring its signature; requiring `: sig` on every line rejected
            // `m1 x y = x` with "expected Colon".
            let mut dparams = Vec::new();
            if self.peek().tok != Tok::Colon {
                while matches!(self.peek().tok, Tok::Ident(_)) {
                    let (p, ps) = self.expect_ident()?;
                    dparams.push(Param {
                        name: p,
                        span: ps,
                        bang: false,
                    });
                }
            }
            // Haskell 2010 §4.3.1: a class method signature is `::`, and
            // §4.1.3 allows it its OWN context: `op :: Num b => a -> b -> a` is
            // legal and its type is `(Foo a, Num b) => …`. MEASURED: GHC 9.10.3
            // accepts `class C a where { m :: (Eq b) => a -> b -> Int };`, and
            // `Foldable` itself declares `foldMap :: Monoid m => …`, so a method
            // context is not optional.
            let sigs_here = self.peek().tok == Tok::DoubleColon;
            let sig = if sigs_here {
                self.bump();
                // The method's context, exactly as a top-level signature reads
                // it: `(C v, …) =>` becomes a `TConstrained` around the body.
                let body = if self.at_sig_constraints() {
                    let cs = self.parse_sig_constraints()?.unwrap_or_default();
                    crate::ast::TypeExpr::TConstrained(cs, Box::new(self.parse_type_expr()?))
                } else {
                    self.parse_type_expr()?
                };
                body
            } else {
                // No signature on this line: the method was declared earlier in
                // the same body, and this line only supplies its default.
                methods
                    .iter()
                    .find(|(m, _): &&(String, crate::ast::TypeExpr)| *m == mname)
                    .map(|(_, s): &(String, crate::ast::TypeExpr)| s.clone())
                    .ok_or_else(|| {
                        self.error(&format!(
                            "method `{mname}` has no signature; declare `{mname} :: <type>;` first"
                        ))
                    })?
            };
            let mut default = None;
            if self.peek().tok == Tok::Eq {
                self.bump();
                // PARAMETERS BEFORE `=` were already collected above (`m1 x y =
                // …`), so this loop runs only for the form whose parameters sit
                // AFTER a signature: `m : T = x y -> body` is not Haskell, but
                // `m : T = …` with the parameters written after `:` is the
                // Report's `second k = …` shape only when the signature is
                // omitted — measurements: `m x y = e` (2 params before `=`) and
                // `k (compose …)` (0 before `=`, none after).
                //
                // Collecting AGAIN here ate the body's first identifier as a
                // PARAMETER, leaving `;` where the body should start.
                // Parameters may be written BEFORE `=` (`m x y = e`) or AFTER
                // it (`second k = compose (first k)`, the Report's shape for a
                // one-parameter default). Both are legal; only the before-`=`
                // form has been consumed already, so the loop here collects the
                // after-`=` one and must not steal the body's first token.
                while matches!(self.peek().tok, Tok::Ident(_)) {
                    let save = self.pos;
                    let (p, ps) = self.expect_ident()?;
                    // An identifier followed by `=`-body punctuation is the BODY;
                    // a parameter is followed by another identifier or by an
                    // application (which also starts with an identifier).
                    // A parameter is a BARE identifier; the body may also start
                    // with one (`m x y = x`). Disambiguate by what FOLLOWS the
                    // body-starting identifier: when the next token ENDS the
                    // method (`;` or `}`) it was the body (`m x y = x`), and when
                    // it starts an application (`(`, a literal, an operator) the
                    // identifier was a PARAMETER (`second k = compose (first k)`
                    // has `k` followed by `(`).
                    // A parameter must be followed by the START of another
                    // application — an identifier or `(` — because the body of a
                    // default is itself an application of the parameters.
                    //   `second k = compose (first k)` → `k` then `compose`  ⇒ param
                    //   `m x y = x <+> y`             → body `x` then `<+>`   ⇒ body
                    if !matches!(self.peek().tok, Tok::Ident(_) | Tok::LParen) {
                        self.pos = save;
                        break;
                    }
                    dparams.push(Param {
                        name: p,
                        span: ps,
                        bang: false,
                    });
                }
                let mut body = self.parse_expr(0, true)?;
                // A DEFAULT may carry a `where` block, exactly as an equation
                // can (Haskell 2010 §4.4.3.3): the Report's own `Integral`
                // defaults are `n `quot` d = q where (q, r) = quotRem n d`.
                // The block is attached as a `Let` inside the body, which is
                // the same shape `attach_where` produces for a definition.
                let wh = self.parse_trailing_where()?;
                if !wh.is_empty() {
                    let span = body.span();
                    body = crate::ast::Expr::Let {
                        decls: wh,
                        body: Box::new(body),
                        span,
                    };
                }
                // The parameters become the body's leading λ-nest — the ONE
                // representation of a multi-parameter binding (Haskell 2010
                // §4.4.3.1), exactly as `parse_equations` curries a definition.
                // A separate list beside the body was a second spelling of the
                // same fact, and every consumer had to reconcile the two.
                let body = Param::lambda_wrap(&dparams, body);
                default = Some(body);
            }
            // A method is registered ONCE. When this line carried the signature
            // it is new; when it only supplied a default for an earlier
            // declaration, the entry already exists — pushing it again made
            // `class_of_method` see a duplicate and answer `None`, which broke
            // dictionary resolution for every method declared this way.
            if sigs_here {
                methods.push((mname.clone(), sig));
            }
            if let Some(b) = default {
                defaults.push((mname, b));
            }
            // The separator is OPTIONAL before the closing brace — Haskell 2010
            // §3.17 makes `{ decls }` a layout-free block whose last item needs
            // no terminator, and GHC 9.10.3 measures it: `class A m where { f ::
            // m Int -> m Int }` compiles. Requiring it rejected the common
            // one-method class.
            if self.peek().tok != Tok::RBrace {
                self.eat(&Tok::Semi)?;
            }
        }
        self.eat(&Tok::RBrace)?;
        Ok(Decl::Class {
            module: self.module_id,
            name,
            var,
            supers,
            methods,
            defaults,
            span: self.span_from(start),
        })
    }

    /// A class-method name in a `typeclass` body or an `instance` body: a plain
    /// identifier (`show`, `fmap`) or — Haskell 2010 §4.4.1 — an operator name
    /// in parentheses (`(==)`, `(<)`, `(+)`), which is the same string the
    /// expression parser produces for a bare operator reference. Both spell the
    /// method's name, which is what `Expr::Ref("==")` resolves.
    fn expect_method_name(&mut self) -> Result<(String, Span), CompileError> {
        if self.peek().tok != Tok::LParen {
            return self.expect_ident();
        }
        let lparen = self.peek().clone();
        self.bump();
        let op = match bare_operator_name(&self.peek().tok) {
            Some(name) => name.to_string(),
            None => {
                let found = self.peek().tok.clone();
                return Err(CompileError::Parse {
                    msg: format!("expected an operator name between parentheses, found {found:?}"),
                    span: self.peek().span,
                });
            }
        };
        self.bump();
        self.eat(&Tok::RParen)?;
        Ok((op, lparen.span))
    }

    /// `instance C T where { m p1 p2 = body; }` — concrete instance. Each
    /// method optionally binds one or more parameters (`show f = f`,
    /// `fmap g xs = map g xs`), β-substituted at each call site.
    ///
    /// The head may be constraint-qualified and/or partially applied:
    /// `instance (Monad m) => Arrow (Kleisli m) where { … }`.
    fn parse_instance_def(&mut self) -> Result<Decl, CompileError> {
        let start = self.bump().span.start;
        let mut constraints = Vec::new();
        if self.peek().tok == Tok::LParen {
            // `(Monad m) =>` (comma-separated constraints inside parens).
            self.bump();
            loop {
                let (class, _) = self.expect_ident()?;
                let (var, _) = self.expect_ident()?;
                constraints.push((class, var));
                if self.peek().tok == Tok::RParen {
                    self.bump();
                    break;
                }
                if self.peek().tok == Tok::Comma {
                    self.bump();
                    continue;
                }
                return Err(self.error("expected ')' or ',' in instance constraint list"));
            }
            self.eat(&Tok::FatArrow)?;
        } else if let (Tok::Ident(class), Tok::Ident(var)) = (
            self.peek().tok.clone(),
            self.toks
                .get(self.pos + 1)
                .map(|t| t.tok.clone())
                .unwrap_or(Tok::Eof),
        ) {
            // `Num a =>` — the context of ONE constraint needs no parentheses.
            // Haskell 2010 §4.1.3: "The outer parentheses may be omitted when
            // n = 1." Measured on GHC 9.10.3 with -XHaskell2010:
            // `instance Num e => Num (FB e) where` compiles, while the
            // parenthesised and unparenthesised spellings are the same context.
            // Requiring the parentheses rejected a legal instance head with
            // `expected KwWhere, found FatArrow`.
            if matches!(
                self.toks.get(self.pos + 2).map(|t| &t.tok),
                Some(Tok::FatArrow)
            ) {
                self.pos += 2;
                constraints.push((class, var));
                self.eat(&Tok::FatArrow)?;
            }
        }
        let (class, _) = self.expect_ident()?;
        // Head: either a bare type (`List`, `Int`) or a parenthesized applied
        // type (`(Kleisli m)`, `(Tuple2 Int Int)`, `(Tuple2 Int (Tuple2 Int Int))`).
        // The head is a TYPE: a bare name (`List`, `Int`), a parenthesized
        // applied type (`(Kleisli m)`), or a BRACKETED one (`[Int]`, `[]`).
        // Haskell 2010 §4.3.2 puts no restriction on the head beyond its being a
        // type constructor application, and GHC 9.10.3 accepts all three —
        // measured: `instance F [Int] where …` and `instance F [] where …` both
        // compile. Accepting only `Ident`/`(` reported `expected identifier,
        // found LBracket` for every list instance.
        let head = match self.peek().tok {
            Tok::LParen => {
                self.bump();
                // `()` — the unit type as a whole instance head. Its own name is
                // `()` (Haskell 2010 §4.1.2 `gtycon → ()`), and §6.1.5 derives
                // six instances for it, so `instance Show ()` must parse. Without
                // this arm the `(` was consumed and `parse_type_atom` reported
                // `expected type expression, found RPar`.
                if self.peek().tok == Tok::RParen {
                    self.bump();
                    TypeExpr::TName("()".to_string())
                } else {
                    // `parse_paren_type` reads everything up to AND INCLUDING
                    // the closing `)`, which is exactly the state the `(` left
                    // us in: `(a, b)` becomes `Tuple2 a b`, `(Tuple2 Int)` an
                    // application, a bare `(Kleisli m)` an application too.
                    // `parse_type_atom` was wrong here — it reads ONE atom and
                    // stopped at the comma (`expected RParen, found Comma`), so
                    // a pair head was unparsable. Measured on GHC 9.10.3 with
                    // -XHaskell2010: `instance M0 (a, b) where` compiles.
                    let h = self.parse_paren_type()?;
                    h
                }
            }
            Tok::LBracket => self.parse_type_atom()?,
            _ => {
                let (t, _) = self.expect_ident()?;
                TypeExpr::TName(t)
            }
        };
        let (ty, head_args) = instance_head_key(&head);
        self.eat(&Tok::KwWhere)?;
        self.eat(&Tok::LBrace)?;
        let mut method_equations: Vec<(String, Vec<crate::ast::Equation>)> = Vec::new();
        while self.peek().tok != Tok::RBrace {
            let start_of_eq = self.cur();
            let (mname, patterns) = self.parse_method_head()?;
            // The equation itself — guards, `where`, body — is the SAME shape a
            // top-level definition's is, so it is parsed by the same function.
            let equation = self.parse_one_equation(patterns, start_of_eq)?;
            match method_equations.iter_mut().find(|(n, _)| *n == mname) {
                Some((_, eqs)) => eqs.push(equation),
                None => method_equations.push((mname, vec![equation])),
            }
            // Optional before `}`: `instance C T where { m x = e }` is accepted
            // by GHC 9.10.3, and requiring the `;` rejected it.
            if self.peek().tok != Tok::RBrace {
                self.eat(&Tok::Semi)?;
            }
        }
        self.eat(&Tok::RBrace)?;
        Ok(Decl::Instance {
            module: self.module_id,
            class,
            head,
            ty,
            constraints,
            head_args,
            method_equations,
            // Filled by `desugar` from `method_equations` — the parser states the
            // equations, and the clause merge is `desugar`'s job (one
            // implementation, shared with top-level definitions).
            method_bodies: Vec::new(),
            span: self.span_from(start),
        })
    }

    /// One instance/class method head: its name and its PARAMETERS in source
    /// order.
    ///
    /// Haskell 2010 §4.4.3.1's `funlhs` applies inside an instance too, so both
    /// spellings are accepted:
    ///
    /// - `fmap g xs = …`      — a bare name then variable parameters;
    /// - `a + b = …`           — the INFIX form, `pat varop pat`.
    ///
    /// The infix form needs no fixity: exactly two atom operands are in scope,
    /// so the rewrite to `(+) a b = …` is total.
    ///
    /// A constructor-pattern parameter (`(<*>) (Box g) (Box x) = …`) is legal in
    /// GHC but needs `Decl::Instance` to carry PATTERNS rather than names —
    /// recorded as a gap instead of half-supporting it here.
    /// The PATTERN an already-consumed identifier spelling denotes: a
    /// constructor application if it begins with an upper-case letter, a variable
    /// binding otherwise (Haskell 2010 §2.4 — the two are distinguished
    /// LEXICALLY, not by resolution).
    ///
    /// Used only for the INFIX method head (`a + b = …`), whose left operand has
    /// to be read as a name before the operator can be recognised.
    fn ident_as_apat(first: &str) -> Pattern {
        let name = ctor_alias(first).to_string();
        if name.chars().next().is_some_and(|c| c.is_uppercase()) {
            Pattern::Ctor(name, 0, Vec::new())
        } else {
            Pattern::Var(name)
        }
    }

    fn parse_method_head(&mut self) -> Result<(String, Vec<Pattern>), CompileError> {
        // The infix spelling starts with a BARE VARIABLE followed by an operator,
        // which is distinguishable from `fmap g xs` only after looking one token
        // past the first name. A parenthesized head `(<+>) a b` names the
        // operator directly and is not the infix form.
        if let Tok::Ident(first) = &self.peek().tok {
            let first = first.clone();
            let after = self.cur() + 1;
            let op_tok = self.toks.get(after).map(|t| t.tok.clone());
            let backtick = op_tok.as_ref() == Some(&Tok::Backtick);
            let operator = op_tok.as_ref().and_then(bare_operator_name);
            if backtick || operator.is_some() {
                self.bump();
                let op = if backtick {
                    self.bump();
                    let (name, _) = self.expect_ident()?;
                    self.eat(&Tok::Backtick)?;
                    name
                } else {
                    let op = operator.expect("checked above").to_string();
                    self.bump();
                    op
                };
                let right = self.parse_apat()?;
                return Ok((
                    op,
                    vec![
                        // The LEFT operand was read as an `Ident` above (the
                        // infix test needs to look past it), so it is rebuilt as
                        // the pattern its spelling denotes: a CONSTRUCTOR if it
                        // begins with an upper-case letter (§2.4), a VARIABLE
                        // otherwise.
                        Self::ident_as_apat(&first),
                        right,
                    ],
                ));
            }
        }
        let (mname, _) = self.expect_method_name()?;
        // Haskell 2010 §4.4.3: `funlhs → var apat {apat}`. An `apat` is ANY
        // atomic pattern — a constructor (`show True = …`), a literal, a tuple,
        // or a variable — so the arguments are parsed as PATTERNS, never as
        // names.
        //
        // MEASURED before this: the loop accepted only `Tok::Ident(_)`, which
        // includes a CONSTRUCTOR identifier, so `show True = "True"` bound a
        // VARIABLE named `True`; with two clauses the second then overwrote the
        // first and `show True` answered `"False"`.
        let (patterns, _) = self.parse_equation_arg_patterns()?;
        Ok((mname, patterns))
    }

    /// `foreign ["external"] name : TypeExpr;` — a foreign builtin signature
    /// declared in the language. The optional string names the external
    /// entity (Haskell 2010 §8.4, §8.5.1); when omitted it defaults to `name`.
    /// Parsed by the standard type parser; the carried arrow's `FixedBuffer`
    /// channels are ordinary buffer arguments. Like every sibling decl parser
    /// (data/sum/typeclass/instance/alias/newtype), leaves the trailing `;` for the
    /// caller (`parse_module` / `parse_where_block`) to consume.
    fn parse_foreign_def(&mut self) -> Result<Decl, CompileError> {
        let start = self.bump().span.start;
        let external = if let Tok::Str(s) = self.peek().tok.clone() {
            self.bump();
            Some(s)
        } else {
            None
        };
        let (name, _) = self.expect_ident()?;
        self.eat(&Tok::Colon)?;
        let sig = self.parse_type_expr()?;
        // §8.5.1: an omitted entity string defaults to the imported variable's
        // name (and an explicitly empty string is the same omission).
        let symbol = match external {
            Some(s) if !s.is_empty() => s,
            _ => name.clone(),
        };
        Ok(Decl::Foreign {
            module: self.module_id,
            name,
            sig,
            // A source-written `foreign` declaration is a HOST boundary. The
            // compiler's own primitives are assembled in Rust (`compiler.rs`)
            // with the same symbol-only `ForeignBody::Host` shape.
            body: crate::ast::ForeignBody::Host { symbol },
            span: self.span_from(start),
        })
    }

    fn parse_where_block(&mut self) -> Result<Vec<Decl>, CompileError> {
        // The layout pass has already braced the block (Haskell 2010 §10.3), so
        // there is ONE form here — a `{ d; d; … }` — whether the program wrote
        // the braces or the offside rule supplied them.
        self.eat(&Tok::LBrace)?;
        let mut decls = Vec::new();
        loop {
            self.skip_pending_guard_rbrace();
            if self.peek().tok == Tok::RBrace {
                break;
            }
            decls.push(self.parse_def()?);
            if self.peek().tok == Tok::Semi {
                self.bump();
            }
        }
        self.eat(&Tok::RBrace)?;
        Ok(decls)
    }

    /// Pratt loop. When `no_comma` is set, a top-level `,` terminates the
    /// expression instead of being parsed as the `Par` combinator — used inside
    /// an application's argument list where `,` is a separator. Grouping parens
    /// reset this so `,` means `Par` again.
    fn parse_expr(&mut self, min_bp: u8, no_comma: bool) -> Result<Expr, CompileError> {
        // A brace-literal licence is good for exactly ONE atom: the outermost
        // prefix of this expression. `brace_value_ok` says "this POSITION
        // supplies a type"; it is converted here into a one-shot licence for the
        // atom and cleared, so any construct that descends into a further
        // expression before reaching an atom (`let … in`, `case`, a λ body, an
        // operator operand) starts its own `parse_expr` with no licence. Measured
        // on GHC 9.10.3: `R { x = { y = 1.0 } }`, `[ { y = 8.0 } ]` and
        // `R { x = let q = 1.0 in { y = 2.0 } }` are ALL `parse error on input
        // '{'`. Without the one-shot rule the licence leaked through the whole
        // subtree and every one of them was accepted.
        let licensed = std::mem::take(&mut self.brace_value_ok);
        self.brace_atom_licensed = licensed;
        let mut lhs = self.parse_prefix(no_comma)?;
        loop {
            // The spelling is OWNED: the rest of the loop mutates `self`, so a
            // borrow of the token stream cannot survive it.
            let Some((op_name, l_bp, r_bp)) = self.peek_infix() else {
                break;
            };
            if l_bp < min_bp {
                break;
            }
            // A left section's trailing operator is the section's, not this
            // expression's: stop before consuming it.
            if self.section_stop == Some(self.cur()) {
                break;
            }
            let is_backtick = op_name == BACKTICK_OP;
            self.bump();
            // `` e1 `f` e2 `` ≡ `f e1 e2`. The function name sits BETWEEN the
            // backticks, so it and the closing backtick are consumed before the
            // right operand is parsed. A non-identifier between the backticks
            // (`` x `+` y ``, `` x `` y ``) is a clean parse error.
            if is_backtick {
                let (name, _) = self.expect_ident()?;
                self.eat(&Tok::Backtick)?;
                let rhs = self.parse_expr(r_bp, no_comma)?;
                let span = lhs.span().merge(rhs.span());
                lhs = Expr::apply_chain(name, vec![lhs, rhs], self.module_id, span);
                continue;
            }
            let rhs = self.parse_expr(r_bp, no_comma)?;
            // Haskell 2010 §4.4.2: the `infix 4` operators are
            // NON-associative, so `a == b == c` is an error rather than a
            // left-fold. The fixity table expresses it as `l_bp == r_bp`, so a
            // second operator at the same level stops the loop; this reports
            // WHY rather than silently terminating.
            if crate::fixity::is_non_associative(&op_name) {
                if let Some((next_name, next_l_bp, _)) = self.peek_infix() {
                    if next_l_bp == l_bp {
                        let p = self.peek();
                        return Err(CompileError::Parse {
                            msg: format!(
                                "operator `{next_name}` is non-associative with `{op_name}` \
                                 (Haskell 2010 §4.4.2): add parentheses"
                            ),
                            span: p.span,
                        });
                    }
                }
            }
            lhs = desugar_infix_op(&op_name, lhs, rhs, self.module_id);
        }
        // `e :: T` — an expression type annotation (Haskell 2010 §3.12:
        // `exp → infixexp :: [context =>] type`). The annotated side is an
        // `infixexp`, so the annotation binds looser than every operator and
        // looser than juxtaposed application: `f x :: T` is `(f x) :: T` and
        // `a + b :: T` is `(a + b) :: T`. Only an `exp`-level call (min_bp 0)
        // may absorb it; a right operand of an operator (`parse_expr(r_bp)`
        // with r_bp > 0) must stop before it so the annotation applies to the
        // whole infix expression.
        //
        // GHC evidence for the level (checked against ghc 9.10): `1.0 + 2 ::
        // Int` reports `No instance for ‘Fractional Int’` on the literal
        // `1.0` — i.e. it read `(1.0 + 2) :: Int`, not `1.0 + (2 :: Int)`.
        //
        // The type ends at the declaration boundary, which the LAYOUT PASS made
        // a `;`/`}` (Haskell 2010 §10.3): an annotation that continues onto the
        // following line (`f x = x` / `  :: Int`) cannot swallow the next
        // binding, because that binding is a separate item in the stream.
        if min_bp == 0 && self.peek().tok == Tok::DoubleColon {
            self.bump();
            let start = lhs.span().start;
            let ty = self.parse_sig_type()?;
            let span = Span::new(start, self.span_from(start).end);
            // Nothing may follow the annotation in this expression: in Haskell
            // 2010 the `exp :: type` production is complete once the type is
            // read, so `1 :: Int + 2` is a parse error (not `(1 :: Int) + 2`).
            return Ok(Expr::Annot {
                expr: Box::new(lhs),
                ty,
                span,
            });
        }
        Ok(lhs)
    }

    fn parse_prefix(&mut self, no_comma: bool) -> Result<Expr, CompileError> {
        let t = self.peek().clone();
        match t.tok {
            Tok::KwLet => {
                self.bump();
                let decls = self.parse_where_block()?;
                self.eat(&Tok::KwIn)?;
                let body = self.parse_expr(0, no_comma)?;
                let span = t.span.merge(body.span());
                Ok(Expr::Let {
                    decls,
                    body: Box::new(body),
                    span,
                })
            }
            // UNARY MINUS (§3.4: "the special syntax for prefix negation").
            // Positional, not lexical: a `-` in PREFIX position is negation, so
            // the SPELLING decides, not the token variant.
            _ if is_minus_tok(&t.tok) => {
                self.bump();
                let inner = self.parse_expr(15, no_comma)?;
                let span = t.span.merge(inner.span());
                Ok(Expr::Neg(Box::new(inner), span))
            }
            Tok::KwIf => {
                // `if c then a else b` IS `case c of { True -> a; False -> b }`.
                // The Report spells no `if` construct (Haskell 2010 §3.14 gives
                // the identity) and GHC 9.10.3 `-ddump-ds` produces the same Core
                // for both, so the sugar is removed HERE and no later pass has a
                // second branching form to keep in step.
                self.bump();
                let cond = self.parse_expr(0, false)?;
                self.eat(&Tok::KwThen)?;
                let then = self.parse_expr(0, true)?;
                self.eat(&Tok::KwElse)?;
                let els = self.parse_expr(0, true)?;
                let span = t.span.merge(els.span());
                Ok(Expr::Match {
                    scrutinee: Box::new(cond),
                    arms: vec![
                        crate::ast::MatchArm {
                            pattern: crate::ast::Pattern::Ctor("True".to_string(), 0, Vec::new()),
                            guards: vec![(Vec::new(), then)],
                            span,
                        },
                        crate::ast::MatchArm {
                            pattern: crate::ast::Pattern::Ctor("False".to_string(), 0, Vec::new()),
                            guards: vec![(Vec::new(), els)],
                            span,
                        },
                    ],
                    span,
                })
            }
            Tok::KwCase => {
                self.bump();
                let scrutinee = self.parse_expr(0, false)?;
                self.eat(&Tok::KwOf)?;
                // The alternatives are a BRACED block by now: the layout pass
                // braced the offside form (Haskell 2010 §10.3), so this reads one
                // shape.
                self.eat(&Tok::LBrace)?;
                let mut arms = Vec::new();
                loop {
                    self.skip_pending_guard_rbrace();
                    if self.peek().tok == Tok::RBrace {
                        break;
                    }
                    let pat_span = self.peek().span;
                    let pattern = self.parse_pattern()?;
                    let mut guards = Vec::new();
                    if self.peek().tok == Tok::Pipe {
                        // Guarded arm: `pat | gs1 -> b1 | gs2 -> b2` — the
                        // first alternative's guards are written explicitly.
                        while self.peek().tok == Tok::Pipe {
                            self.bump();
                            let g = self.parse_guard_sequence()?;
                            self.eat(&Tok::ThinArrow)?;
                            let b = self.parse_expr(0, true)?;
                            guards.push((g, b));
                        }
                    } else {
                        // Bare arm: `pat -> body | gs1 -> b1 | ...` — the
                        // first alternative is unconditional (empty guards).
                        self.eat(&Tok::ThinArrow)?;
                        let first = self.parse_expr(0, true)?;
                        guards.push((Vec::new(), first));
                        while self.peek().tok == Tok::Pipe {
                            self.bump();
                            let g = self.parse_guard_sequence()?;
                            self.eat(&Tok::ThinArrow)?;
                            let b = self.parse_expr(0, true)?;
                            guards.push((g, b));
                        }
                    }
                    let arm_span = pat_span.merge(guards.last().unwrap().1.span());
                    let where_decls = self.parse_trailing_where()?;
                    let mut guards = guards;
                    if !where_decls.is_empty() {
                        for (gs, _) in guards.iter_mut() {
                            gs.insert(0, crate::ast::Guard::Let(where_decls.clone()));
                        }
                    }
                    arms.push(MatchArm {
                        pattern,
                        guards,
                        span: arm_span,
                    });
                    if self.peek().tok == Tok::Semi {
                        self.bump();
                    }
                }
                self.eat(&Tok::RBrace)?;
                // Span from the `case` keyword through the last arm (an empty
                // arm list falls back to the keyword alone).
                let span = arms.last().map(|a| t.span.merge(a.span)).unwrap_or(t.span);
                Ok(Expr::Match {
                    scrutinee: Box::new(scrutinee),
                    arms,
                    span,
                })
            }
            Tok::Backslash => {
                self.bump();
                // Haskell 2010 §3.3, verbatim:
                //
                //     lexp  →  \ apat1 … apatn -> exp     (n ≥ 1)
                //
                // `n ≥ 1` is the REPORT's rule: a lambda takes one OR MORE
                // parameters. This used to be rejected ("a lambda is strictly
                // unary"), which refused a legal program at PARSE time — before
                // any typing could disagree. MEASURED against GHC 9.10.3
                // (-XHaskell2010), which accepts all of these and types the two
                // spellings identically:
                //
                //     a = \x y z -> x        :: p1 -> p2 -> p3 -> p1
                //     b = \x -> \y -> \z -> x :: p1 -> p2 -> p3 -> p1
                //     c = map (\a b -> b)     :: [a] -> [t -> t]
                //
                // The CORE stays unary: `\p1 … pn -> e` is the nest
                // `\p1 -> … -> \pn -> e` (§3.3's own translation introduces one
                // variable per parameter). The arity is therefore SOURCE SUGAR,
                // and accepting it costs the core nothing.
                //
                // Both forms are collected by ONE loop: consecutive `apat`s
                // before a `->` are parameters of the same LEVEL, and a `\`
                // after the `->` opens the next level. A LOOP rather than
                // recursion, because each level would otherwise cost a stack
                // frame: measured, a 56-lambda expression aborted the compiler
                // on a 2 MiB stack before desugaring even started.
                let mut levels: Vec<(Param, Option<Pattern>, Span)> = Vec::new();
                loop {
                    // A λ-parameter is a PATTERN (Haskell 2010 §3.3: `\apat -> e`).
                    // `\x -> e` binds a variable; `\(x, y) -> e` destructures,
                    // which is the same match a `case` performs.
                    let level_span = self.peek().span;
                    let (param, pattern) = self.parse_lambda_param()?;
                    levels.push((param, pattern, level_span));
                    if self.peek().tok != Tok::ThinArrow {
                        // No `->` yet: this apat is followed by ANOTHER apat of
                        // the SAME level (`\x y -> …`), so keep collecting. A
                        // non-parameter here is a genuine syntax error, and
                        // `parse_lambda_param` reports it.
                        continue;
                    }
                    self.bump();
                    if self.peek().tok != Tok::Backslash {
                        break;
                    }
                    // `… -> \y -> …`: the next LEVEL of the nest.
                    self.bump();
                }
                let mut body = self.parse_expr(0, true)?;
                for (param, pattern, level_span) in levels.into_iter().rev() {
                    let span = level_span.merge(body.span());
                    body = match pattern {
                        // A variable parameter is the ordinary λ.
                        None => Expr::Lambda {
                            param: Box::new(param),
                            body: Box::new(body),
                            span,
                        },
                        // A DESTRUCTURING parameter is the `case` it denotes:
                        // `\(x, y) -> e` is `\$p -> case $p of { (x, y) -> e }`.
                        // The scrutinee name is `$`-prefixed so no source
                        // identifier can capture it.
                        Some(pat) => {
                            let scrutinee =
                                Expr::Ref(param.name.clone(), self.module_id, level_span);
                            Expr::Lambda {
                                param: Box::new(param.clone()),
                                body: Box::new(Expr::Match {
                                    scrutinee: Box::new(scrutinee),
                                    arms: vec![crate::ast::MatchArm {
                                        pattern: pat,
                                        guards: vec![(Vec::new(), body)],
                                        span,
                                    }],
                                    span,
                                }),
                                span,
                            }
                        }
                    };
                }
                Ok(body)
            }
            Tok::KwDo => self.parse_do_block(),
            Tok::Ident(name) => {
                let start = t.span.start;
                // `true` / `false` resolve to the constructors `True` /
                // `False` they name (the Report's spelling is canonical).
                let name = ctor_alias(&name).to_string();
                self.bump();
                // `P { x = 1.0, y = 2.0 }` — a record CONSTRUCTION, which is
                // ONE node naming its constructor (`Expr::Ctor`), not an
                // application of `P` to a field bundle.
                //
                // This is the only place a brace may follow a name, and the name
                // here is a CONSTRUCTOR: GHC reads `{ … }` after a name by what
                // the name IS — a construction for a constructor, an UPDATE for a
                // variable (`p { x = 9.0 }` desugars to a `case` + constructor) —
                // so no reference to a value is involved at this point.
                if self.peek().tok == Tok::LBrace {
                    let ctor = self.parse_ctor_fields(name, start)?;
                    // A construction is an ordinary VALUE, so it may be the
                    // CALLEE of further arguments — `eq_parametric { … }
                    // (square 0.0 1.0 0.0)` passes the config and then the
                    // input buffer. Returning here made the following `(…)`
                    // re-parse as a parenthesized OPERATOR, which is the error
                    // that surfaced.
                    if is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0) {
                        let mut args = Vec::new();
                        while is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0)
                        {
                            args.push(self.parse_atom(true)?);
                        }
                        let span = self.span_from(start);
                        return Ok(Expr::apply_to(ctor, args, span));
                    }
                    return Ok(ctor);
                }
                if self.peek().tok == Tok::Dot {
                    let proj = self.parse_field(Expr::Ref(name, self.module_id, t.span), start)?;
                    if is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0) {
                        // `k.unKleisli p.first` — apply a field projection as
                        // the callee (field access binds tighter than
                        // application).
                        let mut args = Vec::new();
                        while is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0)
                        {
                            args.push(self.parse_atom(true)?);
                        }
                        let span = self.span_from(start);
                        Ok(Expr::apply_to(proj, args, span))
                    } else {
                        Ok(proj)
                    }
                } else if is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0) {
                    let mut args = Vec::new();
                    while is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0) {
                        args.push(self.parse_atom(true)?);
                    }
                    // `Expr::Apply` carries at least one argument by contract (see
                    // the variant's doc): a bare name is `Expr::Ref`, because
                    // Haskell 2010 has no zero-argument application and a
                    // CONSTANT is a CAF rather than an application. This branch
                    // is only reached when the next token STARTS an argument, so
                    // the list cannot be empty — the assert states the contract
                    // instead of leaving it to the reader.
                    debug_assert!(!args.is_empty(), "Apply requires at least one argument");
                    let span = t.span.merge(args.last().unwrap().span());
                    Ok(Expr::apply_chain(name, args, self.module_id, span))
                } else {
                    Ok(Expr::Ref(name, self.module_id, t.span))
                }
            }
            _ => self.parse_atom(false),
        }
    }

    /// `do { stmt; stmt; expr }` — monadic sequencing.
    ///
    /// The block is kept as [`Expr::Do`](crate::ast::Expr::Do), NOT desugared to
    /// a `bind` chain: a block's LENGTH must not become tree depth (OD-73), and
    /// no pass may recognise the sugar by the name `bind`. Desugaring happens
    /// once, in the desugaring pass.
    fn parse_do_block(&mut self) -> Result<Expr, CompileError> {
        let start = self.bump().span.start; // consume `do`
                                            // The block is BRACED by now — the program's braces or the layout pass's
                                            // (Haskell 2010 §10.3) — so the offside column is gone.
        let braced = true;
        self.eat(&Tok::LBrace)?;
        let mut stmts: Vec<DoStmt> = Vec::new();
        let mut result: Option<Expr> = None;
        loop {
            if self.peek().tok == Tok::RBrace {
                break;
            }
            // A `do` statement whose left side is a PATTERN: `pat <- e`
            // (Haskell 2010 §3.14). `_ <- e` binds nothing; `x <- e` a variable;
            // `Just x <- e`, `(a, b) <- e`, `[a] <- e`, `r@(x : _) <- e` any
            // other pattern. Try a pattern first; if no `<-` follows, rewind
            // and parse the statement as an ordinary expression.
            if is_pattern_start(&self.peek().tok)
                || matches!(self.peek().tok, Tok::Ident(_) | Tok::Wire)
            {
                let save = self.pos();
                if let Ok(pat) = self.parse_pattern() {
                    if self.peek().tok == Tok::LArrow {
                        self.bump();
                        let e = self.parse_expr(0, true)?;
                        stmts.push(DoStmt::Bind(pat, e));
                        if braced {
                            self.eat(&Tok::Semi)?;
                        }
                        continue;
                    }
                }
                self.seek(save);
            }
            if matches!(self.peek().tok, Tok::KwLet) {
                self.bump();
                // `let decls` is a DECLARATION BLOCK, and the layout pass has
                // already braced it (Haskell 2010 §10.3) — so this is the SAME
                // block reader a `where` clause uses, and every binding form
                // (`x = e`, `f p = e`, `(q, r) = e`, `Just x = e`) comes for
                // free. The `;` that follows belongs to the `do` block, so it is
                // consumed here: the statement loop expects the next statement
                // to start.
                let decls = self.parse_where_block()?;
                stmts.push(DoStmt::Let(decls));
                if self.peek().tok == Tok::Semi {
                    self.bump();
                }
                continue;
            }
            let e = self.parse_expr(0, true)?;
            if self.peek().tok == Tok::Semi {
                self.bump();
                // A trailing `;` before `}`: the statement is the block's
                // result expression (`do { x <- mx; pure x; }`).
                if self.peek().tok == Tok::RBrace {
                    result = Some(e);
                    break;
                }
                stmts.push(DoStmt::Stmt(e));
            } else {
                result = Some(e);
                break;
            }
        }
        self.eat(&Tok::RBrace)?;
        let result = result.ok_or_else(|| self.error("do block must end with an expression"))?;
        // `do` stays a FIRST-CLASS node: the block's length must not become tree
        // depth, and no pass may recognise a desugared `bind` by name. The
        // statements are converted where the sugar lives (desugaring), which is
        // also where a trampoline belongs.
        let stmts = stmts
            .into_iter()
            .map(|s| match s {
                DoStmt::Bind(p, e) => crate::ast::DoStmt::Bind(p, Box::new(e)),
                DoStmt::Let(ds) => crate::ast::DoStmt::Let(ds),
                DoStmt::Stmt(e) => crate::ast::DoStmt::Stmt(Box::new(e)),
            })
            .collect();
        let _ = start;
        Ok(crate::ast::Expr::Do {
            stmts,
            result: Box::new(result),
            span: self.span_from(start),
        })
    }

    /// Parse a `.field` or `.field := value` postfix after a leading record
    /// expression. `self.peek()` must be the `.` token.
    fn parse_field(&mut self, record: Expr, start: usize) -> Result<Expr, CompileError> {
        self.bump();
        let (field, _) = self.expect_ident()?;
        if self.peek().tok == Tok::ColonEq {
            self.bump();
            let value = self.parse_expr(0, false)?;
            Ok(Expr::FieldUpdate {
                record: Box::new(record),
                field,
                value: Box::new(value),
                span: self.span_from(start),
            })
        } else {
            Ok(Expr::FieldProject {
                record: Box::new(record),
                field,
                span: self.span_from(start),
            })
        }
    }

    /// Parse the `{ name: value, … }` part of a record CONSTRUCTION.
    ///
    /// The caller supplies the constructor's name and its span: a brace literal
    /// is never an expression on its own (Haskell 2010 §3.15 — GHC answers
    /// `parse error on input '{'` for `z = { x = 1.0 }`), so there is no
    /// detached form to return.
    fn parse_ctor_fields(&mut self, ctor: String, start: usize) -> Result<Expr, CompileError> {
        self.eat(&Tok::LBrace)?;
        // A RECORD construction: every field is NAMED. Positional
        // constructions are built as `CtorApp`-shaped `Ctor`s with
        // `None` names (see the tuple and constructor paths).
        let mut fields: Vec<(Option<String>, Expr)> = Vec::new();
        if self.peek().tok == Tok::RBrace {
            self.bump();
            return Ok(Expr::Ctor {
                ctor,
                fields,
                // No module exists at parse time; `adopt` stamps the owner.
                owner: 0,
                span: self.span_from(start),
            });
        }
        loop {
            let (key, _) = self.expect_ident()?;
            // Haskell 2010 §3.15: a record CONSTRUCTION binds values with `=`.
            self.eat(&Tok::Eq)?;
            // A field's value carries the field's type, so a nested record
            // literal needs no constructor of its own (`ch: { vol: 0.8 }`).
            let was = self.brace_value_ok;
            self.brace_value_ok = true;
            let val = self.parse_expr(0, true);
            self.brace_value_ok = was;
            fields.push((Some(key), val?));
            if self.peek().tok == Tok::Comma {
                self.bump();
                if self.peek().tok == Tok::RBrace {
                    break;
                }
            } else if self.peek().tok == Tok::RBrace {
                break;
            } else {
                return Err(self.error("expected ',' or '}' in literal"));
            }
        }
        self.eat(&Tok::RBrace)?;
        Ok(Expr::Ctor {
            ctor,
            fields,
            owner: 0,
            span: self.span_from(start),
        })
    }

    /// Parse a single atom. `arg_list` is true when the atom is a juxtaposed
    /// argument of an enclosing application: a parenthesized expression in that
    /// position is a plain argument and must not absorb the following atoms as
    /// its own application (`fmap (fn x -> x) [1.0]` — the lambda is fmap's
    /// first argument). A bare parenthesized expression (`arg_list == false`)
    /// followed by atom-starting tokens is an application of the parenthesized
    /// callee: `(k.unKleisli) p.first`.
    fn parse_atom(&mut self, arg_list: bool) -> Result<Expr, CompileError> {
        let t = self.bump();
        match t.tok {
            Tok::Int(v) => Ok(Expr::NumericLit(crate::ast::NumericLit::Integer(v), t.span)),
            Tok::FractionalLit(v, text) => Ok(Expr::NumericLit(
                crate::ast::NumericLit::Fractional(Box::new(v.clone()), text.clone()),
                t.span,
            )),
            Tok::Str(s) => {
                // `String` is `[Char]` (Haskell 2010 §6.1.2), so a string
                // literal is a character list: `'a' : 'b' : … : []`. The
                // desugaring happens here, so the AST has one list
                // representation and no string-literal node.
                //
                // Spans mirror the list-literal desugaring: the cons links and
                // the trailing `[]` share the literal's whole span (every one
                // denotes `[Char]`), while each character gets its own
                // one-byte sub-span so inference's span-keyed type map does
                // not overwrite a character's `Char` type with the list type.
                let span = t.span;
                let mut acc =
                    Expr::Ref(crate::types::ty::LIST_TY.to_string(), self.module_id, span);
                if s.is_empty() {
                    // An EMPTY string is `[]` typed as `String` = `[Char]`,
                    // not the polymorphic empty list `[a]`: `show ""` and
                    // `"" == ""` must select the `[Char]` instances.
                    acc = Expr::Annot {
                        expr: Box::new(acc),
                        ty: crate::ast::TypeExpr::TApp(
                            crate::types::ty::LIST_TY.to_string(),
                            vec![crate::ast::TypeExpr::TName("Char".to_string())],
                        ),
                        span,
                    };
                    return Ok(acc);
                }
                for (i, c) in s.chars().enumerate().collect::<Vec<_>>().into_iter().rev() {
                    let ch_span = crate::error::Span::new(span.start + i, span.start + i + 1);
                    acc = Expr::apply_chain(
                        ":",
                        vec![Expr::Ch(c, ch_span), acc],
                        self.module_id,
                        span,
                    );
                }
                Ok(acc)
            }
            // `'a'` — a character literal, `C#` applied to its code point
            // (Haskell 2010 §6.1.2: the literals are the type's constructors).
            Tok::Ch(c) => Ok(Expr::Ch(c, t.span)),
            Tok::Question => {
                let start = t.span.start;
                let (name, _) = self.expect_ident()?;
                let default = if self.peek().tok == Tok::Eq {
                    self.bump();
                    Some(Box::new(self.parse_expr(0, false)?))
                } else {
                    None
                };
                Ok(Expr::ActorParam {
                    name,
                    default,
                    span: self.span_from(start),
                })
            }
            // AN OPERATOR SYMBOL IN PREFIX POSITION IS ITS OWN NAME (§2.4, §3.4).
            // `(` is where the parenthesized form starts, but a bare `-` (unary
            // negation) and a section's `-` reach here too. `(op)` is handled by
            // the parenthesis arm; this arm is a symbol used as an EXPRESSION,
            // which only `-` and a few wiring operators do.
            Tok::Symbol(name) => Ok(Expr::Ref(name.clone(), self.module_id, t.span)),
            Tok::Ident(name) => {
                // `true` / `false` resolve to the constructors `True` /
                // `False` they name (the Report's spelling is canonical).
                let name = ctor_alias(&name).to_string();
                if self.peek().tok == Tok::Dot {
                    let proj =
                        self.parse_field(Expr::Ref(name, self.module_id, t.span), t.span.start)?;
                    Ok(proj)
                } else {
                    Ok(Expr::Ref(name, self.module_id, t.span))
                }
            }
            Tok::LParen => {
                // `()` — the unit literal. `t` is the already-consumed LParen;
                // the RParen is the next token.
                if self.peek().tok == Tok::RParen {
                    self.bump();
                    return Ok(Expr::Void(t.span));
                }
                // `(,)`, `(,,)`, … — the tuple CONSTRUCTOR as an ordinary
                // curried function. Haskell 2010 §3.8: "The constructor for an
                // n-tuple is denoted by `(,…,)`, where there are n − 1 commas.
                // Thus `(a,b,c)` and `(,,) a b c` denote the same value."
                //
                // GHC 9.10.3 accepts `v = (,) 1 2` and `w = (,,) 1 2 3`; rill
                // answered `unexpected token Comma`. The arity is commas + 1 and
                // the name is the same `TupleN` the tuple TYPE `(,) Int Double`
                // already resolves to.
                if self.peek().tok == Tok::Comma {
                    let start = t.span.start;
                    let mut commas = 0usize;
                    while self.peek().tok == Tok::Comma {
                        self.bump();
                        commas += 1;
                    }
                    self.eat(&Tok::RParen)?;
                    let ctor = crate::types::ty::tuple_ctor_name(commas + 1);
                    let callee = Expr::Ref(ctor, self.module_id, self.span_from(start));
                    // `(,) 1.0 2.0` applies the constructor, exactly like any
                    // other named constructor in value position.
                    if !arg_list
                        && is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0)
                    {
                        let mut args = Vec::new();
                        while is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0)
                        {
                            args.push(self.parse_atom(true)?);
                        }
                        let span = self.span_from(start);
                        return Ok(Expr::apply_to(callee, args, span));
                    }
                    return Ok(callee);
                }
                // `(++)`, `(+)`, … — a parenthesized operator is a reference to
                // that operator as an ordinary function value (Haskell 2010
                // §3.5).
                if let Some(op_name) = self.bare_operator_ref() {
                    let start = t.span.start;
                    self.bump(); // the operator token
                    self.bump(); // the `)`
                    let callee =
                        Expr::Ref(op_name.to_string(), self.module_id, self.span_from(start));
                    // `(++) xs ys` applies the operator value, exactly like
                    // `(+) 1.0 2.0`. As an argument (`f (++)`), the callee is
                    // the whole atom.
                    if !arg_list
                        && is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0)
                    {
                        let mut args = Vec::new();
                        while is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0)
                        {
                            args.push(self.parse_atom(true)?);
                        }
                        let span = self.span_from(start);
                        return Ok(Expr::apply_to(callee, args, span));
                    }
                    return Ok(callee);
                }
                // `(+ 1.0)`, `(++ [1.0])` — a RIGHT section (Haskell 2010 §3.5):
                // `(op e)` ≡ `\x -> x op e`. The literal is the operator's
                // SECOND operand, which is what makes `(1.0 -)` and `(- 1.0)`
                // different values.
                //
                // A section holds exactly ONE operand, so the group must close
                // right after it. `(% 1 2)` is NOT a section — it is the
                // operator applied to two arguments, equivalent to `((% 1) 2)`.
                // MEASURED on GHC 9.10.3 with `Data.Ratio.%`:
                //
                //     x = (% 1 2)  :: Ratio Integer   -> `a1 -> Ratio a1` (error:
                //                                           it is an APPLICATION)
                //     s = (% 1); s 2 :: Ratio Integer -> ok (a SECTION)
                //
                // Treating the two-argument form as a section made `(% 1 2)` a
                // parse error instead of an application.
                if let Some(op_name) = self.right_section_operator() {
                    let start = t.span.start;
                    self.bump(); // the operator token
                    let operand = self.parse_expr(0, false)?;
                    // Only a group that closes HERE is a section; anything else
                    // is `(op e1 e2 …)` — the operator applied to arguments.
                    if self.peek().tok == Tok::RParen {
                        self.eat(&Tok::RParen)?;
                        let param = implicit_section_param();
                        // A right section is `\x -> x <op> operand`, and
                        // `<op> operand` is the operator's OWN NAME applied to
                        // the operand — no enum lookup, so `(%%)` works (§3.5
                        // defines sections for every infix operator).
                        let span = t.span.merge(operand.span());
                        let body = Expr::apply_chain(
                            op_name,
                            vec![Expr::Ref(param.clone(), self.module_id, t.span), operand],
                            self.module_id,
                            span,
                        );
                        return self.finish_section(start, param, body, arg_list);
                    }
                    // `(op e1 e2 …)`: the operator is a first-class function and
                    // the group is an ordinary application of it. `(% 1 2)` is
                    // `((% 1) 2)`, exactly the curried form GHC measures.
                    let callee =
                        Expr::Ref(op_name.to_string(), self.module_id, self.span_from(start));
                    let mut args = vec![operand];
                    while is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0) {
                        args.push(self.parse_atom(true)?);
                    }
                    self.eat(&Tok::RParen)?;
                    return Ok(Expr::apply_to(callee, args, self.span_from(start)));
                }
                let start = t.span.start;
                // `(expr op)` — a LEFT section (Haskell 2010 §3.5): `(e op)` ≡
                // `\x -> e op x`. Detected by LOOKAHEAD because the group's
                // trailing operator has no right operand, so the ordinary
                // expression parser would stop on it (or report it as an
                // unexpected `)`).
                if let Some((op_name, op_idx)) = self.left_section_shape() {
                    let saved_stop = self.section_stop;
                    self.section_stop = Some(op_idx);
                    let inner = self.parse_expr(0, false);
                    self.section_stop = saved_stop;
                    let inner = inner?;
                    self.seek(op_idx);
                    self.bump(); // the operator token
                    self.bump(); // the `)`
                    let param = implicit_section_param();
                    // A left section is `\x -> inner <op> x`, i.e. the
                    // operator's own NAME applied to both operands (§3.5).
                    let span = inner.span().merge(t.span);
                    let body = Expr::apply_chain(
                        op_name,
                        vec![inner, Expr::Ref(param.clone(), self.module_id, t.span)],
                        self.module_id,
                        span,
                    );
                    return self.finish_section(start, param, body, arg_list);
                }
                let inner = self.parse_expr(0, false)?;
                // `(a, b, c)` — a TUPLE literal (Haskell 2010 §3.4). The comma
                // chain is assembled HERE, at the only place that can see the
                // closing `)`, never in the operator loop: a comma is not an
                // operator (GHC: `parse error on input ','` for `x = 1, 2`), and
                // an operator-level chain merged the two components of
                // `((0, 0), (2, 2))` into one three-component tuple because the
                // loop could not see the `)` that ended the inner group.
                let inner = if self.peek().tok == Tok::Comma {
                    let mut items = vec![inner];
                    while self.peek().tok == Tok::Comma {
                        self.bump();
                        items.push(self.parse_expr(0, true)?);
                    }
                    if items.len() > crate::types::ty::TUPLE_MAX_ARITY {
                        return Err(CompileError::Parse {
                            msg: format!(
                                "a tuple may have at most {} components (Haskell 2010 \
                                 §6.1.6 requires an arity of at least 15 and rill \
                                 provides no constructor above it); this one has {}",
                                crate::types::ty::TUPLE_MAX_ARITY,
                                items.len()
                            ),
                            span: self.span_from(start),
                        });
                    }
                    // A TUPLE LITERAL IS A CONSTRUCTION, not an application.
                    //
                    // §3.8 says `(a, b)` denotes the same value as `(,) a b`,
                    // and that is a statement about MEANING. Representing it as
                    // an application is a different claim, and a wrong one:
                    // `Apply` is unary, so `(,) a b` is a CHAIN, and a chain's
                    // outer node belongs to the last argument (`apply_to`
                    // documents why — a call's last argument is where an `Ix`
                    // selection is keyed). Measured: `x = (1, 0)` gave the outer
                    // `Apply` the span of `0`, so the type recorded for the whole
                    // tuple overwrote the literal's own — `literal_tys[(8,9)]`
                    // `Integer`, `value_tys[(8,9)]` `Tuple2 Integer Integer`.
                    //
                    // §4.2.1 makes a constructor n-ary: `con atype₁ … atypeₖ`
                    // supplies its arguments BY POSITION. That is what a
                    // construction node states, and the tuple is exactly such a
                    // constructor — one node, one span, fields in source order.
                    Expr::Ctor {
                        ctor: crate::types::ty::tuple_ctor_name(items.len()),
                        fields: items.into_iter().map(|e| (None, e)).collect(),
                        owner: 0,
                        span: self.span_from(start),
                    }
                } else {
                    inner
                };
                self.eat(&Tok::RParen)?;
                if self.peek().tok == Tok::Dot {
                    self.parse_field(inner, start)
                } else if !arg_list
                    && is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0)
                {
                    // `(expr) arg1 arg2` — apply a parenthesized expression.
                    let mut args = Vec::new();
                    while is_juxtaposition_arg_start(self.toks, self.pos, self.group_depth > 0) {
                        args.push(self.parse_atom(true)?);
                    }
                    let span = self.span_from(start);
                    Ok(Expr::apply_to(inner, args, span))
                } else {
                    Ok(inner)
                }
            }
            Tok::LBrace => {
                // A detached `{ … }` is NEVER an expression (Haskell 2010 §3.15).
                // GHC 9.10.3 answers `parse error on input '{'` for `z = { x =
                // 1.0 }`, with or without a signature, and for `z = { }`.
                //
                // A record construction is parsed where the CONSTRUCTOR is (see
                // the `Tok::Ident` arm): `P { x = 1.0 }` is one node naming `P`,
                // so no path needs a brace literal standing alone.
                Err(self
                    .error("a brace literal needs a constructor on its left, e.g. `R { x = 1.0 }`"))
            }
            Tok::LBracket => {
                // `[...]` is not a language form of its own — it is the list
                // CONSTRUCTORS applied. Haskell 2010 §4.1.3:
                //
                //     data [] a = [] | a : [a]
                //
                // so `[e1, e2]` is `e1 : e2 : []`, which this parser already
                // spells `cons e1 (cons e2 [])` for the infix operator. The
                // literal is DESUGARED here into exactly that shape, so the
                // language has one representation of a list value: the
                // constructors. Nothing downstream needs a list-literal node.
                let start = t.span.start;
                // THE SPAN IS COMPUTED AFTER THE CLOSING BRACKET, not after the
                // opening one.
                //
                // `span_from` ends at the LAST CONSUMED TOKEN, so taking it here
                // gave the whole literal the span of `[` alone — `[1.0, 2.0,
                // 3.0]` in `… (listArray ((0, 2)) [1.0, 2.0, 3.0])` measured as
                // `(108, 109)` where the text is 15 characters long. A span is
                // how inference records "what this position's type is", so the
                // aliased span made the list, its cons links and the enclosing
                // application's LINK all share one key: the last write won, and
                // lowering read a type that belonged to another node (measured
                // as `ixmap` binding its index variable to the ELEMENT array,
                // `no instance of Ix for Array Integer Double`).
                if self.peek().tok == Tok::RBracket {
                    self.bump();
                    let span = self.span_from(start);
                    return Ok(Expr::Ref(
                        crate::types::ty::LIST_TY.to_string(),
                        self.module_id,
                        span,
                    ));
                }
                let mut elems = Vec::new();
                let mut comprehension = false;
                loop {
                    // A list element's type comes from the list's element type
                    // (`[ { q: 1.0 } ]` is a list of records), so a nested
                    // record literal needs no constructor of its own.
                    let was = self.brace_value_ok;
                    self.brace_value_ok = true;
                    let elem = self.parse_expr(0, true);
                    self.brace_value_ok = was;
                    let elem = elem?;
                    // `[ e | q1, …, qn ]` — a list comprehension (Haskell 2010
                    // §3.11). It is the Report's translation applied right here,
                    // the same way `if` and list literals are: the language has
                    // no second representation of it.
                    if elems.is_empty() && self.peek().tok == Tok::Pipe {
                        comprehension = true;
                        self.bump();
                        let mut quals: Vec<CompQual> = Vec::new();
                        loop {
                            if self.peek().tok == Tok::KwLet {
                                self.bump();
                                let ds = self.parse_let_guard_decls()?;
                                quals.push(CompQual::Let(ds));
                            } else {
                                let save = self.pos();
                                let mut gen = None;
                                if is_pattern_start(&self.peek().tok) {
                                    if let Ok(pat) = self.parse_pattern() {
                                        if self.peek().tok == Tok::LArrow {
                                            self.bump();
                                            let e = self.parse_expr(0, true)?;
                                            gen = Some(CompQual::Gen(pat, e));
                                        }
                                    }
                                }
                                if let Some(q) = gen {
                                    quals.push(q);
                                } else {
                                    self.seek(save);
                                    let e = self.parse_expr(0, true)?;
                                    quals.push(CompQual::Bool(e));
                                }
                            }
                            if self.peek().tok == Tok::Comma {
                                self.bump();
                                continue;
                            }
                            break;
                        }
                        self.eat(&Tok::RBracket)?;
                        let span = self.span_from(start);
                        return Ok(desugar_list_comprehension(
                            elem,
                            quals,
                            self.module_id,
                            span,
                        ));
                    }
                    elems.push(elem);
                    if self.peek().tok == Tok::Comma {
                        self.bump();
                        if self.peek().tok == Tok::RBracket {
                            break;
                        }
                    } else if self.peek().tok == Tok::RBracket {
                        break;
                    } else {
                        return Err(self.error("expected ',' or ']' in list literal"));
                    }
                }
                self.eat(&Tok::RBracket)?;
                // THE WHOLE LITERAL'S SPAN, taken now that `]` has been consumed
                // (see the comment on the empty-list branch above).
                let span = self.span_from(start);
                // Build right to left: the tail is `Ref("[]")`, and each element
                // wraps it in `cons`. Each link's span covers callee and
                // argument (`apply_chain` documents why).
                let mut acc =
                    Expr::Ref(crate::types::ty::LIST_TY.to_string(), self.module_id, span);
                for elem in elems.into_iter().rev() {
                    // §9.1's list constructor is `:` (§3.7: «The list constructor
                    // is :»). `cons` is not a Haskell 2010 name, so a list
                    // literal must desugar to the operator's own spelling.
                    acc = Expr::apply_chain(":", vec![elem, acc], self.module_id, span);
                }
                Ok(acc)
            }
            other => Err(CompileError::Parse {
                msg: format!("unexpected token {other:?}"),
                span: t.span,
            }),
        }
    }
}

/// One qualifier of a list comprehension (Haskell 2010 §3.11): a generator
/// `pat <- e`, a local declaration `let decls`, or a boolean guard `e`.
enum CompQual {
    Gen(crate::ast::Pattern, Expr),
    Let(Vec<Decl>),
    Bool(Expr),
}

/// The Report §3.11 translation of `[e | q1, …, qn]`:
///
/// ```text
/// [ e | p <- l, Q ]   = let ok p = [ e | Q ]; ok _ = [] in concatMap ok l
/// [ e | let decls, Q ] = let decls in [ e | Q ]
/// [ e | b, Q ]         = if b then [ e | Q ] else []
/// [ e | ]              = [ e ]
/// ```
///
/// `concatMap`, `True` and the list constructors are the Prelude's ordinary
/// names, so nothing below the parser knows a comprehension existed.
fn desugar_list_comprehension(
    elem: Expr,
    quals: Vec<CompQual>,
    owner: crate::types::ty::ModuleId,
    span: Span,
) -> Expr {
    fn build(
        elem: Expr,
        quals: &[CompQual],
        owner: crate::types::ty::ModuleId,
        span: Span,
    ) -> Expr {
        // A unique suffix per generator: two generators in one comprehension
        // must not share the `ok` helper name.
        build_at(elem, quals, owner, span, &mut 0u32)
    }

    fn build_at(
        elem: Expr,
        quals: &[CompQual],
        owner: crate::types::ty::ModuleId,
        span: Span,
        unique: &mut u32,
    ) -> Expr {
        let Some((first, rest)) = quals.split_first() else {
            let mut acc = Expr::Ref(crate::types::ty::LIST_TY.to_string(), owner, span);
            acc = Expr::apply_chain(":", vec![elem, acc], owner, span);
            return acc;
        };
        match first {
            CompQual::Bool(b) => {
                let then_e = build_at(elem, rest, owner, span, unique);
                let else_e = Expr::Ref(crate::types::ty::LIST_TY.to_string(), owner, span);
                Expr::Match {
                    scrutinee: Box::new(b.clone()),
                    arms: vec![
                        crate::ast::MatchArm {
                            pattern: crate::ast::Pattern::Ctor("True".to_string(), 0, Vec::new()),
                            guards: vec![(Vec::new(), then_e)],
                            span,
                        },
                        crate::ast::MatchArm {
                            pattern: crate::ast::Pattern::Ctor("False".to_string(), 0, Vec::new()),
                            guards: vec![(Vec::new(), else_e)],
                            span,
                        },
                    ],
                    span,
                }
            }
            CompQual::Let(ds) => {
                let body = build_at(elem, rest, owner, span, unique);
                Expr::Let {
                    decls: ds.clone(),
                    body: Box::new(body),
                    span,
                }
            }
            CompQual::Gen(pat, list) => {
                let body = build_at(elem, rest, owner, span, unique);
                // `let ok p = body; ok _ = [] in concatMap ok list`
                let n = *unique;
                *unique += 1;
                let ok = format!("$ok{}_{}", span.start, n);
                let ok_decl = Decl::Equations {
                    module: owner,
                    name: ok.to_string(),
                    equations: vec![
                        crate::ast::Equation {
                            patterns: vec![pat.clone()],
                            guards: vec![(Vec::new(), body)],
                            where_decls: Vec::new(),
                            span,
                        },
                        crate::ast::Equation {
                            patterns: vec![crate::ast::Pattern::Wild],
                            guards: vec![(
                                Vec::new(),
                                Expr::Ref(crate::types::ty::LIST_TY.to_string(), owner, span),
                            )],
                            where_decls: Vec::new(),
                            span,
                        },
                    ],
                    sig: None,
                    span,
                };
                let call = Expr::apply_chain(
                    "concatMap",
                    vec![Expr::Ref(ok.to_string(), owner, span), list.clone()],
                    owner,
                    span,
                );
                Expr::Let {
                    decls: vec![ok_decl],
                    body: Box::new(call),
                    span,
                }
            }
        }
    }
    build(elem, &quals, owner, span)
}

/// Resolve the legacy lowercase boolean spelling to the Prelude constructor it
/// names.
///
/// Haskell 2010 §4.1.1 declares the type as `data Bool = False | True`, so the
/// canonical source spelling is the constructor. `true`/`false` are kept as
/// ALIASES of those constructors — the same values, not a second boolean type —
/// so a program written with the lowercase spelling needs no respelling. `True`
/// and `False` name themselves and pass through unchanged.
fn ctor_alias(name: &str) -> &str {
    match name {
        "true" => "True",
        "false" => "False",
        other => other,
    }
}

/// Parse a complete program (list of mutually-recursive top-level definitions).
pub fn parse(tokens: &[Token], src: &[u8]) -> Result<Module, CompileError> {
    parse_with_module(tokens, src, crate::types::ty::ModuleId::default())
}

/// Parse `src` as the module `module`.
///
/// A source file IS one module (Haskell 2010 §5.1), so the caller that registers
/// it supplies the id every declaration in the file carries. `parse` uses the
/// default (0) for callers that only want the shape.
pub fn parse_with_module(
    tokens: &[Token],
    src: &[u8],
    module: crate::types::ty::ModuleId,
) -> Result<Module, CompileError> {
    // THE LAYOUT PASS IS PART OF PARSING (Haskell 2010 §10.3), so it runs HERE
    // and every caller gets it — the compile pipeline, the compiler's own
    // embedded modules, and `render`'s round trip alike. A caller that ran it
    // itself would be a second, divergent entry point; MEASURED: `render`'s
    // round trip parsed RAW tokens and failed with `expected definition name,
    // found Eq`, because the braces it expected had never been inserted.
    let src_text = String::from_utf8_lossy(src);
    let laid = crate::layout::apply_layout(&src_text, tokens.to_vec());
    let mut parser = Parser::new(&laid, src);
    parser.module_id = module;
    let mut program = parser.parse_module()?;
    desugar_program(&mut program);
    // A COMPILATION UNIT IS ONE MODULE: the caller issued `module` for this
    // text, so every reference in it is that module's. Recorded once, here,
    // where the parser is the only thing that knows the text as a whole.
    program.adopt(module);
    Ok(program)
}
pub(crate) fn desugar_program(p: &mut Module) {
    curry_program(p);
}
pub(crate) fn curry_program(p: &mut Module) {
    curry_decls_in(&mut p.decls);
}

/// Walk every expression contained in the decls (`where`/`let` blocks,
/// instance/default method bodies) for application currying.
fn curry_decls_in(decls: &mut Vec<Decl>) {
    for d in decls {
        match d {
            Decl::Eval {
                body, where_decls, ..
            } => {
                curry_decls_in(where_decls);
                curry_expr(body);
            }
            Decl::Class { defaults, .. } => {
                for (_, body) in defaults {
                    curry_expr(body);
                }
            }
            Decl::Instance { method_bodies, .. } => {
                for (_, body) in method_bodies {
                    curry_expr(body);
                }
            }
            _ => {}
        }
    }
}

/// Post-order walk: curry every `Expr::Apply` with more than one argument into
/// a right-nested chain of single-argument `Expr::ApplyExpr` nodes.
///
/// `f a b c` ⇒ `ApplyExpr(ApplyExpr(ApplyExpr(Ref f, [a]), [b]), [c])`. A
/// single-argument `Apply` is already unary and is left in place. `ApplyExpr`
/// nodes are walked but not rewritten (the plan's application currying covers
/// name-based applications; expression callees already parse left-associatively
/// as juxtaposition).
///
/// The walk that USED to bind a reserved kernel spelling to an `Expr::Kernel`
/// node is gone with the node. A spelling is now an ordinary `Ref` that
/// resolution answers from the compiler module that declares it (see
/// `ir::is_reserved_primitive`), so there is nothing here to recognise and no
/// second binding of the operation for a later pass to keep in step.
fn curry_expr(e: &mut Expr) {
    match e {
        Expr::Apply { span, .. } => {
            let span = *span;
            // Not a kernel spelling: recurse into the callee and the argument.
            if let Expr::Apply { callee, arg, .. } = e {
                curry_expr(callee);
                curry_expr(arg);
            }
        }
        Expr::Neg(inner, _) => curry_expr(inner),
        Expr::Annot { expr, .. } => curry_expr(expr),
        Expr::Let { decls, body, .. } => {
            curry_decls_in(decls);
            curry_expr(body);
        }
        Expr::Ctor { fields, .. } => {
            for (_, f) in fields.iter_mut() {
                curry_expr(f);
            }
        }
        Expr::ActorParam {
            default: Some(d), ..
        } => curry_expr(d),
        Expr::FieldProject { record, .. } => curry_expr(record),
        Expr::FieldUpdate { record, value, .. } => {
            curry_expr(record);
            curry_expr(value);
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            curry_expr(scrutinee);
            for arm in arms {
                curry_guards(&mut arm.guards);
            }
        }
        Expr::Lambda { body, .. } => curry_expr(body),
        _ => {}
    }
}

fn curry_guards(guards: &mut Vec<(Vec<crate::ast::Guard>, Expr)>) {
    for (gs, b) in guards.iter_mut() {
        for g in gs.iter_mut() {
            match g {
                crate::ast::Guard::Bool(e) => curry_expr(e),
                crate::ast::Guard::Pat(_, e) => curry_expr(e),
                crate::ast::Guard::Let(ds) => curry_decls_in(ds),
            }
        }
        curry_expr(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The callee's name, for a test that asserts a NAMED application.
    fn callee_name_or_panic(callee: &Expr) -> &str {
        match callee {
            Expr::Ref(name, _, _) => name.as_str(),
            other => panic!("expected a named callee, got {other:?}"),
        }
    }

    use crate::lexer::tokenize;
    use num_rational::BigRational;

    fn prog(src: &str) -> Module {
        parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap()
    }
    fn body(src: &str) -> Expr {
        let p = prog(src);
        let main = p.decl_named("main").expect("no main decl");
        main.body().clone()
    }

    /// Descend a curried application chain (`((f a) b) c`) back to its named
    /// callee and the original argument list. Returns `None` for anything that
    /// does not bottom out in a named callee.
    ///
    /// There is ONE application node, so the chain is uniform: a `Ref` callee
    /// names the head, and anything else is walked further down.
    fn curry_head(e: &Expr) -> Option<(&str, Vec<&Expr>)> {
        match e {
            Expr::Apply { callee, arg, .. } => match callee.as_ref() {
                Expr::Ref(name, _, _) => Some((name.as_str(), vec![arg.as_ref()])),
                _ => {
                    let (name, mut collected) = curry_head(callee)?;
                    collected.push(arg.as_ref());
                    Some((name, collected))
                }
            },
            _ => None,
        }
    }

    /// Whether `e` is the fractional literal the source text `text` spells.
    /// A fractional literal carries its EXACT value, so tests compare the
    /// source spelling the parser kept rather than an `f64`.
    fn is_fl(e: &Expr, text: &str) -> bool {
        matches!(e, Expr::NumericLit(crate::ast::NumericLit::Fractional(_, t), _) if t == text)
    }

    #[test]
    fn a_fractional_literal_keeps_both_its_exact_value_and_its_text() {
        match body("main = 0.1") {
            Expr::NumericLit(crate::ast::NumericLit::Fractional(v, text), _) => {
                assert_eq!(*v, BigRational::new(1.into(), 10.into()));
                assert_eq!(text, "0.1");
            }
            other => panic!("expected a fractional literal, got {other:?}"),
        }
    }

    #[test]
    fn a_negative_fractional_literal_keeps_the_operand_positive() {
        // `-0.5` is `negate 0.5`: the sign is the `Neg` node, so the literal
        // payload stays the exact POSITIVE `1/2`. Negating in the payload
        // would make `-0.0` indistinguishable from `0.0`.
        match body("main = -0.5") {
            Expr::Neg(inner, _) => match inner.as_ref() {
                Expr::NumericLit(crate::ast::NumericLit::Fractional(v, text), _) => {
                    assert_eq!(**v, BigRational::new(1.into(), 2.into()));
                    assert_eq!(text, "0.5");
                }
                other => panic!("expected a fractional literal under the minus, got {other:?}"),
            },
            other => panic!("expected a negation, got {other:?}"),
        }
    }

    #[test]
    fn pragma_complete_parses() {
        let src = "{-# MODE complete #-}\nmain = 1.0";
        let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        assert_eq!(p.mode, crate::mode::Mode::Complete);
        assert!(p.mode_explicit);
    }

    #[test]
    fn pragma_haskell2010_is_default() {
        // rill IS Haskell 2010, so the DEFAULT is the unrestricted mode and
        // `realtime` is the opt-in restriction. This test used to assert the
        // opposite; the assertion was measuring a default that contradicted the
        // language rill implements.
        let src = "main = 1.0";
        let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        assert_eq!(p.mode, crate::mode::Mode::Complete);
        assert!(!p.mode_explicit);
    }

    #[test]
    fn pragma_realtime_turns_the_restriction_on() {
        let src = "{-# MODE realtime #-}\nmain = 1.0";
        let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        assert_eq!(p.mode, crate::mode::Mode::Realtime);
        assert!(p.mode_explicit);
    }

    #[test]
    fn the_old_strict_spelling_is_gone() {
        // `strict` and `realtime` were two names for one mode; keeping both
        // would leave the ambiguity the rename removes. A source still writing
        // it must be told the current name, not silently accepted.
        let src = "{-# MODE strict #-}\nmain = 1.0";
        let err = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("unknown MODE value"), "{msg}");
        assert!(
            msg.contains("realtime"),
            "the error must name the replacement: {msg}"
        );
    }

    #[test]
    fn pragma_overrides_previous() {
        let src = "{-# MODE complete #-}\n{-# MODE realtime #-}\nmain = 1.0";
        let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        assert_eq!(p.mode, crate::mode::Mode::Realtime);
    }

    #[test]
    fn bad_pragma_errors() {
        let src = "{-# MODE nope #-}\nmain = 1.0";
        assert!(parse(&tokenize(src).unwrap(), src.as_bytes()).is_err());
    }

    #[test]
    fn bad_pragma_unknown_name_errors() {
        let src = "{-# FOO bar #-}\nmain = 1.0";
        assert!(parse(&tokenize(src).unwrap(), src.as_bytes()).is_err());
    }

    #[test]
    fn parses_main_without_params() {
        let p = prog("main = 1.0 * 0.5");
        let main = p.decl_named("main").unwrap();
        assert_eq!(main.arity(), 0);
        assert!(!matches!(main.body(), Expr::Lambda { .. }));
    }

    #[test]
    fn parses_main_with_params() {
        let p = prog("main f x = 1.0 * 0.5");
        let main = p.decl_named("main").unwrap();
        // Haskell 2010 §4.4.3.1: `main f x = body` IS `main = \f -> \x -> body`.
        assert_eq!(main.arity(), 2);
        match main.body() {
            Expr::Lambda { param, body, .. } => {
                assert_eq!(param.name, "f");
                match body.as_ref() {
                    Expr::Lambda { param, body, .. } => {
                        assert_eq!(param.name, "x");
                        // `1.0 * 0.5` is the method application `(*) 1.0 0.5`.
                        assert!(
                            matches!(curry_head(body.as_ref()), Some(("*", args)) if args.len() == 2)
                        );
                    }
                    other => panic!("expected nested lambda, got {other:?}"),
                }
            }
            other => panic!("expected curried lambdas, got {other:?}"),
        }
    }

    #[test]
    fn parses_main_with_where_block() {
        let p =
            prog("main = osc where { osc freq = sin freq * 0.5; lpf cut = lowpass 1.0 cut 0.7; }");
        let main = p.decl_named("main").unwrap();
        assert_eq!(main.where_decls().len(), 2);
        // `osc freq = …` binds `freq` in the BODY's leading λ (Haskell 2010
        // §4.4.3.1) — there is no separate parameter list on the decl.
        match &main.where_decls()[0] {
            Decl::Eval { name, body, .. } => {
                assert_eq!(name, "osc");
                assert!(
                    matches!(body, Expr::Lambda { param, .. }
                        if param.name == "freq"),
                    "`osc freq = …` must be `osc = \\freq -> …`, got {body:?}"
                );
                assert_eq!(main.where_decls()[0].arity(), 1);
            }
            _ => panic!("expected Eval"),
        }
        match &main.where_decls()[1] {
            Decl::Eval { name, body, .. } => {
                assert_eq!(name, "lpf");
                assert!(
                    matches!(body, Expr::Lambda { param, .. }
                        if param.name == "cut"),
                    "`lpf cut = …` must be `lpf = \\cut -> …`, got {body:?}"
                );
                assert_eq!(main.where_decls()[1].arity(), 1);
            }
            _ => panic!("expected Eval"),
        }
    }

    #[test]
    fn parses_where_local_binding() {
        let p = prog("main = osc where { freq = 440; }");
        let main = p.decl_named("main").unwrap();
        assert_eq!(main.where_decls().len(), 1);
        matches!(&main.where_decls()[0], Decl::Eval { name, .. } if name == "freq");
    }

    #[test]
    fn comma_is_not_an_operator() {
        // A comma outside tuple syntax is a PARSE ERROR — it is not an operator
        // in Haskell 2010. Measured on GHC 9.10.3: `x = 1, 2` reports
        // `parse error on input ','`. rill used to carry `,` in its operator
        // table, which is what collapsed `((0, 0), (2, 2))` into one
        // three-component tuple: the operator loop cannot see the `)` that
        // closed the inner group.
        let src = "main = 1.0, 2.0";
        let toks = crate::lexer::tokenize(src).expect("the source lexes");
        assert!(
            crate::parser::parse(&toks, src.as_bytes()).is_err(),
            "a bare comma outside tuple syntax must not parse"
        );
    }

    #[test]
    fn colon_is_right_associative_cons() {
        // `1.0 : 2.0 : list` ≡ `1.0 : (2.0 : list)` — the operator nests to the right.
        // The name-based application curries to a chain, but `curry_head`
        // recovers the original argument list `(:) 1.0 ((:) 2.0 list)`.
        match curry_head(&body("main = 1.0 : 2.0 : list")) {
            Some((":", args)) => {
                assert_eq!(args.len(), 2);
                assert!(is_fl(args[0], "1.0"));
                match curry_head(args[1]) {
                    Some((":", args)) => {
                        assert_eq!(args.len(), 2);
                        assert!(is_fl(args[0], "2.0"));
                        assert!(matches!(args[1], Expr::Ref(r, _, _) if r == "list"));
                    }
                    other => panic!("expected nested `:`, got {other:?}"),
                }
            }
            other => panic!("expected `:`, got {other:?}"),
        }
    }

    #[test]
    fn application_uses_juxtaposition() {
        let p = prog("main = gain 1.0 2");
        let main = p.decl_named("main").unwrap();
        match curry_head(main.body()) {
            Some(("gain", args)) => {
                assert_eq!(args.len(), 2);
            }
            other => panic!("expected Apply, got {other:?}"),
        }
    }

    #[test]
    fn backtick_is_application_with_the_function_in_the_middle() {
        // `` 1.0 `add` 2.0 `` ≡ `add 1.0 2.0`.
        match curry_head(&body("main = 1.0 `add` 2.0")) {
            Some(("add", args)) => {
                assert_eq!(args.len(), 2);
                assert!(is_fl(args[0], "1.0"));
                assert!(is_fl(args[1], "2.0"));
            }
            other => panic!("expected `add` application, got {other:?}"),
        }
    }

    #[test]
    fn backtick_binds_tighter_than_arithmetic() {
        // Default fixity `infixl 9` is tighter than `*` (7):
        // `2.0 * 1.0 `add` 2.0` ≡ `2.0 * (add 1.0 2.0)`.
        match curry_head(&body("main = 2.0 * 1.0 `add` 2.0")) {
            Some(("*", args)) => {
                assert_eq!(args.len(), 2);
                match curry_head(args[1]) {
                    Some(("add", inner)) => assert_eq!(inner.len(), 2),
                    other => panic!("expected a nested `add` application, got {other:?}"),
                }
            }
            other => panic!("expected a multiplication at the root, got {other:?}"),
        }
    }

    #[test]
    fn backtick_and_index_share_level_nine() {
        // §4.4.2: backtick operators and `!!` are BOTH `infixl 9`. rill's
        // infix `!` is the `!!` analog, so `a `f` b ! i` has one level and
        // left-associates: `(a `f` b) ! i`.
        match curry_head(&body("main = xs `f` ys ! 0")) {
            Some(("!", args)) => {
                assert_eq!(args.len(), 2);
                match curry_head(args[0]) {
                    Some(("f", inner)) => assert_eq!(inner.len(), 2),
                    other => {
                        panic!("expected the backtick application as the index base, got {other:?}")
                    }
                }
            }
            other => panic!("expected indexing at the root, got {other:?}"),
        }
    }

    #[test]
    fn backtick_desugars_to_plain_application() {
        // The desugaring produces the same tree as `add 1.0 2.0` — compare the
        // rendered source, which is span-independent.
        let backtick = crate::render::render(&prog("main = 1.0 `add` 2.0")).unwrap();
        let applied = crate::render::render(&prog("main = add 1.0 2.0")).unwrap();
        assert_eq!(backtick, applied);
        assert!(backtick.contains("add"), "rendered: {backtick}");
    }

    #[test]
    fn backtick_without_closing_backtick_is_an_error() {
        let src = "main = 1.0 `add 2.0";
        let err = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap_err();
        assert!(matches!(err, CompileError::Parse { .. }), "got {err}");
    }

    #[test]
    fn plusplus_is_right_associative_list_append() {
        // `a ++ b ++ c` ≡ `a ++ (b ++ c)` — `infixr 5`.
        match curry_head(&body("main = xs ++ ys ++ zs")) {
            Some(("++", args)) => {
                assert_eq!(args.len(), 2);
                assert!(matches!(args[0], Expr::Ref(r, _, _) if r == "xs"));
                match curry_head(args[1]) {
                    Some(("++", inner)) => {
                        assert_eq!(inner.len(), 2);
                        assert!(matches!(inner[0], Expr::Ref(r, _, _) if r == "ys"));
                        assert!(matches!(inner[1], Expr::Ref(r, _, _) if r == "zs"));
                    }
                    other => panic!("expected the right-nested append, got {other:?}"),
                }
            }
            other => panic!("expected `++`, got {other:?}"),
        }
    }

    #[test]
    fn plusplus_binds_looser_than_cons_on_the_right() {
        // `x : xs ++ ys` ≡ `x : (xs ++ ys)` — cons (right-assoc, tighter here)
        // keeps the whole append as its tail.
        match curry_head(&body("main = x : xs ++ ys")) {
            Some((":", args)) => {
                assert_eq!(args.len(), 2);
                assert!(matches!(args[0], Expr::Ref(r, _, _) if r == "x"));
                match curry_head(args[1]) {
                    Some(("++", inner)) => assert_eq!(inner.len(), 2),
                    other => panic!("expected `++` in the cons tail, got {other:?}"),
                }
            }
            other => panic!("expected `:`, got {other:?}"),
        }
    }

    #[test]
    fn plusplus_and_cons_share_level_five() {
        // Haskell 2010 §4.4.2: `:` and `++` are BOTH `infixr 5`, so they nest
        // to the right in either order:
        //   `xs ++ ys : zs` ≡ `xs ++ (ys : zs)`
        //   `x : xs ++ ys`  ≡ `x : (xs ++ ys)`
        match curry_head(&body("main = xs ++ ys : zs")) {
            Some(("++", args)) => {
                assert_eq!(args.len(), 2);
                assert!(matches!(args[0], Expr::Ref(r, _, _) if r == "xs"));
                match curry_head(args[1]) {
                    Some((":", inner)) => {
                        assert_eq!(inner.len(), 2);
                        assert!(matches!(inner[0], Expr::Ref(r, _, _) if r == "ys"));
                        assert!(matches!(inner[1], Expr::Ref(r, _, _) if r == "zs"));
                    }
                    other => panic!("expected `:` as the append tail, got {other:?}"),
                }
            }
            other => panic!("expected `++` at the root, got {other:?}"),
        }
    }

    #[test]
    fn comparison_is_non_associative() {
        // Haskell 2010 `infix 4`: `a == b == c` is a precedence error, not a
        // left fold. Mixing comparison operators at the same level is the same
        // error; parenthesizing restores it.
        for src in [
            "main = 1.0 == 2.0 == 3.0",
            "main = 1.0 < 2.0 <= 3.0",
            "main = a != b == c",
        ] {
            let err = parse(&tokenize(src).unwrap(), src.as_bytes())
                .err()
                .unwrap_or_else(|| panic!("`{src}` must be a parse error"));
            assert!(
                matches!(err, CompileError::Parse { .. }),
                "`{src}`: expected a parse error, got {err}"
            );
        }
        // Parenthesized chains are fine.
        assert!(parse(
            &tokenize("main = (1.0 == 2.0) == 3.0").unwrap(),
            b"main = (1.0 == 2.0) == 3.0"
        )
        .is_ok());
    }

    #[test]
    fn logic_operators_are_right_associative_and_ordered() {
        // `infixr 3 &&` binds tighter than `infixr 2 ||`:
        // `a || b && c` ≡ `a || (b && c)`; `a && b && c` ≡ `a && (b && c)`.
        // Both are ordinary named applications (the Prelude functions), so the
        // shape is the curried `ApplyExpr` chain every operator desugars to.
        match curry_head(&body("main = a || b && c")) {
            Some(("||", args)) => assert!(
                matches!(curry_head(&args[1]), Some(("&&", inner)) if inner.len() == 2),
                "`&&` must nest under `||`"
            ),
            other => panic!("expected `||` at the root, got {other:?}"),
        }
        match curry_head(&body("main = a && b && c")) {
            Some(("&&", args)) => assert!(
                matches!(curry_head(&args[1]), Some(("&&", inner)) if inner.len() == 2),
                "`&&` must be right-associative"
            ),
            other => panic!("expected `&&` at the root, got {other:?}"),
        }
    }

    #[test]
    fn arithmetic_levels_are_six_and_seven() {
        // `infixl 7 *` binds tighter than `infixl 6 +`; both are left
        // associative: `a - b - c` ≡ `(a - b) - c`.
        match curry_head(&body("main = a + b * c")) {
            Some(("+", args)) => assert!(
                matches!(curry_head(args[1]), Some(("*", inner)) if inner.len() == 2),
                "`*` must nest under `+`"
            ),
            other => panic!("expected `+` at the root, got {other:?}"),
        }
        match curry_head(&body("main = a * b + c")) {
            Some(("+", args)) => assert!(
                matches!(curry_head(args[0]), Some(("*", inner)) if inner.len() == 2),
                "`*` must nest under `+`"
            ),
            other => panic!("expected `+` at the root, got {other:?}"),
        }
        match curry_head(&body("main = a - b - c")) {
            Some(("-", args)) => assert!(
                matches!(curry_head(args[0]), Some(("-", inner)) if inner.len() == 2),
                "left-associative `-` must nest on the left"
            ),
            other => panic!("expected `-` at the root, got {other:?}"),
        }
    }

    #[test]
    fn plusplus_binds_tighter_than_comparison() {
        // `xs ++ ys == zs` ≡ `(xs ++ ys) == zs`: the comparison is the root.
        match curry_head(&body("main = xs ++ ys == zs")) {
            Some(("==", args)) => match curry_head(args[0]) {
                Some(("++", inner)) => assert_eq!(inner.len(), 2),
                other => {
                    panic!("expected `++` as the comparison's left side, got {other:?}")
                }
            },
            other => panic!("expected a comparison at the root, got {other:?}"),
        }
    }

    #[test]
    fn grouping_paren_comma_is_tuple() {
        // `(1.0, 2.0)` is tuple SYNTAX (Haskell 2010 §3.8), and §3.8 makes it
        // `(,) 1.0 2.0` — an APPLICATION of the arity's constructor, exactly as
        // GHC desugars it. There is no separate tuple node: the constructor
        // name is the arity's, and the components are its arguments in source
        // order.
        let items = tuple_args(&body("main = (1.0, 2.0)"), 2);
        assert!(is_fl(&items[0], "1.0"));
        assert!(is_fl(&items[1], "2.0"));
    }

    #[test]
    fn a_nested_tuple_is_not_flattened() {
        // The bug this pins: `((0, 0), (2, 2))` collapsed into THREE components
        // because the comma chain lived in the operator loop and could not see
        // the `)` that ended the inner group. Each arity is its own type
        // constructor (§6.1.6), so the outer tuple has exactly two — and each
        // component is itself a two-argument application of `(,)`.
        let items = tuple_args(&body("main = ((0, 0), (2, 2))"), 2);
        assert_eq!(items.len(), 2, "the outer tuple has two components");
        for it in &items {
            tuple_args(it, 2);
        }
    }

    #[test]
    fn tuple_arity_names_its_own_constructor() {
        // `(a, b, c)` is `(,,) a b c` — NOT a nested pair (`(,) ((,) a b) c`).
        // Each arity is a separate type constructor in Haskell 2010 §6.1.6, and
        // its constructor is the corresponding comma spelling (§3.8). The NAME
        // is what makes the two indistinguishable-by-shape programs different.
        let e = body("main = (1.0, 2.0, 3.0)");
        assert_eq!(
            tuple_ctor_of(&e),
            Some("(,,)".to_string()),
            "arity 3 names `(,,)`"
        );
        assert_eq!(tuple_args(&e, 3).len(), 3);
    }

    /// The constructor name a tuple literal spells, or `None` when the
    /// expression is not one.
    ///
    /// A tuple literal is a CONSTRUCTION (§4.2.1: an n-ary constructor takes its
    /// arguments by position), not an application chain — the chain's outer node
    /// would belong to the last component's span.
    fn tuple_ctor_of(e: &Expr) -> Option<String> {
        match e {
            Expr::Ctor { ctor, .. } if ctor.starts_with('(') && ctor.ends_with(')') => {
                Some(ctor.clone())
            }
            _ => None,
        }
    }

    /// The components of a tuple construction of the given arity, asserting the
    /// constructor spelling and the field count.
    fn tuple_args(e: &Expr, arity: usize) -> Vec<Expr> {
        let Expr::Ctor { ctor, fields, .. } = e else {
            panic!("expected a tuple construction, got {e:?}");
        };
        assert_eq!(
            ctor,
            &crate::types::ty::tuple_ctor_name(arity),
            "constructor spelling"
        );
        assert_eq!(fields.len(), arity, "component count");
        fields
            .iter()
            .map(|(n, f)| {
                assert!(n.is_none(), "a tuple literal's fields are positional");
                f.clone()
            })
            .collect()
    }

    #[test]
    fn application_arg_may_be_a_composed_expression() {
        let p = prog("main = let g = 1.0 : list in f g 2");
        match p.decl_named("main").unwrap().body() {
            Expr::Let { body, .. } => match curry_head(body) {
                Some(("f", args)) => {
                    assert_eq!(args.len(), 2);
                    assert!(matches!(args[0], Expr::Ref(g, _, _) if g == "g"));
                    assert!(
                        matches!(&args[1], Expr::NumericLit(crate::ast::NumericLit::Integer(v), _) if *v == crate::ast::IntLit::Small(2))
                    );
                }
                other => panic!("expected Apply, got {other:?}"),
            },
            other => panic!("expected Let, got {other:?}"),
        }
    }

    #[test]
    fn juxtaposition_parse() {
        let p = prog("main regs = ay38910 1750000.0 regs : list");
        // `main regs = …` IS `main = \regs -> …` (Haskell 2010 §4.4.3.1).
        let Expr::Lambda { body, .. } = p.decl_named("main").unwrap().body() else {
            panic!(
                "expected `main = \\regs -> …`, got {:?}",
                p.decl_named("main").unwrap().body()
            );
        };
        match curry_head(body) {
            Some((":", args)) => {
                assert_eq!(args.len(), 2);
                match curry_head(args[0]) {
                    Some(("ay38910", args)) => {
                        assert_eq!(args.len(), 2);
                        assert!(is_fl(args[0], "1750000.0"));
                        assert!(matches!(args[1], Expr::Ref(r, _, _) if r == "regs"));
                    }
                    other => panic!("expected ay38910 apply, got {other:?}"),
                }
                assert!(matches!(args[1], Expr::Ref(r, _, _) if r == "list"));
            }
            other => panic!("expected `:`, got {other:?}"),
        }
    }

    #[test]
    fn parses_string_arg() {
        let p = parse(
            &tokenize(r#"main = f "x""#).unwrap(),
            r#"main = f "x""#.as_bytes(),
        )
        .unwrap();
        match p.decl_named("main").unwrap().body() {
            Expr::Apply { callee, .. } => {
                let name = callee_name_or_panic(callee.as_ref());
                assert_eq!(name, "f");
            }
            other => panic!("expected Apply, got {other:?}"),
        }
    }

    #[test]
    fn parses_program_without_main() {
        // `main` is not required by the parser anymore: the entry name is a
        // compile-time pipeline parameter (compile selects `main`; eval selects
        // its synthesized marker). A decl list without `main` is a valid program.
        let p = prog("double x = x * 2.0");
        assert_eq!(p.decls.len(), 1);
        assert_eq!(p.decls[0].name(), "double");
    }

    #[test]
    fn an_empty_module_is_legal_but_a_stray_expression_is_not() {
        // Haskell 2010 §5.1: a module's declaration list may be EMPTY —
        // `body → { impdecls }` and `decls → { }` both admit zero entries, so
        // `module M where` with nothing after it is a module. This used to be
        // rejected, which is why the Prelude's text carried a dummy
        // `__prelude_end = ()` "syntax terminator": the rule created work for
        // every module that genuinely has no top-level bindings.
        assert!(parse(&tokenize("").unwrap(), "".as_bytes()).is_ok());
        assert!(parse(
            &tokenize("module M where").unwrap(),
            "module M where".as_bytes()
        )
        .is_ok());
        // An expression is not a declaration: `_ * 0.5` has no `=`, so it is a
        // parse error whatever the module holds.
        assert!(parse(&tokenize("_ * 0.5").unwrap(), "_ * 0.5".as_bytes()).is_err());
    }

    #[test]
    fn parses_top_level_multi_def() {
        let p = prog("sq x = x * x; main = sq 1.0");
        assert_eq!(p.decls.len(), 2);
        assert_eq!(p.decls[0].name(), "sq");
        assert_eq!(p.decls[1].name(), "main");
    }

    #[test]
    fn parses_top_level_multi_def_no_semicolon() {
        let p = prog("gain = 1.0 * 0.5; main = gain");
        assert_eq!(p.decls.len(), 2);
    }

    #[test]
    fn parses_let_expression() {
        let p = prog("main = let gain = 1.0 * 0.5 in gain");
        let main = p.decl_named("main").unwrap();
        match main.body() {
            Expr::Let { decls, body, .. } => {
                assert_eq!(decls.len(), 1);
                assert_eq!(decls[0].name(), "gain");
                match body.as_ref() {
                    Expr::Ref(name, _, _) => assert_eq!(name, "gain"),
                    _ => panic!("expected Ref"),
                }
            }
            other => panic!("expected Let, got {other:?}"),
        }
    }

    #[test]
    fn parses_let_with_braces() {
        let p = prog("main = let { g = 1.0 * 0.5; } in g");
        let main = p.decl_named("main").unwrap();
        assert!(matches!(main.body(), Expr::Let { .. }));
    }

    #[test]
    fn parses_do_block_with_layout() {
        // Offside rule: a `do` block without braces — statements delimited by
        // the layout context's indentation column.
        let b = body("main = do\n    write (Just 1.0) stdout\n    return ()\n");
        match &b {
            Expr::Do { stmts, .. } => assert_eq!(stmts.len(), 1, "one statement: {b:?}"),
            other => panic!("expected `do` to stay a first-class block, got {other:?}"),
        }
    }

    #[test]
    fn parses_do_block_layout_bind_statement() {
        // `x <- e` in layout form (no `;`): the block's first statement binds.
        let b = body("main = do\n    x <- fromList list\n    toList x\n");
        match &b {
            Expr::Do { stmts, .. } => match stmts.as_slice() {
                [crate::ast::DoStmt::Bind(crate::ast::Pattern::Var(name), _)] => {
                    assert_eq!(name, "x")
                }
                other => panic!("expected one `x <- e` binding, got {other:?}"),
            },
            other => panic!("expected a `do` block, got {other:?}"),
        }
    }

    #[test]
    fn parses_case_with_layout() {
        // Offside rule: a `case` alternatives block without braces.
        let b = body("main = case n of\n    Just v -> v\n    Nothing -> 0.0\n");
        match b {
            Expr::Match { arms, .. } => assert_eq!(arms.len(), 2),
            other => panic!("expected Match, got {other:?}"),
        }
    }

    #[test]
    fn parses_case_layout_then_top_level_def() {
        // The layout block must close when the next line is indented LESS than
        // the alternatives, so the following top-level definition is separate.
        let p = prog("main = case n of\n    Just v -> v\n    Nothing -> 0.0\nother = 1.0\n");
        assert_eq!(p.decls.len(), 2);
        assert_eq!(p.decls[1].name(), "other");
    }

    #[test]
    fn parses_do_layout_then_top_level_def() {
        let p = prog("main = do\n    write (Just 1.0) stdout\n    return ()\nother = 1.0\n");
        assert_eq!(p.decls.len(), 2);
        assert_eq!(p.decls[1].name(), "other");
    }

    #[test]
    fn parses_where_block_layout_no_semicolons() {
        // Offside decls in a `where` clause, separated only by the layout
        // context's column (no `;`).
        let src = "main = myFilter where\n    myFilter = sin 440.0\n    gain = 1.0 * 0.5\n";
        let p = prog(src);
        let main = p.decl_named("main").unwrap();
        let where_decls = main.where_decls();
        assert_eq!(where_decls.len(), 2);
        assert_eq!(where_decls[0].name(), "myFilter");
        assert_eq!(where_decls[1].name(), "gain");
        assert!(matches!(main.body(), Expr::Ref(name, _, _) if name == "myFilter"));
    }

    #[test]
    fn parses_do_inside_layout_where() {
        // Nested layout contexts: a `do` block indented inside a `where` decl.
        let src =
            "main = run where\n    run = do\n        write (Just 1.0) stdout\n        return ()\n";
        let p = prog(src);
        let main = p.decl_named("main").unwrap();
        let where_decls = main.where_decls();
        assert_eq!(where_decls.len(), 1);
        assert_eq!(where_decls[0].name(), "run");
        let body = match &where_decls[0] {
            Decl::Eval { body, .. } => body,
            other => panic!("expected an eval decl, got {other:?}"),
        };
        assert!(
            matches!(body, Expr::Do { .. }),
            "expected the do body to stay a first-class block, got {body:?}"
        );
    }

    #[test]
    fn parses_do_block_layout_case_body() {
        // Layout `case` whose arms' bodies are layout `do` blocks.
        let src = "main = case x of\n    Just v -> do\n        write (Just v) stdout\n        return ()\n    Nothing -> do\n        return ()\n";
        let b = body(src);
        let Expr::Match { arms, .. } = b else {
            panic!("expected Match, got {b:?}");
        };
        assert_eq!(arms.len(), 2);
        // Both arm bodies are `do` blocks, kept first-class.
        assert!(
            matches!(&arms[0].guards[0].1, Expr::Do { .. }),
            "expected a `do` block, got {:?}",
            arms[0].guards[0].1
        );
        assert!(
            matches!(&arms[1].guards[0].1, Expr::Do { .. }),
            "expected a `do` block, got {:?}",
            arms[1].guards[0].1
        );
    }

    #[test]
    fn main_with_where_and_top_level() {
        let p = prog("gain = 1.0 * 0.5; main = gain where { x = 1; }");
        assert_eq!(p.decls.len(), 2);
        let main = p.decl_named("main").unwrap();
        assert_eq!(main.where_decls().len(), 1);
    }

    #[test]
    fn parse_simple_record() {
        // A record construction is ONE node naming its constructor — not an
        // application of the name to a field bundle (see `Expr::Ctor`).
        match body("main = mixer { channels = 3 }") {
            Expr::Ctor { ctor, fields, .. } => {
                assert_eq!(ctor, "mixer");
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].0.as_deref(), Some("channels"));
                assert!(
                    matches!(&fields[0].1, Expr::NumericLit(crate::ast::NumericLit::Integer(v), _) if *v == crate::ast::IntLit::Small(3))
                );
            }
            other => panic!("expected Ctor, got {other:?}"),
        }
    }

    #[test]
    fn a_nested_brace_literal_needs_its_constructor() {
        // GHC 9.10.3: `Outer { ch = { vol = 0.8 } }` is `parse error on input
        // '{'` — a brace literal is part of a `constr { … }` construction, so a
        // nested one names its constructor (`Outer { ch = Inner { vol = 0.8 } }`).
        assert!(
            crate::lexer::tokenize("main = mixer { ch = { vol = 0.8 } }")
                .and_then(|t| parse(&t, b"main = mixer { ch = { vol = 0.8 } }"))
                .is_err(),
            "a nested brace literal without a constructor must not parse"
        );
        // The named form parses, and the nested node is a `Ctor` of its own.
        match body("main = mixer { ch = Inner { vol = 0.8 } }") {
            Expr::Ctor { ctor, fields, .. } => {
                assert_eq!(ctor, "mixer");
                assert_eq!(fields[0].0.as_deref(), Some("ch"));
                match &fields[0].1 {
                    Expr::Ctor { ctor, fields, .. } => {
                        assert_eq!(ctor, "Inner");
                        assert_eq!(fields.len(), 1);
                        assert_eq!(fields[0].0.as_deref(), Some("vol"));
                    }
                    other => panic!("expected nested Ctor, got {other:?}"),
                }
            }
            other => panic!("expected Ctor, got {other:?}"),
        }
    }

    #[test]
    fn parse_empty_record() {
        match body("main = mixer { }") {
            Expr::Ctor { ctor, fields, .. } => {
                assert_eq!(ctor, "mixer");
                assert_eq!(fields.len(), 0);
            }
            other => panic!("expected Ctor, got {other:?}"),
        }
    }

    #[test]
    fn parse_multi_field_record() {
        match body("main = mixer { channels = 3, gain = 0.8 }") {
            Expr::Ctor { ctor, fields, .. } => {
                assert_eq!(ctor, "mixer");
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].0.as_deref(), Some("channels"));
                assert_eq!(fields[1].0.as_deref(), Some("gain"));
            }
            other => panic!("expected Ctor, got {other:?}"),
        }
    }

    #[test]
    fn parse_record_with_trailing_comma() {
        match body("main = mixer { channels = 3, }") {
            Expr::Ctor { fields, .. } => {
                assert_eq!(fields.len(), 1);
            }
            other => panic!("expected Ctor, got {other:?}"),
        }
    }

    #[test]
    fn parse_actor_param_no_default() {
        let p = prog("main = 1.0 * ?gain");
        let main = p.decl_named("main").unwrap();
        match curry_head(main.body()) {
            Some(("*", args)) => match args[1] {
                Expr::ActorParam { name, default, .. } => {
                    assert_eq!(name, "gain");
                    assert!(default.is_none());
                }
                other => panic!("expected ActorParam, got {other:?}"),
            },
            other => panic!("expected `(*)` at the root, got {other:?}"),
        }
    }

    #[test]
    fn parse_actor_param_with_default() {
        let p = prog("main = 1.0 * ?gain=0.5");
        let main = p.decl_named("main").unwrap();
        match curry_head(main.body()) {
            Some(("*", args)) => match args[1] {
                Expr::ActorParam { name, default, .. } => {
                    assert_eq!(name, "gain");
                    assert!(default.is_some());
                    if let Some(d) = default {
                        assert!(is_fl(d.as_ref(), "0.5"));
                    }
                }
                other => panic!("expected ActorParam, got {other:?}"),
            },
            other => panic!("expected `(*)` at the root, got {other:?}"),
        }
    }

    #[test]
    fn parse_multiple_actor_params() {
        let p = prog("main = lofi ?bitdepth=8 ?sr=44100 0.5 1.0");
        let main = p.decl_named("main").unwrap();
        match curry_head(main.body()) {
            Some(("lofi", args)) => {
                assert_eq!(args.len(), 4);
                match &args[0] {
                    Expr::ActorParam { name, default, .. } => {
                        assert_eq!(name, "bitdepth");
                        assert!(default.is_some());
                    }
                    other => panic!("expected ActorParam(bitdepth), got {other:?}"),
                }
                match &args[1] {
                    Expr::ActorParam { name, default, .. } => {
                        assert_eq!(name, "sr");
                        assert!(default.is_some());
                    }
                    other => panic!("expected ActorParam(sr), got {other:?}"),
                }
            }
            other => panic!("expected Apply, got {other:?}"),
        }
    }

    #[test]
    fn parses_data_record_declaration() {
        let p = prog(
            "data Point = Point { x :: Double, y :: Double }; main = Point { x = 1.0, y = 2.0 }",
        );
        assert!(p.decls.iter().any(|d| matches!(d, Decl::Data { .. })));
    }

    #[test]
    fn parses_data_sum_declaration() {
        let p = prog("data Shape = Circle Double | Rect Double Double; main = Circle 1.0");
        match &p.decls[0] {
            Decl::Data { ctors, .. } => assert_eq!(ctors.len(), 2),
            other => panic!("expected Data, got {other:?}"),
        }
    }

    #[test]
    fn parse_strict_product_field() {
        let p = prog("data P = P { x :: !Double, y :: Double }; main = P { x = 1.0, y = 2.0 }");
        match &p.decls[0] {
            Decl::Data { ctors, .. } => {
                let fields = &ctors[0].fields;
                assert_eq!(
                    fields,
                    &vec![
                        (
                            Some("x".to_string()),
                            TypeExpr::TName("Double".into()),
                            true
                        ),
                        (
                            Some("y".to_string()),
                            TypeExpr::TName("Double".into()),
                            false
                        ),
                    ]
                );
            }
            other => panic!("expected Data, got {other:?}"),
        }
    }

    #[test]
    fn parse_strict_sum_payload() {
        let p = prog("data T = C !Int | D Double; main = C 1");
        match &p.decls[0] {
            Decl::Data { ctors, .. } => {
                assert_eq!(
                    ctors[0].fields,
                    vec![(None, TypeExpr::TName("Int".into()), true)]
                );
                assert_eq!(ctors[1].name, "D");
                assert_eq!(
                    ctors[1].fields,
                    vec![(None, TypeExpr::TName("Double".into()), false)]
                );
            }
            other => panic!("expected Data, got {other:?}"),
        }
    }

    #[test]
    fn newtype_strict_field_is_parse_error() {
        // Haskell 2010: newtypes cannot declare strict fields.
        let src = "newtype Hz = Hz !Double; main = Hz 1.0";
        assert!(parse(&tokenize(src).unwrap(), src.as_bytes()).is_err());
    }

    #[test]
    fn parses_type_and_newtype() {
        let p = prog("type Angles = Double; newtype Hz = Hz Double; main = Hz 440.0");
        assert!(p.decls.iter().any(|d| matches!(d, Decl::TypeAlias { .. })));
        assert!(p.decls.iter().any(|d| matches!(d, Decl::Newtype { .. })));
    }

    #[test]
    fn parses_typeclass_declaration() {
        let p = prog("class Envelope a where { slope :: a; }; main = 1.0");
        assert!(p.decls.iter().any(|d| matches!(d, Decl::Class { .. })));
    }

    #[test]
    fn parses_parameterized_data_and_typeclass() {
        let p = prog("data Box a = Box { value :: a }; class Functor f where { fmap :: (a -> b) -> f a -> f b; }; main = 1.0");
        match &p.decls[0] {
            Decl::Data {
                name,
                tyvars,
                ctors,
                ..
            } => {
                let fields = &ctors[0].fields;
                assert_eq!(name, "Box");
                assert_eq!(tyvars, &vec!["a".to_string()]);
                assert_eq!(
                    fields[0],
                    (
                        Some("value".to_string()),
                        TypeExpr::TName("a".into()),
                        false
                    )
                );
            }
            other => panic!("expected Data, got {other:?}"),
        }
        match &p.decls[1] {
            Decl::Class {
                name, var, methods, ..
            } => {
                assert_eq!(name, "Functor");
                assert_eq!(var, "f");
                assert_eq!(methods.len(), 1);
                assert_eq!(methods[0].0, "fmap");
                // Pin the flat-curried signature shape: `(a -> b) -> f a -> f b`.
                assert_eq!(
                    methods[0].1,
                    TypeExpr::TFunc(
                        vec![
                            TypeExpr::TFunc(
                                vec![TypeExpr::TName("a".into())],
                                Box::new(TypeExpr::TName("b".into()))
                            ),
                            TypeExpr::TApp("f".into(), vec![TypeExpr::TName("a".into())]),
                        ],
                        Box::new(TypeExpr::TApp(
                            "f".into(),
                            vec![TypeExpr::TName("b".into())]
                        ))
                    )
                );
            }
            other => panic!("expected Class, got {other:?}"),
        }
    }

    #[test]
    fn parses_typeclass_default_bodies() {
        // `mname : sig = p1 p2 body;` — a class-level default body the
        // instances may omit. Params bind between `=` and the body.
        let p = prog("class Arrow a where { arr :: (b -> c) -> a b c; second :: a b c -> a (d, b) (d, c) = k (compose (first k)); both :: a b c -> a d e -> a (b, d) (c, e) = f g (compose (first f) (second g)); }; main = 1.0");
        match &p.decls[0] {
            Decl::Class { name, defaults, .. } => {
                assert_eq!(name, "Arrow");
                assert_eq!(defaults.len(), 2);
                // `second k = compose (first k)` — one param `k`, held as the
                // body's leading λ (the ONE representation; §4.4.3.1).
                assert_eq!(defaults[0].0, "second");
                let (ps0, _) = crate::types::ty::peel_lambda_nest(usize::MAX, &defaults[0].1);
                assert_eq!(ps0.len(), 1);
                assert_eq!(ps0[0].name, "k");
                // `both f g = …` — two params, a NEST of two λs.
                assert_eq!(defaults[1].0, "both");
                let (ps1, _) = crate::types::ty::peel_lambda_nest(usize::MAX, &defaults[1].1);
                assert_eq!(ps1.len(), 2);
                assert_eq!(ps1[0].name, "f");
                assert_eq!(ps1[1].name, "g");
            }
            other => panic!("expected Class, got {other:?}"),
        }
    }

    #[test]
    fn tuple_type_desugars_to_pair() {
        // `(Double, Double)` in type position must desugar to `TApp("Tuple2", …)` —
        // typeclass decls store the raw TypeExpr (no resolution), so compilation
        // alone cannot catch a wrong desugar target.
        let p = prog("class T a where { m :: a (Double, Double) -> Double; }; main = 1.0");
        match &p.decls[0] {
            Decl::Class { methods, .. } => {
                assert_eq!(
                    methods[0].1,
                    TypeExpr::TFunc(
                        vec![TypeExpr::TApp(
                            "a".into(),
                            vec![TypeExpr::TApp(
                                "Tuple2".into(),
                                vec![
                                    TypeExpr::TName("Double".into()),
                                    TypeExpr::TName("Double".into())
                                ]
                            )]
                        )],
                        Box::new(TypeExpr::TName("Double".into()))
                    )
                );
            }
            other => panic!("expected Class, got {other:?}"),
        }
    }

    /// The `TypeExpr` stored as a `Decl::Eval` signature.
    fn eval_sig(src: &str) -> TypeExpr {
        let p = prog(src);
        match &p.decls[0] {
            Decl::Eval { sig: Some(sig), .. } => sig.clone(),
            other => panic!("expected Eval with a signature, got {other:?}"),
        }
    }

    #[test]
    fn parses_single_constraint_signature_context() {
        // Haskell 2010: `f : C v => T` — one constraint, no parentheses.
        let sig = eval_sig("f :: Ix i => (i, i) -> [e] -> Array i e = f; main = 1.0");
        match &sig {
            TypeExpr::TConstrained(constraints, body) => {
                assert_eq!(constraints, &vec![("Ix".to_string(), "i".to_string())]);
                assert_eq!(body.arg_count(), 2);
                match body.as_ref() {
                    TypeExpr::TFunc(args, _) => {
                        assert_eq!(
                            args[0],
                            TypeExpr::TApp(
                                "Tuple2".into(),
                                vec![TypeExpr::TName("i".into()), TypeExpr::TName("i".into())]
                            )
                        );
                        assert_eq!(
                            args[1],
                            TypeExpr::TApp(
                                crate::types::ty::LIST_TY.into(),
                                vec![TypeExpr::TName("e".into())]
                            )
                        );
                    }
                    other => panic!("expected TFunc body, got {other:?}"),
                }
            }
            other => panic!("expected a constrained signature, got {other:?}"),
        }
    }

    #[test]
    fn parses_parenthesized_constraint_list_signature_context() {
        // `(C v, C v) => T` — a comma-separated constraint list.
        let sig =
            eval_sig("ixmap :: (Ix i, Ix j) => (i, i) -> (j, j) -> Double = ixmap; main = 1.0");
        match &sig {
            TypeExpr::TConstrained(constraints, body) => {
                assert_eq!(
                    constraints,
                    &vec![
                        ("Ix".to_string(), "i".to_string()),
                        ("Ix".to_string(), "j".to_string()),
                    ]
                );
                assert_eq!(body.arg_count(), 2);
            }
            other => panic!("expected a constrained signature, got {other:?}"),
        }
    }

    #[test]
    fn parenthesized_type_is_not_a_constraint_context() {
        // `(Tuple2 i i) -> Double` starts with `(` but holds ONE type, not a
        // `C v` constraint pair — the constraint lookahead must not swallow it.
        let sig = eval_sig("f :: (Tuple2 i i) -> Double = f; main = 1.0");
        match &sig {
            TypeExpr::TFunc(args, _) => assert_eq!(args.len(), 1),
            other => panic!("expected an unconstrained TFunc, got {other:?}"),
        }
    }

    #[test]
    fn unconstrained_signature_stays_unwrapped() {
        // Backward-compatible shape: no `=>` means no `TConstrained` wrapper.
        let sig = eval_sig("f :: Double -> Double = f; main = 1.0");
        assert!(matches!(sig, TypeExpr::TFunc(ref args, _) if args.len() == 1));
    }

    #[test]
    fn constraint_class_name_is_not_hardcoded() {
        // The context is generic over the class: nothing may assume `Ix`.
        let sig = eval_sig("f :: Monad m => m a -> m a = f; main = 1.0");
        match &sig {
            TypeExpr::TConstrained(constraints, body) => {
                assert_eq!(constraints, &vec![("Monad".to_string(), "m".to_string())]);
                assert_eq!(body.arg_count(), 1);
            }
            other => panic!("expected a constrained signature, got {other:?}"),
        }
    }

    #[test]
    fn unparenthesized_multi_constraint_is_rejected_with_a_diagnostic() {
        // `C v, C w => T` is not valid Haskell 2010; without the guard it fails
        // later on the comma with an unrelated "expected Eq" message.
        let src = "f :: Ix i, Ix j => Double = f; main = 1.0";
        let err = parse(&tokenize(src).unwrap(), src.as_bytes())
            .expect_err("an unparenthesized multi-constraint context must fail");
        match err {
            CompileError::Parse { msg, .. } => assert!(
                msg.contains("multi-constraint context must be parenthesized"),
                "expected the parenthesization diagnostic, got: {msg}"
            ),
            other => panic!("expected a Parse error, got {other:?}"),
        }
    }

    #[test]
    fn parses_type_application() {
        let p = prog("data V = V { xs :: [Double] }; main = 1.0");
        match &p.decls[0] {
            Decl::Data { ctors, .. } => {
                assert_eq!(
                    ctors[0].fields[0].1,
                    TypeExpr::TApp(
                        crate::types::ty::LIST_TY.into(),
                        vec![TypeExpr::TName("Double".into())]
                    )
                );
            }
            other => panic!("expected Data, got {other:?}"),
        }
    }

    #[test]
    fn parses_instance_declaration() {
        let p = prog("instance Envelope Linear where { slope = 0.5; }; main = 1.0");
        assert!(p.decls.iter().any(|d| matches!(d, Decl::Instance { .. })));
    }

    #[test]
    fn parses_foreign_def_in_brace_where_block() {
        // `foreign` inside a brace-style where-block: the decl parser must
        // leave the trailing `;` for `parse_where_block` to consume
        // (regression: it used to eat its own semi, double-eating and failing
        // on the next decl with "expected Semi").
        let p = prog(
            r"main = x where { foreign biquad : FixedBuffer Double -> FixedBuffer Double; x = 1.0; }",
        );
        let main = p.decl_named("main").unwrap();
        assert_eq!(main.where_decls().len(), 2);
        match &main.where_decls()[0] {
            Decl::Foreign { name, .. } => assert_eq!(name, "biquad"),
            other => panic!("expected Foreign, got {other:?}"),
        }
    }

    #[test]
    fn parses_constraint_instance_head() {
        let p = prog("instance (Monad m) => Arrow (Kleisli m) where { arr f = f; }; main = 1.0");
        let inst = p
            .decls
            .iter()
            .find(|d| matches!(d, Decl::Instance { .. }))
            .unwrap();
        let Decl::Instance {
            class,
            ty,
            constraints,
            head_args,
            method_equations,
            ..
        } = inst
        else {
            unreachable!("expected an instance decl")
        };
        assert_eq!(class, "Arrow");
        assert_eq!(ty, "Kleisli");
        assert_eq!(constraints, &[("Monad".to_string(), "m".to_string())]);
        assert_eq!(head_args, &["m".to_string()]);
        // The parser produces EQUATIONS; `desugar` is what merges them into one
        // body per method (Haskell 2010 §4.4.3's Translation), so one equation
        // here is one method.
        assert_eq!(method_equations.len(), 1);
    }

    #[test]
    fn plain_instance_has_empty_constraints_and_head_args() {
        // Backward compatibility: `instance C T where { … }` (no constraint
        // list, no parenthesized head) must keep both new fields empty.
        let p = prog("instance Envelope Linear where { slope = 0.5; }; main = 1.0");
        let Decl::Instance {
            constraints,
            head_args,
            ..
        } = p
            .decls
            .iter()
            .find(|d| matches!(d, Decl::Instance { .. }))
            .unwrap()
        else {
            unreachable!("expected an instance decl")
        };
        assert!(constraints.is_empty());
        assert!(head_args.is_empty());
    }

    #[test]
    fn parses_match_expression() {
        let p = prog(r"area x = case x of { Circle r -> r; Rect w h -> w; }; main = area");
        let area = p.decl_named("area").unwrap();
        // `area x = …` IS `area = \x -> …` (Haskell 2010 §4.4.3.1), so the
        // match sits under the definition's own λ.
        assert!(
            matches!(
                area.body(),
                Expr::Lambda { body, .. } if matches!(body.as_ref(), Expr::Match { .. })
            ),
            "expected `area = \\x -> case …`, got {:?}",
            area.body()
        );
    }

    #[test]
    fn parse_if_expression() {
        let p = prog("main = if true then 1.0 else 2.0;");
        let main = p.decl_named("main").unwrap();
        // `if` is SUGAR: the parser produces the `case` it denotes (Haskell 2010
        // §3.14), so there is no `Expr::If` to match — the arms are the proof.
        let Expr::Match { arms, .. } = main.body() else {
            panic!("`if` must desugar to a `case`, got {:?}", main.body());
        };
        assert_eq!(arms.len(), 2, "one arm per Bool constructor");
    }

    #[test]
    fn parse_match_patterns_and_guards() {
        let p = prog(
            r"data Shape = Circle Double | Rect Double Double; main = case s of { Circle r -> r; 0 -> 0.0; _ -> 1.0; n | n > 0 -> n; };",
        );
        let Expr::Match { arms, .. } = p.decl_named("main").unwrap().body() else {
            panic!("expected a match expression");
        };
        assert_eq!(arms.len(), 4, "mixed ctor/literal/wildcard/var arms");
        assert!(matches!(
            &arms[0].pattern,
            Pattern::Ctor(c, _, args)
                if c == "Circle"
                    && args.len() == 1
                    && matches!(&args[0], Pattern::Var(v) if v == "r")
        ));
        assert!(
            arms[0].guards[0].0.is_empty(),
            "a bare `Circle r -> r` arm carries no guard at all"
        );
        assert!(
            matches!(&arms[1].pattern, Pattern::NumericLit(crate::ast::NumericLit::Integer(v)) if *v == crate::ast::IntLit::Small(0))
        );
        assert!(matches!(arms[2].pattern, Pattern::Wild));
        assert!(matches!(&arms[3].pattern, Pattern::Var(v) if v == "n"));
        assert!(
            matches!(
                arms[3].guards[0].0.first(),
                Some(crate::ast::Guard::Bool(g)) if matches!(curry_head(g), Some((">", args)) if args.len() == 2)
            ),
            "a guarded arm's first alternative is the written guard (`n > 0`)"
        );
    }

    #[test]
    fn rejects_fat_arrow_as_match_arm() {
        // Haskell 2010: `=>` is the class-constraint arrow, so a match arm
        // spelled with `=>` must be a parse error (the legacy spelling was
        // dropped — backward compatibility is not required).
        let src = "main = case x of { _ => 1.0 }";
        match parse(&tokenize(src).unwrap(), src.as_bytes()) {
            Err(CompileError::Parse { msg, .. }) => assert!(
                msg.contains("ThinArrow"),
                "expected the missing-arrow message to mention ThinArrow, got: {msg}"
            ),
            other => panic!("expected a Parse error, got {other:?}"),
        }
    }

    #[test]
    fn rejects_thin_arrow_in_instance_constraint_head() {
        // The constraint list before an instance head is introduced by `=>`;
        // `->` is the function-type arrow and must be rejected there.
        let src = "instance (Monad m) -> Arrow (Kleisli m) where { arr f = f; }; main = 1.0";
        match parse(&tokenize(src).unwrap(), src.as_bytes()) {
            Err(CompileError::Parse { msg, .. }) => assert!(
                msg.contains("FatArrow"),
                "expected the missing-arrow message to mention FatArrow, got: {msg}"
            ),
            other => panic!("expected a Parse error, got {other:?}"),
        }
    }

    #[test]
    fn parses_field_projection() {
        let p = prog("main = p.x");
        assert!(matches!(
            p.decl_named("main").unwrap().body(),
            Expr::FieldProject { .. }
        ));
    }

    #[test]
    fn parses_field_update() {
        let p = prog("main = p.x := 1.0");
        assert!(matches!(
            p.decl_named("main").unwrap().body(),
            Expr::FieldUpdate { .. }
        ));
    }

    #[test]
    fn parses_field_access_as_argument() {
        let p = prog("main = f p.x");
        match p.decl_named("main").unwrap().body() {
            Expr::Apply { callee, arg, .. } => {
                let name = callee_name_or_panic(callee.as_ref());
                assert_eq!(name, "f");
                assert!(matches!(arg.as_ref(), Expr::FieldProject { .. }));
            }
            other => panic!("expected Apply, got {other:?}"),
        }
    }

    #[test]
    fn parses_lambda_literal() {
        let p = prog(r"double = \x -> x * 2.0; main = double");
        let d = p.decl_named("double").unwrap();
        assert!(matches!(d.body(), Expr::Lambda { .. }));
    }

    #[test]
    fn parses_nested_lambda() {
        let p = prog(r"adder = \n -> \x -> x + n; main = adder 2.0");
        let d = p.decl_named("adder").unwrap();
        assert!(matches!(d.body(), Expr::Lambda { .. }));
    }

    #[test]
    fn parses_list_bool_cmp_logic() {
        // A list literal is DESUGARED: `[1.0, 2.0]` is `(:) 1.0 ((:) 2.0 [])`
        // — the list constructors applied (Haskell 2010 §4.1.3), not a node.
        let mut chain = body("main = [1.0, 2.0]");
        for expected_elem in ["1.0", "2.0"] {
            let Expr::Apply { callee, arg, .. } = chain else {
                panic!("expected a cons application, got {chain:?}")
            };
            let Expr::Apply {
                callee: head,
                arg: elem,
                ..
            } = callee.as_ref()
            else {
                panic!("`cons` is applied to two arguments")
            };
            assert!(
                matches!(head.as_ref(), Expr::Ref(n, _, _) if n.as_str() == ":"),
                "every link of a list literal is `:` (§3.7)"
            );
            let _ = (expected_elem, elem);
            chain = *arg;
        }
        assert!(
            matches!(&chain, Expr::Ref(n, _, _) if n.as_str() == "[]"),
            "the chain ends at the empty-list constructor, got {chain:?}"
        );
        // A string-keyed `{ "a": 1.0 }` is a PARSE ERROR: there is no map
        // literal (Haskell 2010 §6.3 declares no `Map`).
        assert!(
            crate::lexer::tokenize("main = { \"a\": 1.0 }")
                .and_then(|t| parse(&t, b"main = { \"a\": 1.0 }"))
                .is_err(),
            "a string key is not a record field"
        );
        // `true` / `false` are aliases of the Prelude constructors, so they
        // parse as ordinary references to `True` / `False`.
        match body("main = true") {
            Expr::Ref(name, _, _) => assert_eq!(name, "True"),
            other => panic!("expected Ref(True), got {other:?}"),
        }
        match curry_head(&body("main = 1.0 < 2.0 && 3.0 > 1.0")) {
            Some(("&&", args)) => {
                assert!(matches!(curry_head(&args[0]), Some(("<", _))));
                assert!(matches!(curry_head(&args[1]), Some((">", _))));
            }
            other => panic!("expected `&&` at the root, got {other:?}"),
        }
    }

    #[test]
    fn comparison_binds_tighter_than_logic() {
        match curry_head(&body("main = a < b || c > d")) {
            Some(("||", args)) => {
                assert!(matches!(curry_head(&args[0]), Some(("<", a)) if a.len() == 2));
                assert!(matches!(curry_head(&args[1]), Some((">", a)) if a.len() == 2));
            }
            other => panic!("expected `||` at the root, got {other:?}"),
        }
    }

    #[test]
    fn arithmetic_binds_tighter_than_comparison() {
        match curry_head(&body("main = 1.0 + 2.0 < 4.0")) {
            Some(("<", args)) => {
                assert!(matches!(curry_head(args[0]), Some(("+", inner)) if inner.len() == 2));
                assert!(is_fl(args[1], "4.0"));
            }
            other => panic!("expected `<` at the root, got {other:?}"),
        }
    }

    #[test]
    fn backslash_lambda_is_unary() {
        match body("main = \\x -> x + 1.0") {
            Expr::Lambda { param, body, .. } => {
                assert_eq!(param.name, "x");
                assert!(matches!(curry_head(body.as_ref()), Some(("+", args)) if args.len() == 2));
            }
            other => panic!("expected Lambda, got {other:?}"),
        }
    }

    /// Parse `src`, expecting an error, and return its rendered message.
    fn parse_err(src: &str) -> String {
        parse(&tokenize(src).unwrap(), src.as_bytes())
            .expect_err("expected a parse error")
            .to_string()
    }

    #[test]
    fn bang_index_parses_as_the_accessor_application() {
        // A separated `!` is the array accessor: `a ! i` desugars to `(!) a i`
        // — NOT to `index`, which is the `Ix` offset method. Two names, two
        // roles; the accessor's own body reaches the method.
        let e = body("main = a ! i");
        let Some(("!", args)) = curry_head(&e) else {
            panic!("expected a `(!)` application, got {e:?}");
        };
        assert_eq!(args.len(), 2);
        assert!(matches!(args[0], Expr::Ref(n, _, _) if n == "a"));
        assert!(matches!(args[1], Expr::Ref(n, _, _) if n == "i"));
    }

    #[test]
    fn bang_index_is_left_associative() {
        // `a ! b ! c` ≡ `(a ! b) ! c` ≡ `(!) ((!) a b) c`.
        let e = body("main = a ! b ! c");
        let Some(("!", args)) = curry_head(&e) else {
            panic!("expected a `(!)` application, got {e:?}");
        };
        assert_eq!(args.len(), 2);
        assert!(matches!(curry_head(args[0]), Some(("!", inner)) if inner.len() == 2));
        assert!(matches!(args[1], Expr::Ref(n, _, _) if n == "c"));
    }

    #[test]
    fn bang_index_binds_tighter_than_plus() {
        // `a ! i + 1` ≡ `(a ! i) + 1` — indexing sits just below application.
        match curry_head(&body("main = a ! i + 1")) {
            Some(("+", args)) => {
                // Task 6b split the names: `!` desugars to `(!)`, not `index`.
                assert!(matches!(curry_head(args[0]), Some(("!", inner)) if inner.len() == 2));
                assert!(
                    matches!(&args[1], Expr::NumericLit(crate::ast::NumericLit::Integer(v), _) if *v == crate::ast::IntLit::Small(1))
                );
            }
            other => panic!("expected `+` at the root, got {other:?}"),
        }
    }

    #[test]
    fn attached_bang_in_expression_position_is_indexing() {
        // A `!` in expression position is the infix accessor regardless of
        // whitespace: `a!i`, `a !i`, `a! 1`, `a ! 1` all desugar to a two-arg
        // `(!)` application — matching the other infix operators (`a+1` ≡
        // `a + 1`). Bang markers only exist in pattern positions (params, case
        // patterns, bindings), which parse through separate paths.
        for src in ["main = a!i", "main = a !i", "main = a! i", "main = a ! i"] {
            let e = body(src);
            let Some(("!", args)) = curry_head(&e) else {
                panic!("expected a `(!)` application for `{src}`, got {e:?}");
            };
            assert_eq!(args.len(), 2, "`{src}` must desugar to a two-arg `(!)`");
            assert!(matches!(args[0], Expr::Ref(n, _, _) if n == "a"));
        }
        // A numeric index parses the same way: `a!1` ≡ `(!) a 1`.
        let e = body("main = a!1");
        let Some(("!", args)) = curry_head(&e) else {
            panic!("expected a `(!)` application for `main = a!1`, got {e:?}");
        };
        assert_eq!(args.len(), 2);
        assert!(
            matches!(&args[1], Expr::NumericLit(crate::ast::NumericLit::Integer(v), _) if *v == crate::ast::IntLit::Small(1))
        );
    }

    #[test]
    fn bang_param_marks_definition_param() {
        // `f !x = …` — the bang marker rides on the parameter, and the
        // parameter IS the body's leading λ (Haskell 2010 §4.4.3.1).
        let p = prog("main !x = 1.0");
        let main = p.decl_named("main").unwrap();
        assert_eq!(main.arity(), 1);
        match main.body() {
            Expr::Lambda { param, .. } => {
                assert_eq!(param.name, "x");
                assert!(param.bang, "`!x` must set Param.bang");
            }
            other => panic!("expected `main = \\!x -> 1.0`, got {other:?}"),
        }
    }

    #[test]
    fn bang_param_survives_currying() {
        // `f a !x = …` curries into `f = \a -> \!x -> …`; the marker is kept.
        match body("main a !x = 1.0") {
            Expr::Lambda { param, body, .. } => {
                assert_eq!(param.name, "a");
                assert!(!param.bang);
                match body.as_ref() {
                    Expr::Lambda { param, .. } => {
                        assert_eq!(param.name, "x");
                        assert!(param.bang);
                    }
                    other => panic!("expected nested lambda, got {other:?}"),
                }
            }
            other => panic!("expected curried lambda, got {other:?}"),
        }
    }

    #[test]
    fn bang_lambda_param_parses() {
        match body("main = \\ !x -> x") {
            Expr::Lambda { param, .. } => {
                assert_eq!(param.name, "x");
                assert!(param.bang);
            }
            other => panic!("expected Lambda, got {other:?}"),
        }
    }

    #[test]
    fn bang_let_binding_parses() {
        match body("main = let !x = 1.0 in x") {
            Expr::Let { decls, .. } => {
                assert_eq!(decls.len(), 1);
                assert_eq!(decls[0].name(), "x");
                assert!(decls[0].is_bang(), "`let !x = e` must set Decl::Eval.bang");
            }
            other => panic!("expected Let, got {other:?}"),
        }
    }

    #[test]
    fn bang_case_pattern_parses() {
        match body("main = case 1.0 of { !x -> x }") {
            Expr::Match { arms, .. } => {
                assert_eq!(arms.len(), 1);
                assert!(
                    matches!(&arms[0].pattern, Pattern::Bang(inner)
                        if matches!(inner.as_ref(), Pattern::Var(v) if v == "x")),
                    "expected Pattern::Bang(Var x), got {:?}",
                    arms[0].pattern
                );
            }
            other => panic!("expected Match, got {other:?}"),
        }
    }

    #[test]
    fn bang_nested_in_constructor_pattern() {
        // `Just !x` — a bang sub-pattern inside a constructor pattern.
        match body("main = case Just 1.0 of { Just !x -> x; Nothing -> 0.0 }") {
            Expr::Match { arms, .. } => {
                assert!(
                    matches!(&arms[0].pattern, Pattern::Ctor(c, _, args)
                        if c == "Just"
                            && matches!(args.as_slice(), [Pattern::Bang(_)])),
                    "expected Ctor(Just, [Bang …]), got {:?}",
                    arms[0].pattern
                );
            }
            other => panic!("expected Match, got {other:?}"),
        }
    }

    #[test]
    fn bang_on_function_binding_is_rejected() {
        // A bang binding marks a single variable. `!f x = e` has nothing to
        // force at the binding point (the RHS is a curried function), so it is
        // rejected instead of silently dropping the parameter binding.
        for src in ["main = let !f x = x in 1.0", "main = 1.0 where !f x = x"] {
            let msg = parse_err(src);
            assert!(
                msg.contains("single variable"),
                "expected a single-variable diagnostic for `{src}`, got: {msg}"
            );
        }
        // The variable-only forms still parse.
        assert!(matches!(body("main = let !x = 1.0 in x"), Expr::Let { .. }));
        assert!(matches!(body("main = \\ !x -> x"), Expr::Lambda { .. }));
    }

    #[test]
    fn spaced_bang_pattern_is_rejected() {
        // Bang is always attached: `! x` is not a bang pattern.
        let msg = parse_err("main = case 1.0 of { ! x -> x }");
        assert!(
            msg.contains("bang pattern must be written"),
            "expected a bang-attachment diagnostic, got: {msg}"
        );
        // A spaced `!` in a head is NOT a bang parameter and not an error either:
        // it is an INFIX operator definition (Haskell 2010 §4.4.3.1:
        // `funlhs -> pat varop pat`), and `!` is a lawful `varsym`.
        //
        // MEASURED on GHC 9.10.3 (`-XHaskell2010 -fno-code`): `f ! x = 1.0`
        // COMPILES, and `-ddump-parsed-ast` shows `FunBind { OccName: ! }` — the
        // operator `!` defined with `f` and `x` as its operands. There is no
        // bang-pattern syntax in the report at all; it is `-XBangPatterns`.
        //
        // This test used to demand an error here, which was wrong: `af99994`
        // desugars an infix equation LHS to prefix form, and `!` follows that
        // rule like `+` does.
        // The definition is named `!`, so it is NOT `main` — read the one decl.
        let p = prog("main ! x = 1.0");
        let d = p.decls.first().expect("one declaration");
        assert_eq!(d.name(), "!", "the infix head defines the operator `!`");
        // §4.4.3.1's Translation: `p1 op p2 = e` is `op p1 p2 = e`, so the LEFT
        // operand is the FIRST parameter. MEASURED on GHC 9.10.3:
        // `1 \`subtract\` 2` is `1` (= `2 - 1`), which is only true when the left
        // operand lands in the FIRST argument.
        match d.body() {
            Expr::Lambda { param, body, .. } => {
                assert_eq!(
                    param.name, "main",
                    "the LEFT operand is the first parameter"
                );
                match body.as_ref() {
                    Expr::Lambda { param, .. } => {
                        assert_eq!(param.name, "x", "the right operand is the second")
                    }
                    other => panic!("expected the nest `\\main -> \\x -> ! main x`, got {other:?}"),
                }
            }
            other => panic!("expected a lambda nest for the infix `!`, got {other:?}"),
        }
    }

    #[test]
    fn case_parses_like_match() {
        match body("main = case x of { Just v -> v; Nothing -> 0.0; }") {
            Expr::Match {
                scrutinee, arms, ..
            } => {
                assert!(matches!(scrutinee.as_ref(), Expr::Ref(n, _, _) if n == "x"));
                assert_eq!(arms.len(), 2);
            }
            other => panic!("expected Match, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod decl_module_tests {
    use super::*;
    use crate::lexer::tokenize;

    #[test]
    fn every_parsed_decl_knows_its_module() {
        let src = "module Test where\ndata D = D;\nf x = x;";
        let p = parse_with_module(&tokenize(src).unwrap(), src.as_bytes(), 7).unwrap();
        assert!(
            p.decls.iter().all(|d| d.module() == 7),
            "every declaration carries the module id the caller supplied, got {:?}",
            p.decls
                .iter()
                .map(|d| (d.name().to_string(), d.module()))
                .collect::<Vec<_>>()
        );
    }
}
