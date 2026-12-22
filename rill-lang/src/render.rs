//! AST → DSL source renderer.
//!
//! Converts a parsed [`crate::ast::Module`] back into a rill-lang source
//! string. The renderer is used for round-trip tests that verify
//! isomorphism between JSON and DSL representations. Rendering is total:
//! `if` and `match` render every arm, including guarded alternatives.

use crate::ast::{Decl, Expr, Module, Pattern, TypeExpr};
use crate::error::CompileError;
use crate::mode::Mode;
use std::fmt::Write;

/// Render a program as a rill-lang source string.
pub fn render(program: &Module) -> Result<String, CompileError> {
    let mut buf = String::new();
    // THE PRAGMA IS EMITTED EXACTLY WHEN THE SOURCE WROTE ONE.
    //
    // `render`'s contract is a ROUND TRIP, so the decision belongs to
    // `mode_explicit` — the parser's record of whether a pragma appeared — and
    // not to a comparison against the default. Comparing against the default
    // was right only while the default was the restrictive mode: it hid the
    // pragma for `realtime` (the default then) and printed one for
    // `complete`. With Haskell 2010 as the default that comparison INVERTS, and
    // a source with no pragma would render with one, breaking the round trip.
    if program.mode_explicit {
        writeln!(buf, "{{-# MODE {} #-}}", mode_name(program.mode)).ok();
    }
    for (i, decl) in program.decls.iter().enumerate() {
        if i > 0 {
            buf.push('\n');
        }
        render_decl(decl, &mut buf, 0)?;
    }
    Ok(buf)
}

/// The `{-# MODE ... #-}` spelling of an evaluation mode.
fn mode_name(mode: Mode) -> String {
    match mode {
        Mode::Realtime => "realtime".into(),
        Mode::RelaxedRT => "relaxed-rt".into(),
        Mode::Complete => "complete".into(),
    }
}

/// Render a definition NAME. An operator name (`++`, `+`, `==`) must be
/// parenthesized to be a valid definition head, exactly as it is written in
/// source (`(++) a b = …`).
fn render_decl_name(name: &str, buf: &mut String) {
    if is_plain_ident(name) {
        write!(buf, "{name}").ok();
    } else {
        write!(buf, "({name})").ok();
    }
}

