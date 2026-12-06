//! Haskell 2010 §10.3 — the LAYOUT algorithm, as ONE pass.
//!
//! The Report states the rule once, for every layout context (`where`, `let`,
//! `do`, `of`, and the body of a module, `class` or `instance`):
//!
//! > If a `let`, `where`, `do`, or `of` keyword is not followed by `{`, the
//! > token `{n}` is inserted, where `n` is the indentation of the next token.
//! > … At the beginning of each line, let `m` be the indentation of the first
//! > token. If `m == n`, insert `;`; if `m < n`, insert `}` for each open
//! > context with `n > m`; otherwise the line continues the previous item.
//!
//! rill used to apply that rule INLINE, at each block parser (`parse_where_block`,
//! `parse_do_block`, the `case` alternatives) with its own `layout_col`, plus a
//! SEPARATE `type_layout_col` for type signatures. That is two mechanisms for
//! one rule, and the type one is a rill invention: the Report has no rule for
//! types, and GHC 9.10.3 measures the ordinary one —
//! `f :: Int` / `  -> Int` continues (deeper), `f :: Int` / `-> Int` closes it.
//!
//! This pass replaces all of them. The parser below sees only `{`, `;` and `}`
//! and never looks at a column.
//!
//! ## One stack, one entry per open brace
//!
//! `{` is TWO things in Haskell 2010, and only one of them is layout:
//!
//! - the brace of an EXPLICIT layout block (`let { … }`, `do { … }`), which
//!   replaces the `{n}` the Report would insert;
//! - RECORD syntax (`data R = R { x :: Int }`, `Ratio { __ratioNum = … }`),
//!   which has nothing to do with layout.
//!
//! They reach this pass as the same `Tok::LBrace`, so the stack records WHICH
//! kind each open brace is ([`Open`]). Braces are strictly paired: a `}` pops
//! exactly the entry its `{` pushed. Keeping that in ONE stack is what makes
//! the pairing impossible to get wrong — a second, parallel stack can drift out
//! of step with the first, and it did: the `}` of `data R = R { … }` then popped
//! the module's context, so every later line closed blocks that were still open.

use crate::error::Span;
use crate::lexer::{Tok, Token};

/// One open brace, and what kind it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    /// An IMPLICIT layout block at this column — the `{n}` the Report inserts.
    /// Indentation closes it (a line less indented than `n`). `true` when the
    /// keyword that opened it was `let`, because `in` closes exactly that one.
    Implicit(usize, bool),
    /// An EXPLICIT layout block (`let { … }`): the program wrote the brace.
    /// Indentation does NOT apply inside it; its own `}` closes it.
    ExplicitLayout,
    /// A written `{` that is NOT a layout block — record syntax or a `data`
    /// constructor's fields. Its `}` closes it and nothing else happens.
    Record,
}