/// Whether `name` is a plain identifier, i.e. renderable without parentheses.
fn is_plain_ident(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Render a name in expression position. An operator reference needs the
/// parenthesized spelling (`(++)`, not `++`, which would re-parse as the infix
/// operator).
fn render_ref_name(name: &str, buf: &mut String) {
    if is_plain_ident(name) {
        write!(buf, "{name}").ok();
    } else {
        write!(buf, "({name})").ok();
    }
}

/// Render a CALLEE name. An operator callee must be parenthesized as a whole
/// atom: `(++) xs ys`, otherwise `++ xs ys` re-parses as an infix expression.
fn render_callee_name(name: &str, buf: &mut String) {
    if is_plain_ident(name) {
        write!(buf, "{name}").ok();
    } else {
        write!(buf, "({name})").ok();
    }
}

fn render_decl(decl: &Decl, buf: &mut String, indent: usize) -> Result<(), CompileError> {
    let pad = " ".repeat(indent);
    match decl {
        // A pattern binding renders as written: `(q, r) = e;`.
        Decl::PatternBinding { bindings, .. } => {
            // The arm's value is the match's; each binding renders in place.
            let mut _ok = Ok(());
            for (pat, rhs) in bindings {
                write!(buf, "{pad}").ok();
                render_pattern(pat, buf);
                write!(buf, " = ").ok();
                match render_expr(rhs, buf, 0) {
                    Ok(()) => {}
                    Err(e) => _ok = Err(e),
                }
                write!(buf, ";\n").ok();
            }
            return _ok;
        }
        Decl::Eval {
            name,
            body,
            where_decls,
            sig,
            ..
        } => {
            // A bang binding renders its marker before the bound name: `!x = e`.
            write!(buf, "{pad}{}", if decl.is_bang() { "!" } else { "" }).ok();
            render_decl_name(name, buf);
            // Haskell 2010 signature annotation: `name :: sig = body`.
            //
            // The parameters are NOT re-spelled into the head: they are the
            // body's leading λ-nest (§4.4.3.1), so the body renders as the
            // λ it is — `f = \x -> e` — which re-parses to the same node.
            if let Some(sig) = sig {
                write!(buf, " :: ").ok();
                render_type_expr(sig, buf);
            }
            write!(buf, " = ").ok();
            render_expr(body, buf, 3)?;
            render_where(where_decls, buf, indent, &pad)?;
            Ok(())
        }
        Decl::Data {
            name,
            tyvars,
            ctors,
            ..
        } => {
            write!(buf, "{pad}data {name}").ok();
            for tv in tyvars {
                write!(buf, " {tv}").ok();
            }
            // Every constructor is rendered, with NAMED fields when it is a
            // record and positional payload otherwise — a declaration may mix
            // the two (Haskell 2010 §4.1.2), which is why this is per
            // constructor rather than per declaration.
            write!(buf, " = ").ok();
            for (i, c) in ctors.iter().enumerate() {
                if i > 0 {
                    write!(buf, " | ").ok();
                }
                write!(buf, "{}", c.name).ok();
                if c.is_record {
                    write!(buf, " {{ ").ok();
                    for (j, (fname, tname, strict)) in c.fields.iter().enumerate() {
                        if j > 0 {
                            write!(buf, ", ").ok();
                        }
                        match fname {
                            // Haskell 2010 §4.2.1: a record field is declared
                            // `x :: T`. The renderer emitted `x: T`, so a
                            // round-tripped program no longer parsed.
                            Some(f) => write!(buf, "{f} :: ").ok(),
                            None => Some(()),
                        };
                        if *strict {
                            write!(buf, "!").ok();
                        }
                        render_type_expr(tname, buf);
                    }
                    write!(buf, " }}").ok();
                } else {
                    for (_, t, strict) in &c.fields {
                        write!(buf, " ").ok();
                        if *strict {
                            write!(buf, "!").ok();
                        }
                        render_type_expr(t, buf);
                    }
                }
            }
            Ok(())
        }
        Decl::Abstract { name, tyvars, .. } => {
            write!(buf, "{pad}data {name}").ok();
            for tv in tyvars {
                write!(buf, " {tv}").ok();
            }
            write!(buf, ";").ok();
            Ok(())
        }
        Decl::TypeAlias { name, target, .. } => {
            write!(buf, "{pad}type {name} = ").ok();
            render_type_expr(target, buf);
            Ok(())
        }
        Decl::Newtype {
            name,
            tyvars,
            ctor,
            target,
            ..
        } => {
            write!(buf, "{pad}newtype {name}").ok();
            for tv in tyvars {
                write!(buf, " {tv}").ok();
            }
            write!(buf, " = {ctor} ").ok();
            render_type_expr(target, buf);
            Ok(())
        }
        Decl::Class {
            name,
            var,
            supers,
            methods,
            ..
        } => {
            write!(buf, "{pad}class ").ok();
            // A superclass context renders in the same shape the parser reads
            // back: `(C1 a, C2 a) =>`.
            if !supers.is_empty() {
                write!(buf, "(").ok();
                for (i, (c, v)) in supers.iter().enumerate() {
                    if i > 0 {
                        write!(buf, ", ").ok();
                    }
                    write!(buf, "{c} {v}").ok();
                }
                write!(buf, ") => ").ok();
            }
            write!(buf, "{name} {var} where {{ ").ok();
            for (mname, sig) in methods {
                render_decl_name(mname, buf);
                // Haskell 2010 §4.3.1: a class method signature is `::`. The
                // renderer emitted `:` — the same non-standard spelling the
                // parser used to accept — so a ROUND-TRIPPED program no longer
                // parsed (measured: "method `f` has no signature").
                write!(buf, " :: ").ok();
                render_type_expr(sig, buf);
                write!(buf, "; ").ok();
            }
            write!(buf, "}}").ok();
            Ok(())
        }
        Decl::Instance {
            class,
            head,
            method_bodies,
            ..
        } => {
            write!(buf, "{pad}instance {class} ").ok();
            // An applied head (`Kleisli m`, `Tuple2 Int Int`) must be
            // parenthesized to re-parse; a bare head is written as-is.
            if matches!(head, TypeExpr::TApp(..)) {
                write!(buf, "(").ok();
                render_type_key_into(head, buf);
                write!(buf, ")").ok();
            } else {
                render_type_key_into(head, buf);
            }
            write!(buf, " where {{ ").ok();
            for (mname, body) in method_bodies {
                render_decl_name(mname, buf);
                // The parameters are the body's leading λ-nest, so they are read
                // off it rather than from a second list beside it.
                let (params, inner) = crate::types::ty::peel_lambda_nest(usize::MAX, body);
                for p in params {
                    write!(buf, " {}", p.name).ok();
                }
                write!(buf, " = ").ok();
                render_expr(inner, buf, 0)?;
                write!(buf, "; ").ok();
            }
            write!(buf, "}}").ok();
            Ok(())
        }
        Decl::Foreign {
            name, sig, body, ..
        } => {
            write!(buf, r"{pad}foreign ").ok();
            let symbol = body.symbol();
            if symbol != name {
                write!(buf, "{:?} ", symbol).ok();
            }
            write!(buf, "{name}: ").ok();
            render_type_expr(sig, buf);
            write!(buf, ";").ok();
            Ok(())
        }
        // The parser's intermediate equation forms never survive
        // [`crate::desugar`], which runs before this renderer in every
        // pipeline. Rendering them anyway keeps the error local to the
        // renderer rather than panicking on an unreachable arm.
        Decl::Equations { .. } | Decl::Signature { .. } => Err(CompileError::Unsupported(
            "a program reached the renderer before its equation surface was desugared".into(),
        )),
    }
}

/// Render an optional `where { … }` clause. The braces keep the clause on one
/// visual block and round-trip through the parser's brace form of
/// `parse_where_block`.
fn render_where(
    where_decls: &[Decl],
    buf: &mut String,
    indent: usize,
    pad: &str,
) -> Result<(), CompileError> {
    if where_decls.is_empty() {
        return Ok(());
    }
    writeln!(buf, " where {{").ok();
    for wd in where_decls {
        render_decl(wd, buf, indent + 4)?;
        writeln!(buf, ";").ok();
    }
    write!(buf, "{pad}}}").ok();
    Ok(())
}

/// Render a type expression in a declaration (name, application, function
/// type, or capacity literal).
fn render_type_expr(t: &TypeExpr, buf: &mut String) {
    match t {
        TypeExpr::TName(n) => {
            write!(buf, "{n}").ok();
        }
        TypeExpr::TApp(head, args) => {
            if render_builtin_type_sugar(head, args, buf, &mut render_type_arg) {
                return;
            }
            write!(buf, "{head}").ok();
            for a in args {
                write!(buf, " ").ok();
                render_type_arg(a, buf);
            }
        }
        TypeExpr::TFunc(args, ret) => {
            write!(buf, "(").ok();
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    write!(buf, " -> ").ok();
                }
                render_type_arg(a, buf);
            }
            write!(buf, " -> ").ok();
            render_type_expr(ret, buf);
            write!(buf, ")").ok();
        }
        TypeExpr::TForall(vars, inner) => {
            write!(buf, "forall").ok();
            for v in vars {
                write!(buf, " {v}").ok();
            }
            write!(buf, ". ").ok();
            render_type_expr(inner, buf);
        }
        TypeExpr::TConstrained(constraints, inner) => {
            // Haskell 2010: a single constraint stands bare, two or more must be
            // parenthesized and comma-separated to re-parse.
            if constraints.len() == 1 {
                let (class, var) = &constraints[0];
                write!(buf, "{class} {var}").ok();
            } else {
                write!(buf, "(").ok();
                for (i, (class, var)) in constraints.iter().enumerate() {
                    if i > 0 {
                        write!(buf, ", ").ok();
                    }
                    write!(buf, "{class} {var}").ok();
                }
                write!(buf, ")").ok();
            }
            write!(buf, " => ").ok();
            render_type_expr(inner, buf);
        }
        TypeExpr::TUnboxedTuple1(a) => {
            write!(buf, "(# ").ok();
            render_type_expr(a, buf);
            write!(buf, " #)").ok();
        }
        TypeExpr::TUnboxedTuple2(a, b) => {
            write!(buf, "(# ").ok();
            render_type_expr(a, buf);
            write!(buf, ", ").ok();
            render_type_expr(b, buf);
            write!(buf, " #)").ok();
        }
        TypeExpr::TUnboxedTuple3(a, b, c) => {
            write!(buf, "(# ").ok();
            render_type_expr(a, buf);
            write!(buf, ", ").ok();
            render_type_expr(b, buf);
            write!(buf, ", ").ok();
            render_type_expr(c, buf);
            write!(buf, " #)").ok();
        }
    }
}

/// Write the built-in list or tuple constructor in its SOURCE spelling —
/// `[Int]` for `List Int`, `(a, b)` for `Tuple2 a b` — and report whether it did.
///
/// Haskell 2010 §3.7 spells these two constructors with bracket/comma syntax;
/// the parser desugars that syntax to the nominal application
/// (`TApp(crate::types::ty::LIST_TY, [t])`, `TApp("Tuple2", [a, b])`), so printing the nominal form
/// back would show a spelling nobody writes. A PARTIALLY applied constructor
/// (`Tuple2 a`, `List`) has no source spelling and returns `false`, keeping the
/// nominal form the diag must still be able to name.
fn render_builtin_type_sugar(
    head: &str,
    args: &[TypeExpr],
    buf: &mut String,
    render_arg: &mut dyn FnMut(&TypeExpr, &mut String),
) -> bool {
    match (head, args) {
        (crate::types::ty::LIST_TY, [elem]) => {
            buf.push('[');
            render_arg(elem, buf);
            buf.push(']');
            true
        }
        ("Tuple2", [first, second]) => {
            buf.push('(');
            render_arg(first, buf);
            buf.push_str(", ");
            render_arg(second, buf);
            buf.push(')');
            true
        }
        _ => false,
    }
}

/// Render a type expression in argument position: a `forall` binder must be
/// parenthesized so it does not absorb a following arrow chain on re-parse
/// (`(forall b. a) -> a` must not re-read as `forall b. (a -> a)`).
///
/// A `TConstrained` context is unreachable here today: the parser only builds
/// one at the ROOT of a `::` signature, never inside an argument. Should a later
/// task admit one, it needs its own parenthesization here (a bare `C v => T`
/// would otherwise absorb the enclosing arrow chain and not re-parse).
fn render_type_arg(t: &TypeExpr, buf: &mut String) {
    if matches!(t, TypeExpr::TForall(..)) {
        write!(buf, "(").ok();
        render_type_expr(t, buf);
        write!(buf, ")").ok();
    } else {
        render_type_expr(t, buf);
    }
}

/// Canonical single-line spelling of a type, used as an instance-registry key:
/// `Tuple2 Int (Tuple2 Int Int)`. Unlike [`render_type_expr`], a nested
/// application is parenthesized so the spelling is unambiguous (a flat
/// `Tuple2 Int Tuple2 Int Int` would not re-parse to the same tree).
///
/// This is deliberately NOT the source spelling: it must agree byte for byte
/// with [`crate::types::ty::value_type_key`] (dispatch keys a selector's value
/// type that way), so it keeps the nominal `Tuple2`/`List` names. Diagnostics
/// that quote what a user wrote go through [`render_type_spelling`].
pub(crate) fn render_type_key(t: &TypeExpr) -> String {
    let mut buf = String::new();
    render_type_key_into(t, &mut buf);
    buf
}

/// The SOURCE spelling of a type expression for diagnostics: the built-in list
/// and tuple applications read back as `[t]` / `(a, b)`, exactly as a program
/// writes them (Haskell 2010 §3.7). A partially applied constructor keeps its
/// nominal name (`Tuple2 Int`, `List`) — those have no sugar spelling.
pub(crate) fn render_type_spelling(t: &TypeExpr) -> String {
    let mut buf = String::new();
    render_type_spelling_into(t, &mut buf);
    buf
}

fn render_type_spelling_into(t: &TypeExpr, buf: &mut String) {
    render_type_into(t, buf, Spelling::Source);
}

/// Whether a `TApp` is written with the built-in list/tuple syntax.
fn is_builtin_type_sugar(t: &TypeExpr) -> bool {
    matches!(
        t,
        TypeExpr::TApp(head, args)
            if matches!((head.as_str(), args.len()), (crate::types::ty::LIST_TY, 1) | ("Tuple2", 2))
    )
}

fn render_type_key_into(t: &TypeExpr, buf: &mut String) {
    render_type_into(t, buf, Spelling::Nominal);
}

/// Which spelling a single-line type renderer produces.
#[derive(Clone, Copy, PartialEq)]
enum Spelling {
    /// Nominal constructor application: `Tuple2 Int (List Int)`, `(a, b)`-free.
    /// The instance-registry key; must agree with
    /// [`crate::types::ty::value_type_key`].
    Nominal,
    /// Haskell 2010 source syntax: `(Int, [Int])`.
    Source,
}

/// Render a type on ONE line, parenthesizing a nested application so the
/// spelling is unambiguous and re-parses to the same tree.
fn render_type_into(t: &TypeExpr, buf: &mut String, spelling: Spelling) {
    match t {
        TypeExpr::TName(n) => buf.push_str(n),
        TypeExpr::TApp(head, args) => {
            if spelling == Spelling::Source
                && render_builtin_type_sugar(head, args, buf, &mut |a, b| {
                    render_type_into(a, b, spelling)
                })
            {
                return;
            }
            buf.push_str(head);
            for a in args {
                buf.push(' ');
                // A nested application must be parenthesized to stay
                // unambiguous — except a sugar form, which already carries its
                // own brackets/parens.
                let nested = match spelling {
                    // The registry key parenthesizes every non-name argument,
                    // so a key is unambiguous whatever the argument's shape.
                    Spelling::Nominal => !matches!(a, TypeExpr::TName(_)),
                    Spelling::Source => {
                        matches!(a, TypeExpr::TApp(..)) && !is_builtin_type_sugar(a)
                    }
                };
                if nested {
                    buf.push('(');
                }
                render_type_into(a, buf, spelling);
                if nested {
                    buf.push(')');
                }
            }
        }
        // Function types and binders render identically in both spellings;
        // [`render_type_expr`] already parenthesizes them for re-parsing.
        other => render_type_expr(other, buf),
    }
}