/// Rewrite a token stream into the layout-free form the parser consumes.
///
/// The output carries `LBrace`/`Semi`/`RBrace` where the Report inserts them
/// and NO `Newline` tokens at all. Everything else passes through unchanged,
/// keeping its span, so diagnostics still point at the source text.
pub fn apply_layout(src: &str, tokens: Vec<Token>) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::with_capacity(tokens.len() + 16);
    // Every open brace, innermost last.
    let mut stack: Vec<Open> = Vec::new();
    // Set after a layout keyword: the NEXT token opens the block — a written
    // `{` makes it explicit, anything else opens an implicit one at its column.
    let mut pending_layout: Option<Span> = None;

    // `i` and `at_line_start` are ESTABLISHED by the header preamble below
    // (the first body token is never "at the beginning of a line" — the layout
    // context it opens already counts as its line). Declaring them here with a
    // placeholder would be an assignment nothing reads.
    let mut i;
    let mut at_line_start;
    // A PRAGMA is read BEFORE the module body, so it is copied FIRST and the
    // body's `{` follows it — emitting the brace at position 0 made the pragma
    // the block's first item (`expected definition name, found Pragma`).
    {
        let mut j = 0usize;
        while j < tokens.len() && tokens[j].tok == Tok::Newline {
            j += 1;
        }
        while j < tokens.len() && matches!(tokens[j].tok, Tok::Pragma { .. } | Tok::Semi) {
            out.push(tokens[j].clone());
            j += 1;
            while j < tokens.len() && tokens[j].tok == Tok::Newline {
                j += 1;
            }
        }
        // THE MODULE BODY IS A LAYOUT CONTEXT TOO (Haskell 2010 §10.3): "if the
        // first token is not `{` or `module`, insert `{n}`". A file with a
        // `module … where` header takes its body from the `where` below.
        let body_opens_itself = tokens
            .get(j)
            .is_some_and(|t| matches!(t.tok, Tok::LBrace | Tok::KwModule));
        if !body_opens_itself {
            if let Some(t) = tokens.get(j) {
                stack.push(Open::Implicit(column(src, t.span.start), false));
                out.push(Token {
                    tok: Tok::LBrace,
                    span: t.span,
                });
            }
        }
        i = j;
        at_line_start = false;
    }

    while i < tokens.len() {
        let tok = &tokens[i];

        // A `Newline` is where the Report's "beginning of each line" applies.
        if tok.tok == Tok::Newline {
            at_line_start = true;
            i += 1;
            continue;
        }

        // A layout keyword asks the NEXT token to open its block.
        if let Some(kw_span) = pending_layout.take() {
            if tok.tok == Tok::LBrace {
                // Explicit layout block: the written brace IS the opener.
                stack.push(Open::ExplicitLayout);
                out.push(tok.clone());
                at_line_start = false;
                i += 1;
                continue;
            }
            let is_let = matches!(out.last(), Some(t) if t.tok == Tok::KwLet)
                || matches!(
                    tokens.get(i.wrapping_sub(1)).map(|t| &t.tok),
                    Some(Tok::KwLet)
                );
            stack.push(Open::Implicit(column(src, tok.span.start), is_let));
            out.push(Token {
                tok: Tok::LBrace,
                span: kw_span,
            });
            // The token itself is handled below, inside the block it just opened.
        }

        // The Report's per-line rule. It applies to IMPLICIT contexts only: a
        // written `{` is the program's business.
        if at_line_start {
            at_line_start = false;
            let m = column(src, tok.span.start);
            // `m < n`: close every implicit context deeper than this line.
            while matches!(stack.last(), Some(Open::Implicit(n, _)) if *n > m) {
                stack.pop();
                out.push(Token {
                    tok: Tok::RBrace,
                    span: tok.span,
                });
            }
            // `m == n`: a new item in the open block — unless the block just
            // opened, or the program already wrote its own separator (a second
            // `;` would be an empty item).
            let after_separator = matches!(
                out.last(),
                Some(t) if matches!(t.tok, Tok::LBrace | Tok::Semi)
            );
            if !after_separator && matches!(stack.last(), Some(Open::Implicit(n, _)) if *n == m) {
                out.push(Token {
                    tok: Tok::Semi,
                    span: tok.span,
                });
            }
        }

        match tok.tok {
            // A written `{` that is NOT a layout block (the explicit-layout
            // case returned above): record syntax or a constructor's fields.
            Tok::LBrace => {
                stack.push(Open::Record);
                out.push(tok.clone());
                i += 1;
                continue;
            }
            Tok::RBrace => {
                // Braces are paired: this closes exactly what its `{` opened.
                stack.pop();
                out.push(tok.clone());
                i += 1;
                continue;
            }
            // `in` closes the `let` block it belongs to (Report §10.3: `in` ends
            // the context, not an indentation).
            Tok::KwIn => {
                // `in` closes the block the matching `let` OPENED, which is not
                // necessarily the innermost one: `let x = do { … } in …` has the
                // `do` block on top. Everything opened since that `let` is
                // closed with it, exactly as the Report's `}` count requires.
                if let Some(idx) = stack
                    .iter()
                    .rposition(|o| matches!(o, Open::Implicit(_, true)))
                {
                    while stack.len() > idx {
                        stack.pop();
                        out.push(Token {
                            tok: Tok::RBrace,
                            span: tok.span,
                        });
                    }
                }
                out.push(tok.clone());
                at_line_start = false;
                i += 1;
                continue;
            }
            Tok::KwWhere | Tok::KwLet | Tok::KwDo | Tok::KwOf => {
                out.push(tok.clone());
                pending_layout = Some(tok.span);
                i += 1;
                continue;
            }
            _ => {}
        }

        // END OF INPUT closes every IMPLICIT context still open (the Report's
        // EOF rule), BEFORE `Eof`, so the parser sees well-formed blocks.
        if tok.tok == Tok::Eof {
            while let Some(Open::Implicit(_, _)) = stack.last() {
                stack.pop();
                out.push(Token {
                    tok: Tok::RBrace,
                    span: tok.span,
                });
            }
        }
        out.push(tok.clone());
        i += 1;
    }

    out
}

/// The column of a byte offset: its distance from the previous newline.
///
/// The SOURCE is a parameter, not module state. A thread-local made the pass
/// depend on a second call having set it, and a caller that invoked
/// `apply_layout` directly measured every column as 0 — MEASURED: the `;` was
/// then inserted at the wrong places and `import Data.Array` stopped parsing.
fn column(src: &str, offset: usize) -> usize {
    let off = offset.min(src.len());
    let line_start = src[..off].rfind('\n').map(|p| p + 1).unwrap_or(0);
    off - line_start
}