fn render_expr(expr: &Expr, buf: &mut String, outer_bp: u8) -> Result<(), CompileError> {
    match expr {
        // `do` never reaches this pass: the desugaring pass eliminates it. The
        // arm is unreachable-by-construction and says so rather than silently
        // treating a block as something else.
        Expr::Do { .. } => Err(CompileError::Unsupported(
            "`do` must be desugared before this pass".to_string(),
        )),
        Expr::NumericLit(crate::ast::NumericLit::Integer(v), _) => {
            write!(buf, "{v}").ok();
            Ok(())
        }
        Expr::Void(_) => {
            write!(buf, "()").ok();
            Ok(())
        }
        // A fractional literal re-emits its SOURCE spelling, so `1e3` stays
        // `1e3` and `1.00` stays `1.00` instead of folding to a canonical
        // `f64` print. The exact value is not consulted: the text is part of
        // the node precisely so the round-trip is faithful.
        Expr::NumericLit(crate::ast::NumericLit::Fractional(_, text), _) => {
            write!(buf, "{text}").ok();
            Ok(())
        }
        Expr::Ch(c, _) => {
            // A char literal is written with single quotes and its escapes.
            write!(
                buf,
                "'{}'",
                match c {
                    '\n' => "\\n".to_string(),
                    '\t' => "\\t".to_string(),
                    '\r' => "\\r".to_string(),
                    '\\' => "\\\\".to_string(),
                    '\'' => "\\'".to_string(),
                    other => other.to_string(),
                }
            )
            .ok();
            Ok(())
        }
        Expr::Ref(name, _, _) => {
            render_ref_name(name, buf);
            Ok(())
        }
        Expr::Apply { .. } => {
            // The whole SPINE, read in written order. A node carries one
            // argument (Haskell 2010 §4.3.3), so `f a b` is two nodes and the
            // source form is what this renderer prints — never `(f a) b`.
            let (head, spine) = expr.flatten_apply();
            // A two-operand operator application — the curried chain the parser
            // builds for the written infix spelling and for `(+) a b` inside an
            // application argument (`(((+) a) b)`) — renders INFIX. There is ONE
            // AST for both spellings (Haskell 2010 §3.4; System FC has no
            // operator node), so one renderer covers it.
            // A LIST LITERAL IS CHECKED FIRST FOR `:`. The generic infix arm
            // below also knows `:`, and it would print `1.0 : ([])` — the
            // operator spelling, not the literal the reader wrote. A spine that
            // bottoms out at `[]` IS a literal (§4.1.3), so it is rendered as
            // one before the infix rule can claim it.
            if let (Expr::Ref(name, _, _), [elem, tail]) = (head, spine.as_slice()) {
                if name.as_str() == ":" {
                    if let Some(elems) = cons_chain_elements(elem, tail) {
                        write!(buf, "[").ok();
                        for (i, e) in elems.iter().enumerate() {
                            if i > 0 {
                                write!(buf, ", ").ok();
                            }
                            render_expr(e, buf, 0)?;
                        }
                        write!(buf, "]").ok();
                        return Ok(());
                    }
                }
            }
            if let (Expr::Ref(name, _, _), [lhs, rhs]) = (head, spine.as_slice()) {
                if let Some(info) = infix_spelling(name) {
                    return render_bin(lhs, rhs, buf, outer_bp, info);
                }
            }
            // A NAMED callee renders bare; any other expression is
            // parenthesized so the round-trip re-parses to the same node.
            match head {
                Expr::Ref(name, _, _) => render_callee_name(name, buf),
                other => {
                    write!(buf, "(").ok();
                    render_expr(other, buf, 0)?;
                    write!(buf, ")").ok();
                }
            }
            for a in spine {
                write!(buf, " ").ok();
                render_expr(a, buf, 20)?; // application args are tight
            }
            Ok(())
        }
        Expr::Neg(inner, _) => {
            write!(buf, "-").ok();
            render_expr(inner, buf, 15)?;
            Ok(())
        }
        Expr::Annot { expr, ty, .. } => {
            // `e :: t` (Haskell 2010 §3.12). Two parenthesization concerns:
            //
            // 1. The annotated side of `exp :: type` must be an `infixexp`, so
            //    a full-`exp` form (a lambda, `let`, `if`, `case`, or another
            //    annotation) needs parentheses or the annotation would bind
            //    into that form's body instead (`\x -> x :: Int` is
            //    `\x -> (x :: Int)`).
            // 2. The annotation itself lives at `exp` level, looser than every
            //    operator, so an operator context must parenthesize it — an
            //    unparenthesized `x + y :: Int` re-parses as `(x + y) :: Int`.
            let inner_parens = annot_operand_needs_parens(expr);
            let outer_parens = outer_bp > 0;
            if outer_parens {
                write!(buf, "(").ok();
            }
            if inner_parens {
                write!(buf, "(").ok();
            }
            render_expr(expr, buf, 0)?;
            if inner_parens {
                write!(buf, ")").ok();
            }
            write!(buf, " :: ").ok();
            render_type_expr(ty, buf);
            if outer_parens {
                write!(buf, ")").ok();
            }
            Ok(())
        }
        Expr::Let { decls, body, .. } => {
            write!(buf, "let ").ok();
            if decls.len() > 1 {
                write!(buf, "{{ ").ok();
                for d in decls {
                    render_decl(d, buf, 0)?;
                    write!(buf, "; ").ok();
                }
                write!(buf, "}} in ").ok();
            } else {
                for d in decls {
                    render_decl(d, buf, 0)?;
                }
                write!(buf, " in ").ok();
            }
            render_expr(body, buf, 0)?;
            Ok(())
        }
        Expr::Ctor { ctor, fields, .. } => {
            // The constructor is part of the node, so it must be printed: a
            // bare `{ … }` does not re-parse (Haskell 2010 §3.15).
            //
            // A POSITIONAL construction prints positionally — `P 1 2`, not
            // `P { 1, 2 }` — because that is the form it was written in and the
            // form the parser reads back.
            if fields.iter().all(|(n, _)| n.is_none()) {
                write!(buf, "{ctor}").ok();
                for (_, val) in fields.iter() {
                    write!(buf, " ").ok();
                    render_expr(val, buf, 1)?;
                }
                return Ok(());
            }
            write!(buf, "{ctor} {{ ").ok();
            for (i, (name, val)) in fields.iter().enumerate() {
                if i > 0 {
                    write!(buf, ", ").ok();
                }
                // Haskell 2010 §3.15: a record CONSTRUCTION binds a value with
                // `=`. Printing `:` produced a program that did not re-parse.
                if let Some(name) = name {
                    write!(buf, "{name} = ").ok();
                }
                render_expr(val, buf, 0)?;
            }
            write!(buf, " }}").ok();
            Ok(())
        }
        Expr::ActorParam { name, default, .. } => {
            write!(buf, "?{name}").ok();
            if let Some(d) = default {
                write!(buf, "=").ok();
                render_expr(d, buf, 0)?;
            }
            Ok(())
        }
        Expr::FieldProject { record, field, .. } => {
            render_expr(record, buf, 20)?;
            write!(buf, ".{field}").ok();
            Ok(())
        }
        Expr::FieldUpdate {
            record,
            field,
            value,
            ..
        } => {
            render_expr(record, buf, 20)?;
            write!(buf, ".{field} := ").ok();
            render_expr(value, buf, 0)?;
            Ok(())
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            write!(buf, "case ").ok();
            render_expr(scrutinee, buf, 0)?;
            write!(buf, " of {{ ").ok();
            for arm in arms {
                render_pattern(&arm.pattern, buf);
                for (gs, body) in &arm.guards {
                    // An alternative with NO guard (`pattern -> body`) renders
                    // without a `| guard` prefix; a written guard — even one
                    // that happens to be `True` — renders explicitly.
                    if gs.is_empty() {
                        write!(buf, " -> ").ok();
                    } else {
                        write!(buf, " | ").ok();
                        for (i, g) in gs.iter().enumerate() {
                            if i > 0 {
                                write!(buf, ", ").ok();
                            }
                            match g {
                                crate::ast::Guard::Bool(e) => render_expr(e, buf, 0)?,
                                crate::ast::Guard::Pat(p, e) => {
                                    render_pattern(p, buf);
                                    write!(buf, " <- ").ok();
                                    render_expr(e, buf, 0)?;
                                }
                                crate::ast::Guard::Let(ds) => {
                                    write!(buf, "let {{ ").ok();
                                    for d in ds {
                                        render_decl(d, buf, 0)?;
                                        write!(buf, "; ").ok();
                                    }
                                    write!(buf, "}}").ok();
                                }
                            }
                        }
                        write!(buf, " -> ").ok();
                    }
                    render_expr(body, buf, 0)?;
                }
                write!(buf, "; ").ok();
            }
            write!(buf, "}}").ok();
            Ok(())
        }
        Expr::Lambda { param, body, .. } => {
            write!(buf, "\\").ok();
            write!(buf, "{}{}", if param.bang { "!" } else { "" }, param.name).ok();
            write!(buf, " -> ").ok();
            render_expr(body, buf, 0)?;
            Ok(())
        }
    }
}

/// Render a binary node with parenthesization based on its binding power.
fn render_bin(
    lhs: &Expr,
    rhs: &Expr,
    buf: &mut String,
    outer_bp: u8,
    (prec, l_bp, r_bp, sym): (u8, u8, u8, &str),
) -> Result<(), CompileError> {
    if outer_bp > prec {
        write!(buf, "(").ok();
    }
    render_expr(lhs, buf, l_bp)?;
    write!(buf, " {sym} ").ok();
    render_expr(rhs, buf, r_bp)?;
    if outer_bp > prec {
        write!(buf, ")").ok();
    }
    Ok(())
}

/// The elements of a `cons` spine, or `None` when it is not one.
///
/// The parser desugars `[a, b]` to `cons a (cons b [])`, so a list value has no
/// literal node to render. This walks that shape back so the source form
/// survives a round trip. A spine that does not END at `[]` is not a list
/// literal — `cons x xs` over a computed tail — and answers `None`, which lets
/// the caller print the ordinary application instead.
fn cons_chain_elements<'a>(first: &'a Expr, tail: &'a Expr) -> Option<Vec<&'a Expr>> {
    let mut out = vec![first];
    let mut cur = tail;
    loop {
        match cur {
            Expr::Ref(n, _, _) if n.as_str() == crate::types::ty::LIST_TY => return Some(out),
            Expr::Apply { callee, arg, .. } => match callee.as_ref() {
                Expr::Apply {
                    callee: head,
                    arg: elem,
                    ..
                } if matches!(head.as_ref(), Expr::Ref(n, _, _) if n.as_str() == ":") => {
                    out.push(elem);
                    cur = arg;
                }
                _ => return None,
            },
            _ => return None,
        }
    }
}

/// The infix spelling and binding powers `(prec, l_bp, r_bp, symbol)` of an
/// application NAME that denotes an infix operator, or `None` for every other
/// function.
///
/// THE FIXITY COMES FROM THE ONE TABLE (`crate::fixity`), the same one the
/// parser reads. A second hand-written table here could drift from the parser's
/// and then a program would render into text that re-parses to a DIFFERENT
/// tree — exactly the class of bug a round-trip test exists to catch.
///
/// `None` means "not an operator": `crate::fixity::fixity_of` answers for every
/// spelling (its default is `infixl 9`), so this function decides by asking
/// whether the name really is a symbol run.
/// The node's own binding power on the scale [`crate::fixity::Fixity::binding_powers`]
/// uses: the LOWER of the pair, i.e. the value a parent compares against.
///
/// This is §4.4.2's precedence scaled by two (`2p+1`), NOT the raw digit: the
/// raw digit (0–9) is below `outer_bp = 20` for every level, so an application
/// argument and a binary operand would both look "looser than me" and neither
/// would ever be parenthesized.
const fn l_bp_of(f: crate::fixity::Fixity) -> u8 {
    // The pair's lower bound MINUS ONE. The scaling is `2p+1` (non-assoc,
    // right) or `2p+2` (left), and a node's own level must sit BELOW both so
    // that `outer_bp > prec` fires for an application argument (`outer_bp` 20)
    // and for a tighter operator. Using the pair's lower bound made `prec` 20
    // for a level-9 `infixl` operator, so `20 > 20` was false and
    // `write (Just (x %% y))` lost its parentheses.
    f.binding_powers().0.saturating_sub(1)
}

fn infix_spelling<'a>(name: &'a str) -> Option<(u8, u8, u8, &'a str)> {
    if name.is_empty() || !name.bytes().all(crate::lexer::is_symbol_byte_pub) {
        return None;
    }
    // A name made only of symbols is an operator. `.` is special-cased by the
    // caller (projection vs composition), and `:` is the list constructor.
    let f = crate::fixity::fixity_of(name);
    let (l, r) = f.binding_powers();
    // The node's OWN level, on the same scale as the Pratt pair: it is the
    // pair's LOWER bound for every associativity, so an application argument
    // (rendered at `outer_bp = 20`) sees `20 > prec` and is parenthesized —
    // which is what keeps `(1.0 %% 2.0)` inside a call. MEASURED: using the
    // upper bound made `write (Just (show (1.0 %% 2.0)))` render as
    // `write Just show 1.0 %% 2.0`, which does not re-parse.
    let prec = l_bp_of(f);
    Some((prec, l, r, name))
}

/// Whether the expression on the LEFT of `::` needs parentheses to stay a
/// single `infixexp` (Haskell 2010 §3.12: `exp → infixexp :: [context =>] type`).
///
/// A lambda, `let`, `if`, `case`, or nested annotation is a full `exp`, not an
/// `infixexp`; rendered bare it would swallow the annotation into its own body
/// or tail (`\x -> x :: Int` annotates the lambda's BODY, not the lambda).
/// Every other form — literals, references, applications, operators — is an
/// `infixexp` already.
fn annot_operand_needs_parens(e: &Expr) -> bool {
    matches!(
        e,
        Expr::Lambda { .. } | Expr::Let { .. } | Expr::Match { .. } | Expr::Annot { .. }
    )
}

fn render_pattern(p: &Pattern, buf: &mut String) {
    match p {
        Pattern::Wild => {
            write!(buf, "_").ok();
        }
        Pattern::Var(n) => {
            write!(buf, "{n}").ok();
        }
        Pattern::NumericLit(crate::ast::NumericLit::Integer(v)) => {
            write!(buf, "{v}").ok();
        }
        Pattern::NumericLit(crate::ast::NumericLit::Fractional(_, text)) => {
            write!(buf, "{text}").ok();
        }
        Pattern::CharLit(c) => {
            write!(buf, "'{c}'").ok();
        }
        Pattern::StrLit(s) => {
            write!(
                buf,
                "\"{}\"",
                s.chars()
                    .flat_map(|c| c.escape_default())
                    .collect::<String>()
            )
            .ok();
        }
        Pattern::Ctor(n, _, args) => {
            write!(buf, "{n}").ok();
            for a in args {
                write!(buf, " ").ok();
                render_pattern_nested(a, buf);
            }
        }
        Pattern::Record(ctor, _, fields) => {
            write!(buf, "{ctor} {{").ok();
            for (i, (f, p)) in fields.iter().enumerate() {
                if i > 0 {
                    write!(buf, ", ").ok();
                }
                write!(buf, "{f} = ").ok();
                render_pattern(p, buf);
            }
            write!(buf, "}}").ok();
        }
        Pattern::As(name, inner) => {
            write!(buf, "{name}@").ok();
            render_pattern_nested(inner, buf);
        }
        Pattern::Irrefutable(inner) => {
            write!(buf, "~").ok();
            render_pattern_nested(inner, buf);
        }
        Pattern::Bang(inner) => {
            write!(buf, "!").ok();
            render_pattern_nested(inner, buf);
        }
        Pattern::UnboxedTuple1(a) => {
            write!(buf, "(# ").ok();
            render_pattern(a, buf);
            write!(buf, " #)").ok();
        }
        Pattern::UnboxedTuple2(a, b) => {
            write!(buf, "(# ").ok();
            render_pattern(a, buf);
            write!(buf, ", ").ok();
            render_pattern(b, buf);
            write!(buf, " #)").ok();
        }
        Pattern::UnboxedTuple3(a, b, c) => {
            write!(buf, "(# ").ok();
            render_pattern(a, buf);
            write!(buf, ", ").ok();
            render_pattern(b, buf);
            write!(buf, ", ").ok();
            render_pattern(c, buf);
            write!(buf, " #)").ok();
        }
    }
}

/// Render a subpattern in constructor-argument position. A nested `Ctor` with
/// arguments is parenthesized (`Just (Left y) 1`) so the inner constructor
/// cannot swallow its sibling arguments on re-parse: the unparenthesized
/// `Just Left y 1` would re-parse as `Just (Left y 1)`, silently changing the
/// match. A bang marker in front of such a constructor is parenthesized with
/// the constructor application, marker inside the parens (`Just (!(Left y)) 1`),
/// because an unparenthesized `Just !Left y` would attach the bang to the whole
/// `Left` application at re-parse.
fn render_pattern_nested(p: &Pattern, buf: &mut String) {
    if let Pattern::Ctor(_, _, args) = p.strip_bang() {
        if !args.is_empty() {
            write!(buf, "(").ok();
            render_pattern(p, buf);
            write!(buf, ")").ok();
            return;
        }
    }
    render_pattern(p, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Decl;
    use crate::error::Span;

    fn span() -> Span {
        Span::new(0, 0)
    }

    /// A fractional literal for `text`, carrying the exact value its digits
    /// spell and the source spelling the renderer reproduces.
    fn fl(text: &str) -> Expr {
        Expr::NumericLit(
            crate::ast::NumericLit::Fractional(
                Box::new(crate::lexer::decimal_rational(text).unwrap()),
                text.to_string(),
            ),
            span(),
        )
    }

    #[test]
    fn render_simple_apply() {
        let prog = Module {
            module: None,
            exports: None,
            export_members: Vec::new(),
            imports: Vec::new(),
            mode: Mode::Realtime,
            mode_explicit: false,
            decls: vec![Decl::Eval {
                module: crate::types::ty::ModuleId::default(),
                name: "main".into(),
                body: Expr::apply_chain(
                    "sine",
                    vec![fl("440.0"), fl("0.5")],
                    crate::types::ty::ModuleId::default(),
                    span(),
                ),
                span: span(),
                where_decls: vec![],
                sig: None,
                bang: false,
                wrote_params: false,
            }],
        };
        let dsl = render(&prog).unwrap();
        assert_eq!(dsl, "main = sine 440.0 0.5");
    }

    #[test]
    fn render_apply() {
        let prog = Module {
            module: None,
            exports: None,
            export_members: Vec::new(),
            imports: Vec::new(),
            mode: Mode::Realtime,
            mode_explicit: false,
            decls: vec![Decl::Eval {
                module: crate::types::ty::ModuleId::default(),
                name: "main".into(),
                body: Expr::apply_chain(
                    "lowpass",
                    vec![fl("1000.0"), fl("0.7")],
                    crate::types::ty::ModuleId::default(),
                    span(),
                ),
                span: span(),
                where_decls: vec![],
                sig: None,
                bang: false,
                wrote_params: false,
            }],
        };
        let dsl = render(&prog).unwrap();
        assert_eq!(dsl, "main = lowpass 1000.0 0.7");
    }

    #[test]
    fn render_with_param() {
        // `main gain = 2.0 * gain` IS `main = \gain -> 2.0 * gain` (Haskell
        // 2010 §4.4.3.1): the parameter lives in the body's leading λ, so that
        // is where the renderer prints it.
        let prog = Module {
            module: None,
            exports: None,
            export_members: Vec::new(),
            imports: Vec::new(),
            mode: Mode::Realtime,
            mode_explicit: false,
            decls: vec![Decl::Eval {
                module: crate::types::ty::ModuleId::default(),
                name: "main".into(),
                body: Expr::Lambda {
                    param: Box::new(crate::ast::Param {
                        name: "gain".into(),
                        span: span(),
                        bang: false,
                    }),
                    body: Box::new(Expr::apply_chain(
                        "*",
                        vec![
                            fl("2.0"),
                            Expr::Ref("gain".into(), crate::types::ty::ModuleId::default(), span()),
                        ],
                        crate::types::ty::ModuleId::default(),
                        span(),
                    )),
                    span: span(),
                },
                span: span(),
                where_decls: vec![],
                sig: None,
                bang: false,
                wrote_params: false,
            }],
        };
        let dsl = render(&prog).unwrap();
        assert_eq!(dsl, "main = \\gain -> 2.0 * gain");
    }

    #[test]
    fn render_lambda() {
        let prog = Module {
            module: None,
            exports: None,
            export_members: Vec::new(),
            imports: Vec::new(),
            mode: Mode::Realtime,
            mode_explicit: false,
            decls: vec![Decl::Eval {
                module: crate::types::ty::ModuleId::default(),
                name: "double".into(),
                body: Expr::Lambda {
                    param: Box::new(crate::ast::Param {
                        name: "x".into(),
                        span: span(),
                        bang: false,
                    }),
                    body: Box::new(Expr::apply_chain(
                        "*",
                        vec![
                            Expr::Ref("x".into(), crate::types::ty::ModuleId::default(), span()),
                            fl("2.0"),
                        ],
                        crate::types::ty::ModuleId::default(),
                        span(),
                    )),
                    span: span(),
                },
                where_decls: vec![],
                span: span(),
                sig: None,
                bang: false,
                wrote_params: false,
            }],
        };
        let dsl = render(&prog).unwrap();
        assert_eq!(dsl, "double = \\x -> x * 2.0");
    }

    /// Render `main` from `src`, re-parse the rendered text, render again, and
    /// assert the two renderings are identical. Comparing render→parse→render
    /// strings sidesteps span differences that a direct AST comparison would
    /// flag after re-parsing.
    fn roundtrip_main(src: &str) -> String {
        let tokens = crate::lexer::tokenize(src).unwrap();
        let program = crate::parser::parse(&tokens, src.as_bytes()).unwrap();
        let main_program = Module {
            module: program.module.clone(),
            exports: None,
            export_members: Vec::new(),
            imports: Vec::new(),
            mode: Mode::Realtime,
            mode_explicit: false,
            decls: vec![program.decl_named("main").unwrap().clone()],
        };
        let first = render(&main_program).unwrap();
        let tokens2 = crate::lexer::tokenize(&first).unwrap();
        let reparsed = crate::parser::parse(&tokens2, first.as_bytes()).unwrap();
        let second = render(&reparsed).unwrap();
        assert_eq!(
            first, second,
            "render → parse → render is not idempotent for: {src}\nfirst: {first}\nsecond: {second}"
        );
        first
    }

    #[test]
    fn render_roundtrip_if_is_the_case_it_denotes() {
        // `if` is SUGAR for a `case` on `Bool` (Haskell 2010 §3.14), removed by
        // the parser, so the renderer has no `if` to print — it prints the
        // `case` the program means. `true` is an alias of the constructor
        // `True` (`data Bool = False | True`), and the canonical spelling is
        // what comes back.
        let dsl = roundtrip_main("main = if true then 1.0 else 2.0;");
        assert_eq!(dsl, "main = case True of { True -> 1.0; False -> 2.0; }");
    }

    #[test]
    fn render_operator_definition_head_is_parenthesized() {
        // `(++) a b = …` — an operator definition head must keep its
        // parentheses, or the rendered source re-parses as an infix expression
        // (or not at all). The `++` prelude definition is the live case.
        let dsl = render_roundtrip_program("(++) a b = __append_list a b;");
        assert!(dsl.starts_with("(++) "), "head lost its parentheses: {dsl}");

        // An operator APPLICATION renders back in INFIX position: `a ++ b` and
        // `(++) a b` are the same AST (`Expr::Apply { name: "++" }`), and the
        // infix spelling is what a reader wrote — a bare `++ a b` would not
        // re-parse at all.
        let infix = render_roundtrip_program("xs = [1.0] ++ [2.0];");
        assert_eq!(
            infix, "xs = [1.0] ++ [2.0]",
            "an operator application must render infix: {infix}"
        );
        // The prefix spelling produces the same AST and therefore the same
        // rendering — the two spellings are one binding (Haskell 2010 §3.4).
        let prefix = render_roundtrip_program("xs = (++) [1.0] [2.0];");
        assert_eq!(prefix, "xs = [1.0] ++ [2.0]", "prefix spelling: {prefix}");
    }

    /// Render the WHOLE program (data/type declarations included), re-parse the
    /// rendered text, render again, and assert idempotence plus that the strict
    /// flag survives.
    fn render_roundtrip_program(src: &str) -> String {
        let tokens = crate::lexer::tokenize(src).unwrap();
        let program = crate::parser::parse(&tokens, src.as_bytes()).unwrap();
        let first = render(&program).unwrap();
        let tokens2 = crate::lexer::tokenize(&first).unwrap();
        let reparsed = crate::parser::parse(&tokens2, first.as_bytes()).unwrap();
        let second = render(&reparsed).unwrap();
        assert_eq!(
            first, second,
            "render → parse → render is not idempotent for: {src}\nfirst: {first}\nsecond: {second}"
        );
        first
    }

    #[test]
    fn render_roundtrip_strict_product_data() {
        let dsl = render_roundtrip_program(
            "data P = P { x :: !Double, y :: Double }; main = P { x = 1.0, y = 2.0 }",
        );
        assert!(
            dsl.contains("!Double"),
            "strict field flag was lost in render: {dsl}"
        );
    }

    #[test]
    fn render_roundtrip_strict_sum_data() {
        let dsl = render_roundtrip_program("data T = C !Int | D Double; main = C 1");
        assert!(
            dsl.contains("!Int"),
            "strict payload flag was lost in render: {dsl}"
        );
    }

    #[test]
    fn render_decl_with_signature() {
        // `Decl::Eval` with a `sig` renders the annotation between the head and
        // the `=`.
        let prog = Module {
            module: None,
            exports: None,
            export_members: Vec::new(),
            imports: Vec::new(),
            mode: Mode::Realtime,
            mode_explicit: false,
            decls: vec![Decl::Eval {
                module: crate::types::ty::ModuleId::default(),
                name: "main".into(),
                body: fl("1.0"),
                where_decls: vec![],
                sig: Some(TypeExpr::TName("Double".into())),
                bang: false,
                wrote_params: false,
                span: span(),
            }],
        };
        assert_eq!(render(&prog).unwrap(), "main :: Double = 1.0");
    }

    #[test]
    fn type_key_spelling_matches_value_type_key() {
        // The instance registry spells an instance head with `render_type_key`
        // and dispatch spells the selector's value type with `value_type_key`.
        // The two must agree byte for byte, or an instance that registers fine
        // silently stops resolving.
        let env = crate::types::ty::TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let nested_in_arg = TypeExpr::TApp(
            "Tuple2".into(),
            vec![
                TypeExpr::TApp(
                    crate::types::ty::LIST_TY.into(),
                    vec![TypeExpr::TName("Int".into())],
                ),
                TypeExpr::TName("Int".into()),
            ],
        );
        let nested_in_arg2 = TypeExpr::TApp(
            "Tuple2".into(),
            vec![
                TypeExpr::TName("Int".into()),
                TypeExpr::TApp(
                    "Tuple2".into(),
                    vec![TypeExpr::TName("Int".into()), TypeExpr::TName("Int".into())],
                ),
            ],
        );
        for te in [&nested_in_arg, &nested_in_arg2] {
            let vty = crate::types::infer::data_field_vty(&env, 4, &[], te);
            assert_eq!(
                render_type_key(te),
                crate::types::ty::value_type_key(&env, &vty).expect("concrete type spells a key"),
                "registry and dispatch must spell {te:?} identically"
            );
        }
        assert_eq!(render_type_key(&nested_in_arg), "Tuple2 ([] Int) Int");
        assert_eq!(
            render_type_key(&nested_in_arg2),
            "Tuple2 Int (Tuple2 Int Int)"
        );
    }

    #[test]
    fn render_roundtrip_def_signature() {
        let dsl = roundtrip_main("main :: Double = 1.0;");
        assert_eq!(dsl, "main :: Double = 1.0");
    }

    #[test]
    fn render_roundtrip_def_signature_forall() {
        // A `forall` signature survives render → parse → render (the `forall`
        // body is parenthesized in argument position so it cannot absorb the
        // arrow chain on re-parse).
        let dsl = roundtrip_main("main :: (forall b. b -> b) = \\x -> x;");
        assert_eq!(dsl, "main :: forall b. (b -> b) = \\x -> x");
    }

    #[test]
    fn render_roundtrip_def_signature_with_where() {
        let dsl = roundtrip_main("main :: Double = g where { g = 1.0; };");
        assert_eq!(dsl, "main :: Double = g where {\n    g = 1.0;\n}");
    }

    #[test]
    fn render_roundtrip_constrained_def_signature() {
        // A single-constraint context renders unparenthesized (`C v => T`) and
        // survives render → parse → render. The built-in list/tuple
        // constructors render in their SOURCE spelling (`[e]`, `(i, i)`), which
        // re-parses to the same `TApp(crate::types::ty::LIST_TY/"Tuple2")` tree.
        let dsl = roundtrip_main("main :: Ix i => (i, i) -> [e] -> Array i e = g;");
        assert_eq!(dsl, "main :: Ix i => ((i, i) -> [e] -> Array i e) = g");
    }

    #[test]
    fn render_roundtrip_multi_constraint_def_signature() {
        // Two or more constraints render as a parenthesized, comma-separated
        // list — the only Haskell 2010 form that re-parses.
        let dsl = roundtrip_main("main :: (Ix i, Ix j) => Double = 1.0;");
        assert_eq!(dsl, "main :: (Ix i, Ix j) => Double = 1.0");
    }

    #[test]
    fn render_roundtrip_foreign_with_external_name() {
        let src =
            "foreign \"sin_impl\" sin : FixedBuffer Double -> FixedBuffer Double;\nmain = 1.0;";
        let tokens = crate::lexer::tokenize(src).unwrap();
        let program = crate::parser::parse(&tokens, src.as_bytes()).unwrap();
        let first = render(&program).unwrap();
        let tokens2 = crate::lexer::tokenize(&first).unwrap();
        let reparsed = crate::parser::parse(&tokens2, first.as_bytes()).unwrap();
        let second = render(&reparsed).unwrap();
        assert_eq!(
            first, second,
            "render → parse → render is not idempotent for: {src}\nfirst: {first}\nsecond: {second}"
        );
        assert!(
            first.contains("\"sin_impl\""),
            "the external name annotation must survive rendering, got: {first}"
        );
    }

    #[test]
    fn render_roundtrip_foreign_decl() {
        // A `foreign` declaration renders a trailing `;` (render.rs
        // Decl::Foreign arm) that the top-level parse loop — not the decl parser
        // — consumes. Full-program round-trip must stay idempotent.
        let src = r"foreign biquad : FixedBuffer Double -> Double -> Double -> Double -> FixedBuffer Double;
main = 1.0;";
        let tokens = crate::lexer::tokenize(src).unwrap();
        let program = crate::parser::parse(&tokens, src.as_bytes()).unwrap();
        let first = render(&program).unwrap();
        let tokens2 = crate::lexer::tokenize(&first).unwrap();
        let reparsed = crate::parser::parse(&tokens2, first.as_bytes()).unwrap();
        let second = render(&reparsed).unwrap();
        assert_eq!(
            first, second,
            "render → parse → render is not idempotent for: {src}\nfirst: {first}\nsecond: {second}"
        );
    }

    #[test]
    fn render_roundtrip_match_bare_ctor_arms() {
        let dsl = roundtrip_main(
            r"data Shape = Circle Double | Rect Double Double; main = case s of { Circle r -> r; Rect w h -> w; };",
        );
        assert_eq!(dsl, r"main = case s of { Circle r -> r; Rect w h -> w; }");
    }

    #[test]
    fn render_roundtrip_match_guarded_arm() {
        let dsl = roundtrip_main(r"main = case n of { n | n > 0 -> 1.0; _ -> 0.0; };");
        assert_eq!(dsl, r"main = case n of { n | n > 0 -> 1.0; _ -> 0.0; }");
    }

    #[test]
    fn render_roundtrip_match_nested_pattern_literal_wildcard() {
        let dsl = roundtrip_main(r"main = case x of { Just (Left y) -> y; 0 -> 0.0; _ -> 1.0; };");
        assert_eq!(
            dsl,
            r"main = case x of { Just (Left y) -> y; 0 -> 0.0; _ -> 1.0; }"
        );
    }

    #[test]
    fn render_roundtrip_match_multi_alternative_guarded_arm() {
        // Guarded first alternative followed by a second guarded alternative:
        // both guards must be rendered (regression for the first alternative
        // being dropped).
        let dsl =
            roundtrip_main(r"main = case n of { n | n > 0 -> 1.0 | n == 1.0 -> 2.0; _ -> 0.0; };");
        assert_eq!(
            dsl,
            r"main = case n of { n | n > 0 -> 1.0 | n == 1.0 -> 2.0; _ -> 0.0; }"
        );
    }

    #[test]
    fn render_roundtrip_match_bare_then_guarded_alternative() {
        // Bare first alternative followed by a guarded alternative.
        let dsl = roundtrip_main(r"main = case n of { n -> 1.0 | n > 0 -> 2.0; _ -> 0.0; };");
        assert_eq!(
            dsl,
            r"main = case n of { n -> 1.0 | n > 0 -> 2.0; _ -> 0.0; }"
        );
    }

    #[test]
    fn render_roundtrip_match_written_true_guard() {
        // A written `true` guard in a non-first position must not be conflated
        // with a bare arm's UNGUARDED alternative (regression: it previously
        // rendered as `n -> 1.0 -> 2.0`). It renders as the constructor it
        // resolved to, `True`.
        let dsl = roundtrip_main(r"main = case n of { n -> 1.0 | true -> 2.0; _ -> 0.0; };");
        assert_eq!(
            dsl,
            r"main = case n of { n -> 1.0 | True -> 2.0; _ -> 0.0; }"
        );
    }

    #[test]
    fn render_roundtrip_match_nested_ctor_with_sibling_arg() {
        // A nested ctor with a sibling argument must be parenthesized so the
        // inner ctor cannot swallow the sibling on re-parse (regression: it
        // previously rendered as `Just Left y 1` and re-parsed as
        // `Just (Left y 1)`).
        let dsl = roundtrip_main(r"main = case x of { Just (Left y) 1 -> y; _ -> 0.0; };");
        assert_eq!(dsl, r"main = case x of { Just (Left y) 1 -> y; _ -> 0.0; }");
    }

    #[test]
    fn render_roundtrip_bang_forms() {
        // Bang markers survive render → parse → render: on parameters, on
        // lambdas, on `let` bindings, and on `case` patterns (including a bang
        // in front of a nested constructor with a sibling argument).
        // `main !x = …` IS `main = \\!x -> …` (Haskell 2010 §4.4.3.1), and the
        // binder is rendered where it lives — in the body's leading λ.
        let dsl = roundtrip_main("main !x = x + 1.0;");
        assert_eq!(dsl, "main = \\!x -> x + 1.0");
        let dsl = roundtrip_main(r"main = \ !x -> x + 1.0;");
        assert_eq!(dsl, r"main = \!x -> x + 1.0");
        let dsl = roundtrip_main("main = let !x = 1.0 in x;");
        assert_eq!(dsl, "main = let !x = 1.0 in x");
        let dsl = roundtrip_main(r"main = case Just 1.0 of { Just !x -> x; Nothing -> 0.0; };");
        assert_eq!(
            dsl,
            r"main = case Just 1.0 of { Just !x -> x; Nothing -> 0.0; }"
        );
        let dsl = roundtrip_main(r"main = case x of { Just !(Left y) 1 -> y; _ -> 0.0; };");
        assert_eq!(
            dsl,
            r"main = case x of { Just (!(Left y)) 1 -> y; _ -> 0.0; }"
        );
    }

    #[test]
    fn render_strict_default_emits_no_pragma() {
        let src = "main = 2.0 * 0.5";
        let tokens = crate::lexer::tokenize(src).unwrap();
        let program = crate::parser::parse(&tokens, src.as_bytes()).unwrap();
        let dsl = render(&program).unwrap();
        assert_eq!(dsl, "main = 2.0 * 0.5");
    }

    #[test]
    fn render_roundtrip_complete_pragma() {
        // A `{-# MODE complete #-}` pragma renders first and survives a
        // parse → render → parse → render round-trip.
        let src = "{-# MODE complete #-}\nmain = 1.0";
        let tokens = crate::lexer::tokenize(src).unwrap();
        let program = crate::parser::parse(&tokens, src.as_bytes()).unwrap();
        let first = render(&program).unwrap();
        assert_eq!(first, "{-# MODE complete #-}\nmain = 1.0");
        let tokens2 = crate::lexer::tokenize(first.as_str()).unwrap();
        let reparsed = crate::parser::parse(&tokens2, first.as_bytes()).unwrap();
        assert_eq!(render(&reparsed).unwrap(), first);
    }
}
