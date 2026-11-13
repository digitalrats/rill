//! β-reduction: inline user-defined function calls after type inference.
//!
//! After this pass, the AST contains no `Apply` nodes targeting named
//! λ-parameter definitions — only builtins, `smooth`, `param`, combinators,
//! and runtime-dispatch `Apply` nodes over closure values (`add2 = adder 2.0`)
//! remain. This simplifies lowering: no Anchor handling in `lower_ref`.

use std::collections::{HashMap, HashSet};

use crate::ast::{Decl, Expr, MatchArm, Module, Pattern};
use crate::mode::Mode;

/// All variable bindings introduced by a pattern (for shadowing-aware
/// substitution).
pub(crate) fn pattern_vars(p: &Pattern) -> Vec<String> {
    let mut out = Vec::new();
    match p {
        Pattern::Var(n) => out.push(n.clone()),
        Pattern::Ctor(_, args) => {
            for a in args {
                out.extend(pattern_vars(a));
            }
        }
        Pattern::Bang(inner) => out.extend(pattern_vars(inner)),
        _ => {}
    }
    out
}

/// The body of a match arm that is usable as a plain `pattern -> body` arm.
/// Returns `Some(body)` when the arm is bare (its single alternative carries no
/// guard), and `None` when the arm is guarded (`pattern | g -> body`) — a
/// guarded body runs only when its guard succeeds at runtime, so it has no
/// statically-usable unguarded form.
pub(crate) fn unguarded_arm_body(arm: &MatchArm) -> Option<&Expr> {
    match arm.guards.as_slice() {
        [(None, body)] => Some(body),
        _ => None,
    }
}

pub(crate) fn substitute(e: &Expr, subst: &HashMap<String, Expr>) -> Expr {
    match e {
        Expr::Ref(name, _) => {
            // CAF references are not inlined during substitution: they pass
            // through unchanged — `reduce_expr` keeps them once the β-reduction
            // completes.
            if let Some(replacement) = subst.get(name) {
                replacement.clone()
            } else {
                e.clone()
            }
        }
        Expr::Neg(inner, span) => Expr::Neg(Box::new(substitute(inner, subst)), *span),
        // Substitution descends through an annotation: the type is erased at
        // lowering, so only the inner expression can contain a binder being
        // replaced. The node itself stays, because inference has not run yet at
        // the point a `let`/`where` binding is inlined.
        Expr::Annot { expr, ty, span } => Expr::Annot {
            expr: Box::new(substitute(expr, subst)),
            ty: ty.clone(),
            span: *span,
        },
        Expr::Apply { callee, args, span } => {
            let reduced_args: Vec<Expr> = args.iter().map(|a| substitute(a, subst)).collect();
            // A parameter applied by name (`f g = g 1.0`) substitutes to a
            // function EXPRESSION in callee position. Keeping the original name
            // would leave the binder dangling — the reduced body called a `g`
            // that no longer exists ("unknown `g` in value lowering"). There is
            // now ONE application node, so the replacement simply becomes its
            // callee; the old two-node form had to branch on which node a name
            // happened to be spelled in, and that branch was itself a place for
            // the two shapes to disagree.
            let new_callee = match callee.as_ref() {
                Expr::Ref(name, _) => match subst.get(name) {
                    Some(replacement) => replacement.clone(),
                    None => Expr::Ref(name.clone(), *span),
                },
                other => substitute(other, subst),
            };
            Expr::Apply {
                callee: Box::new(new_callee),
                args: reduced_args,
                span: *span,
            }
        }
        Expr::FieldProject {
            record,
            field,
            span,
        } => Expr::FieldProject {
            record: Box::new(substitute(record, subst)),
            field: field.clone(),
            span: *span,
        },
        Expr::FieldUpdate {
            record,
            field,
            value,
            span,
        } => Expr::FieldUpdate {
            record: Box::new(substitute(record, subst)),
            field: field.clone(),
            value: Box::new(substitute(value, subst)),
            span: *span,
        },
        Expr::Match {
            scrutinee,
            arms,
            span,
        } => {
            // A match-arm binding shadows an outer name of the same spelling:
            // drop it from the substitution while descending into the arm body.
            let reduced_arms: Vec<MatchArm> = arms
                .iter()
                .map(|arm| {
                    let mut inner = subst.clone();
                    for v in pattern_vars(&arm.pattern) {
                        inner.remove(&v);
                    }
                    MatchArm {
                        pattern: arm.pattern.clone(),
                        guards: arm
                            .guards
                            .iter()
                            .map(|(g, b)| {
                                (
                                    g.as_ref().map(|g| substitute(g, &inner)),
                                    substitute(b, &inner),
                                )
                            })
                            .collect(),
                        span: arm.span,
                    }
                })
                .collect();
            Expr::Match {
                scrutinee: Box::new(substitute(scrutinee, subst)),
                arms: reduced_arms,
                span: *span,
            }
        }
        Expr::If {
            cond,
            then,
            els,
            span,
        } => Expr::If {
            cond: Box::new(substitute(cond, subst)),
            then: Box::new(substitute(then, subst)),
            els: Box::new(substitute(els, subst)),
            span: *span,
        },
        Expr::Lambda { params, body, span } => {
            // A lambda rebinds its parameters inside the body: drop them from
            // the substitution so an outer binding of the same spelling is not
            // inlined into the lambda. Free names substituted before the lambda
            // become by-value captures (correct for the env-snapshot model).
            let mut inner = subst.clone();
            for p in params {
                inner.remove(&p.name);
            }
            Expr::Lambda {
                params: params.clone(),
                body: Box::new(substitute(body, &inner)),
                span: *span,
            }
        }
        Expr::Record(fields, span) => Expr::Record(
            fields
                .iter()
                .map(|(n, e)| (n.clone(), substitute(e, subst)))
                .collect(),
            *span,
        ),
        // A TUPLE literal's components are ordinary expressions, so a β-reduced
        // parameter must reach them. Without this arm the tuple fell through to
        // the catch-all, which CLONES the node unchanged: measured, `f x = (x, x)`
        // inlined to `(x, x)` with `x` still standing, and lowering reported
        // "unknown `x` in value lowering".
        Expr::Tuple(items, span) => Expr::Tuple(
            items.iter().map(|it| substitute(it, subst)).collect(),
            *span,
        ),
        Expr::ListLit(elems, span) => Expr::ListLit(
            elems.iter().map(|el| substitute(el, subst)).collect(),
            *span,
        ),
        Expr::MapLit(entries, span) => Expr::MapLit(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), substitute(v, subst)))
                .collect(),
            *span,
        ),
        // A kernel node has NO NAME, so no substitution entry can reach it —
        // that is the whole point of binding the operation to a node instead of
        // a spelling. Only its arguments are walked (a `kernel` call can appear
        // inside an inlined body, and its own arguments may contain names being
        // substituted).
        Expr::Kernel { kernel, args, span } => Expr::Kernel {
            kernel: *kernel,
            args: args.iter().map(|a| substitute(a, subst)).collect(),
            span: *span,
        },
        Expr::Let { decls, body, span } => {
            // Let bindings shadow outer names inside the body: drop them from
            // the substitution while descending. The decl bodies themselves are
            // substituted with the outer map (they may reference the enclosing
            // function's parameters).
            let mut inner = subst.clone();
            for d in decls {
                inner.remove(d.name());
            }
            Expr::Let {
                decls: decls.iter().map(|d| substitute_decl(d, subst)).collect(),
                body: Box::new(substitute(body, &inner)),
                span: *span,
            }
        }
        _ => e.clone(),
    }
}

/// Substitute inside a definition's body (and its `where` decls), used when
/// descending into a `Let` block.
fn substitute_decl(decl: &Decl, subst: &HashMap<String, Expr>) -> Decl {
    match decl {
        Decl::Eval {
            module,
            name,
            body,
            where_decls,
            sig,
            bang,
            wrote_params,
            span,
        } => Decl::Eval {
            module: *module,
            name: name.clone(),
            body: substitute(body, subst),
            where_decls: where_decls
                .iter()
                .map(|w| substitute_decl(w, subst))
                .collect(),
            sig: sig.clone(),
            bang: *bang,
            wrote_params: *wrote_params,
            span: *span,
        },
        other => other.clone(),
    }
}

fn defs_map(decls: &[Decl]) -> HashMap<String, Decl> {
    decls
        .iter()
        .map(|d| (d.name().to_string(), d.clone()))
        .collect()
}

/// Attach each argument's DECLARED parameter type as an `:: T` annotation,
/// before the argument is substituted into the definition's body.
///
/// β-reduction is type-erasing: after `body[id x := literal]` the literal sits
/// in a position that no longer remembers `f`'s formal was a `Double`, so
/// lowering gives it the default `Int` track — `f 9223372036854775808` then
/// prints the low-64-bit `-9.223372036854776e18` where Haskell prints
/// `9.223372036854776e18`. Complete mode never saw this because it keeps the
/// call on the closure path, which threads the parameter types from inference.
///
/// The annotation is the carrier: `Expr::Annot` is the ONE node that survives
/// both β-reduction and `substitute`, and lowering erases it (Haskell 2010
/// §3.12) while using its type as the literal's `fromInteger` target. Its
/// `TypeExpr` is kept verbatim rather than resolved here — `reduce` has no type
/// environment, and lowering already resolves a name against the registry (so a
/// `type D = Double` alias behaves like `Double`).
///
/// Only LITERAL arguments are annotated. A non-literal argument's type is
/// carried by its own expression, and annotating it would change nothing that
/// the call site's expected type does not already say — keeping the rewrite off
/// every other argument keeps this pass's blast radius to the reported defect.
fn annotate_formal_arg_types(decl: &Decl, args: Vec<Expr>) -> Vec<Expr> {
    let Some(sig) = decl.sig() else {
        return args;
    };
    let formals = sig.arg_types();
    args.into_iter()
        .enumerate()
        .map(|(i, arg)| match formals.get(i) {
            Some(te) if is_integer_literal(&arg) => {
                let span = arg.span();
                Expr::Annot {
                    expr: Box::new(arg),
                    ty: te.clone(),
                    span,
                }
            }
            _ => arg,
        })
        .collect()
}

/// Whether `e` is an integer literal, optionally negated (`-3`).
///
/// Delegates to [`Expr::is_int_literal`], the ONE definition shared with
/// inference's `fromInteger` widening rule — two predicates that disagreed
/// about `Expr::Neg` is how `f 2` was accepted at a `Double` formal while
/// `f (-2)` was rejected at the same formal.
fn is_integer_literal(e: &Expr) -> bool {
    e.is_int_literal()
}

/// Whether `name` resolves to a closure-VALUED definition: a bare `Decl::Eval`
/// whose body is a reference/application chain that produces a closure
/// (`add2 = adder 2.0`). Applying a closure value is a RUNTIME dispatch
/// (`ValueCallFunc`), so such `Apply` nodes must survive reduction — inlining
/// the chain would drop the applied arguments.
///
/// A definition whose body IS a λ-nest (`double = \x -> …`, which is also what
/// `double x = …` parses to — Haskell 2010 §4.4.3.1) is NOT one of these: its
/// application is an ordinary β-reduct and [`reduce_expr`] reduces it through
/// the λ, exactly like a λ literal application.
fn is_closure_def(ctx: &HashMap<String, Decl>, name: &str, seen: &mut HashSet<String>) -> bool {
    if !seen.insert(name.to_string()) {
        return false;
    }
    match ctx.get(name) {
        Some(Decl::Eval { body, .. }) => match body {
            Expr::Ref(next, _) => is_closure_def(ctx, next, seen),
            Expr::Apply { .. } => true,
            _ => false,
        },
        _ => false,
    }
}

/// Whether `decl` is a class-constrained definition (`mk :: Ix i => …`).
///
/// Such a definition has no standalone body: lowering specializes it per CALL
/// SITE, where the argument types solve the class variable. Inlining or
/// β-reducing it here would drop the class dispatch and lower the deferred body
/// against an unsolved variable.
fn is_constrained_decl(decl: &Decl) -> bool {
    decl.sig().is_some_and(|s| s.is_constrained())
}

/// Whether any of `decl`'s parameters is a BANG parameter (`f !x = …`).
///
/// Every parameter lives in the body's leading λ-nest — Haskell 2010 §4.4.3.1:
/// `f !x = e` is `f = \ !x -> e` — so the flags are read from there.
/// Whether `decl`'s own body mentions `decl` (directly or under lambdas).
///
/// Such a definition cannot be β-reduced: substitution would re-create the same
/// call inside the body and any guard that is released between steps lets the
/// expansion restart. Measured (OD-72): `rep g x = cons x (rep g x)` reached
/// through the curried `ApplyExpr` arm expanded forever, and pushing the name
/// onto `reducing` around the recursive `reduce_expr` call did not stop it —
/// the nested call is re-applied by a LATER step after the guard is released.
/// The node count of an expression — the metric the inlining threshold uses.
///
/// Counting NODES (not bytes, not identifiers) is enough because inlining cost
/// is dominated by how much tree the substituted body contributes: every node
/// becomes registers and instructions downstream.
/// Visit every DIRECT sub-expression of `e`, whatever its variant.
///
/// The ONE place that knows the full `Expr` shape for questions phrased as
/// "does this tree mention X". Hand-written `match`es that list a few variants
/// and fall through with `_ => false` silently answer "no" for every variant
/// they forget — that is exactly how `is_self_recursive` came to miss a
/// self-reference inside a `case` arm, which made a small recursive definition
/// look non-recursive and inlined it into an infinite expansion (OD-112). A new
/// `Expr` variant added here fails to compile until it is handled, because the
/// match is exhaustive and has no catch-all.
pub(crate) fn walk_subexprs(e: &Expr, f: &mut impl FnMut(&Expr)) {
    match e {
        // Leaves: no sub-expressions, and listing them explicitly is what makes
        // the match exhaustive without a `_` arm.
        Expr::IntegerLit(..)
        | Expr::FractionalLit(..)
        | Expr::Void(_)
        | Expr::Str(..)
        | Expr::Ref(..) => {}
        Expr::Tuple(items, _) => {
            for it in items {
                f(it);
            }
        }
        Expr::Neg(inner, _) => f(inner),
        Expr::Annot { expr, .. } => f(expr),
        Expr::Lambda { body, .. } => f(body),
        Expr::Apply { callee, args, .. } => {
            f(callee);
            for a in args {
                f(a);
            }
        }
        Expr::Let { decls, body, .. } => {
            for d in decls.iter().filter(|d| !d.is_type_declaration()) {
                f(d.body());
            }
            f(body);
        }
        Expr::Record(fields, _) | Expr::MapLit(fields, _) => {
            for (_, v) in fields {
                f(v);
            }
        }
        Expr::ActorParam { default, .. } => {
            if let Some(d) = default {
                f(d);
            }
        }
        Expr::FieldProject { record, .. } => f(record),
        Expr::FieldUpdate { record, value, .. } => {
            f(record);
            f(value);
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            f(scrutinee);
            for arm in arms {
                for (g, b) in &arm.guards {
                    if let Some(g) = g {
                        f(g);
                    }
                    f(b);
                }
            }
        }
        Expr::If {
            cond, then, els, ..
        } => {
            f(cond);
            f(then);
            f(els);
        }
        Expr::ListLit(elems, _) => {
            for e in elems {
                f(e);
            }
        }
        Expr::Do { stmts, result, .. } => {
            for st in stmts {
                match st {
                    crate::ast::DoStmt::Bind(_, x)
                    | crate::ast::DoStmt::Let(_, x)
                    | crate::ast::DoStmt::Stmt(x) => f(x),
                }
            }
            f(result);
        }
        Expr::Kernel { args, .. } => {
            for a in args {
                f(a);
            }
        }
    }
}

pub(crate) fn expr_nodes(e: &Expr) -> usize {
    match e {
        Expr::Apply { callee, args, .. } => {
            1 + expr_nodes(callee) + args.iter().map(expr_nodes).sum::<usize>()
        }
        Expr::Lambda { body, .. } => 1 + expr_nodes(body),
        Expr::Let { decls, body, .. } => {
            1 + expr_nodes(body)
                + decls
                    .iter()
                    .filter(|d| !d.is_type_declaration())
                    .map(|d| expr_nodes(d.body()))
                    .sum::<usize>()
        }
        Expr::Record(fields, _) => 1 + fields.iter().map(|(_, v)| expr_nodes(v)).sum::<usize>(),
        Expr::MapLit(fields, _) => 1 + fields.iter().map(|(_, v)| expr_nodes(v)).sum::<usize>(),
        Expr::Match {
            scrutinee, arms, ..
        } => {
            1 + expr_nodes(scrutinee)
                + arms
                    .iter()
                    .flat_map(|a| a.guards.iter())
                    .map(|(_, b)| expr_nodes(b))
                    .sum::<usize>()
        }
        Expr::If {
            cond, then, els, ..
        } => 1 + expr_nodes(cond) + expr_nodes(then) + expr_nodes(els),
        Expr::ListLit(elems, _) => 1 + elems.iter().map(expr_nodes).sum::<usize>(),
        Expr::Neg(inner, _) | Expr::Annot { expr: inner, .. } => 1 + expr_nodes(inner),
        Expr::FieldProject { record, .. } => 1 + expr_nodes(record),
        Expr::FieldUpdate { record, value, .. } => 1 + expr_nodes(record) + expr_nodes(value),
        Expr::ActorParam { default, .. } => 1 + default.as_ref().map_or(0, |d| expr_nodes(d)),
        Expr::Do { stmts, result, .. } => 1 + result_node_count(stmts) + expr_nodes(result),
        _ => 1,
    }
}

fn result_node_count(stmts: &[crate::ast::DoStmt]) -> usize {
    stmts
        .iter()
        .map(|st| match st {
            crate::ast::DoStmt::Bind(_, e)
            | crate::ast::DoStmt::Let(_, e)
            | crate::ast::DoStmt::Stmt(e) => expr_nodes(e),
        })
        .sum()
}

/// The largest body, in [`expr_nodes`], that β-reduction may inline.
///
/// GHC bounds inlining by size and depth (`-fmax-inline-*`); without a bound the
/// reducer expands EVERY non-recursive call at EVERY call site. Measured on this
/// tree, that produced 5 fresh fragments per `do` statement (one `write` = 40
/// fragments) because `instance Monad IO`'s `bind` body is a 4-level λ-nest plus
/// two `let`s, re-expanded once per statement.
///
/// **The number**: the Prelude's own bodies measured 1..20 nodes (median well
/// under 10), so a threshold of 16 keeps every small helper inlinable —
/// `otherwise`, the `box*`/`unbox*` pair, `gcd`, `fromIntegral`, the array
/// accessors — while leaving the genuinely structural bodies (`writeArray` 20,
/// `modifyArray` 20, `ixmap` 19) on the closure path. Completion stays correct
/// either way: an un-inlined call is dispatched through its fragment, exactly as
/// `has_bang_param` and the recursion guards already do.
const MAX_INLINE_NODES: usize = 16;

/// Bodies the threshold must NOT block, because the closure path cannot compile
/// them standalone yet (OD-78).
///
/// `apply k x = let u = k.unKleisli in u x` has no self-contained lowering: the
/// callable `u` comes from a record FIELD, so its type is only known once the
/// caller's argument type is substituted in. Measured on this tree: the closure
/// path reports `unknown \`u\` in value lowering`, and without the call the type
/// checker reports `Ambiguous type variable`. That is a PRE-EXISTING gap, which
/// only becomes visible because an over-threshold body would stop being inlined.
///
/// The escape is keyed on exactly the shape the gap needs — a `let` in the body
/// whose right-hand side is a FIELD PROJECTION. Keeping those inlinable costs
/// little while OD-78 is open, and nothing else is exempt.
fn needs_caller_type(decl: &Decl) -> bool {
    fn field_bound_let(e: &Expr) -> bool {
        match e {
            Expr::Let { decls, body, .. } => {
                decls.iter().any(|d| {
                    !d.is_type_declaration() && matches!(d.body(), Expr::FieldProject { .. })
                }) || field_bound_let(body)
            }
            Expr::Apply { callee, args, .. } => {
                field_bound_let(callee) || args.iter().any(field_bound_let)
            }
            Expr::Lambda { body, .. } => field_bound_let(body),
            Expr::If {
                cond, then, els, ..
            } => field_bound_let(cond) || field_bound_let(then) || field_bound_let(els),
            _ => false,
        }
    }
    !decl.is_type_declaration() && field_bound_let(decl.body())
}

/// Whether `decl`'s body is small enough to substitute at a call site.
fn is_inlinable(decl: &Decl) -> bool {
    expr_nodes(decl.body()) <= MAX_INLINE_NODES
}

pub(crate) fn is_self_recursive(decl: &Decl) -> bool {
    let name = decl.name();
    // EVERY sub-expression is walked. The old version listed only `Ref`,
    // `Apply`, `Lambda` and `Let`, so a self-reference inside `case`, `if` or
    // `do` returned `false` — the definition was then classified as NOT
    // self-recursive, got inlined, and expanded into itself forever (measured:
    // a compiler stack overflow on `len xs = case xs of { [] -> 0; (y : ys) ->
    // 1 + len ys }`). The `if` spelling escaped only because it exceeds
    // MAX_INLINE_NODES, which made the defect look `case`-specific.
    fn mentions(e: &Expr, name: &str) -> bool {
        // `walk_subexprs` yields the DIRECT children, so the recursion must be
        // ours: a `case` arm's body sits well below the definition's λ, and
        // visiting only the root's children sees `Match` and never the `Ref`
        // inside it — which is why this returned `false` for every recursive
        // `case` and let the definition be inlined into an infinite expansion.
        let mut found = false;
        walk_subexprs(e, &mut |sub| {
            if !found && (matches!(sub, Expr::Ref(n, _) if n == name) || mentions(sub, name)) {
                found = true;
            }
        });
        found
    }
    mentions(decl.body(), name)
}

pub(crate) fn has_bang_param(decl: &Decl) -> bool {
    let mut body = decl.body();
    while let Expr::Lambda {
        params,
        body: inner,
        ..
    } = body
    {
        if params.iter().any(|p| p.bang) {
            return true;
        }
        body = inner;
    }
    false
}

/// Whether `decl`'s body names any definition in `group` — used to detect a
/// self- or mutually-recursive `let` group, which β-reduction must NOT inline.
fn group_mentions(decl: &Decl, group: &HashSet<&str>) -> bool {
    // The SAME exhaustive walk `is_self_recursive` uses. The hand-written
    // version here listed most variants but still fell through to `_ => false`
    // for `Do` and `Kernel`, so a recursive `let` group whose self-reference sat
    // in a `do` block looked non-recursive and was inlined — the same class of
    // defect OD-112 fixed one function over. One walker, one answer.
    fn walk(e: &Expr, group: &HashSet<&str>) -> bool {
        if matches!(e, Expr::Ref(n, _) if group.contains(n.as_str())) {
            return true;
        }
        let mut found = false;
        walk_subexprs(e, &mut |sub| {
            if !found && walk(sub, group) {
                found = true;
            }
        });
        found
    }
    !decl.is_type_declaration() && walk(decl.body(), group)
}

/// Resolve a unary β-reduct: the (definition name, parameter name, body) of a
/// function-valued callee that can be reduced by substituting one argument.
///
/// A syntactic lambda is reducible; so is a reference to a definition whose
/// body's leading λ is a plain (non-bang) parameter — `f x = e` and
/// `f = \x -> e` are the SAME definition (Haskell 2010 §4.4.3.1), so both are
/// β-reducts. CAFs (shared closed definitions), class-constrained
/// definitions, and non-lambda definitions are not reducible here.
fn unary_reduct<'a>(
    callee: &'a Expr,
    ctx: &'a HashMap<String, Decl>,
    cafs: &HashSet<String>,
) -> Option<(Option<&'a str>, &'a str, &'a Expr)> {
    match callee {
        Expr::Lambda { params, body, .. } if params.len() == 1 && !params[0].bang => {
            Some((None, params[0].name.as_str(), body.as_ref()))
        }
        Expr::Ref(name, _) if !cafs.contains(name) => {
            let decl = ctx.get(name.as_str())?;
            if !decl.is_type_declaration() && !is_constrained_decl(decl) {
                if let Expr::Lambda { params, body, .. } = decl.body() {
                    if params.len() == 1 && !params[0].bang {
                        return Some((Some(name.as_str()), params[0].name.as_str(), body.as_ref()));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn reduce_decl(
    decl: &Decl,
    ctx: &HashMap<String, Decl>,
    cafs: &HashSet<String>,
    reducing: &mut HashSet<String>,
    mode: Mode,
) -> Decl {
    if decl.is_type_declaration() {
        return decl.clone();
    }
    let name = decl.name().to_string();
    let in_reducing = !reducing.insert(name.clone());
    let reduced_body = reduce_expr(decl.body(), ctx, cafs, reducing, mode);
    let reduced_where: Vec<Decl> = decl
        .where_decls()
        .iter()
        .map(|d| reduce_decl(d, ctx, cafs, reducing, mode))
        .collect();
    let result = match decl {
        Decl::Eval {
            module,
            name,
            sig,
            bang,
            span,
            ..
        } => Decl::Eval {
            module: *module,
            name: name.clone(),
            body: reduced_body,
            where_decls: reduced_where,
            sig: sig.clone(),
            bang: *bang,
            span: *span,
            wrote_params: false,
        },
        _ => decl.clone(),
    };
    if !in_reducing {
        reducing.remove(&name);
    }
    result
}

fn reduce_expr(
    e: &Expr,
    ctx: &HashMap<String, Decl>,
    cafs: &HashSet<String>,
    reducing: &mut HashSet<String>,
    mode: Mode,
) -> Expr {
    match e {
        Expr::Ref(name, _) => {
            if cafs.contains(name) {
                // Closed top-level definition (CAF): keep the shared reference so
                // lowering can lift it once instead of duplicating state here.
                e.clone()
            } else if let Some(decl) = ctx.get(name) {
                if !decl.is_type_declaration()
                    && !decl.is_bang()
                    && !is_constrained_decl(decl)
                    && !has_bang_param(decl)
                    && crate::types::infer::leading_lambda_count(decl.body()) == 0
                {
                    // Local binding with arity 0 (its body builds no λ) — inline
                    // the body. A bang binding (`let !x = e`) is NOT inlined: its
                    // force happens at the binding point, which only lowering can
                    // emit. A class-constrained definition is not inlined either:
                    // it is specialized at its call sites, where the class
                    // variable is solved (see `lower::lower_constrained_apply`).
                    // A definition with a bang parameter is not inlined for the
                    // same reason `Expr::Apply` below leaves it alone: the bang
                    // force lives in the body's leading λ, and inlining would
                    // drop the fixity-dispatched call that carries its parameter
                    // types.
                    // A self-referential binding must NOT be inlined: its body
                    // names itself, so substitution expands it into itself
                    // forever and overflows the compiler's stack. This is the
                    // `Ref` half of the same rule `is_self_recursive` applies to
                    // a top-level definition (OD-72) and the `Expr::Let` arm
                    // applies to a group. `reducing` carries the names currently
                    // being inlined, so a re-entry is the cycle.
                    if !reducing.insert(name.clone()) {
                        return e.clone();
                    }
                    let out = reduce_expr(decl.body(), ctx, cafs, reducing, mode);
                    reducing.remove(name);
                    out
                } else {
                    // A function (a body that builds a λ-nest), or a bang
                    // binding — leave as ref
                    e.clone()
                }
            } else {
                e.clone()
            }
        }
        Expr::Apply { callee, args, span } => {
            let reduced_args: Vec<Expr> = args
                .iter()
                .map(|a| reduce_expr(a, ctx, cafs, reducing, mode))
                .collect();
            // ONE application node, so ONE inlining decision. Only a NAMED
            // callee can be a definition; anything else (a projection, a
            // lambda, a call result) is an opaque closure application that
            // β-reduction leaves alone — the runtime dispatches it.
            //
            // This is the merge's whole point: the former `ApplyExpr` arm made
            // the same decision with a SUBSET of these guards (`has_bang_param`
            // and `needs_caller_type` were missing), so a field-bound `let` was
            // inlined on one path and kept on the other.
            // Unary β-reduction: `(\x -> body) v` → `body[x := v]`. A named
            // curried definition reduces the same way — after currying its
            // parameter list is empty and its body is a lambda. A NON-name
            // callee has no definition to peel, so it never gets here.
            if reduced_args.len() == 1 {
                if let Some((decl_name, param, body)) = unary_reduct(callee, ctx, cafs) {
                    // A call to a definition currently on the β-reduction path
                    // is recursion: leave it for lowering to suspend as a lazy
                    // thunk — inlining would recurse forever.
                    let recursive = decl_name.is_some_and(|n| reducing.contains(n));
                    // A SELF-referential definition is recursion even when
                    // `reducing` is empty at this instant: the substituted body
                    // re-creates the call, and since the guard is released
                    // between steps the expansion restarts instead of ending
                    // (OD-72 — measured: `rep g x = cons x (rep g x)` expanded
                    // forever while `reducing` stayed `{__rill_eval}`).
                    let self_recursive =
                        decl_name.is_some_and(|n| ctx.get(n).is_some_and(is_self_recursive));
                    // The SAME inlining guards the named arm applies. This arm
                    // used to omit `has_bang_param` and `needs_caller_type`, so a
                    // bang parameter lost its entry force and a field-bound
                    // `let` lost the caller's expected type — the two arms
                    // disagreeing about one decision.
                    let decl = decl_name.and_then(|n| ctx.get(n));
                    let too_big =
                        decl.is_some_and(|d| !d.is_type_declaration() && !is_inlinable(d));
                    let bang_param = decl.is_some_and(has_bang_param);
                    let needs_type = decl.is_some_and(needs_caller_type);
                    if param != "_"
                        && !recursive
                        && !self_recursive
                        && !too_big
                        && !bang_param
                        && !needs_type
                    {
                        let mut subst = HashMap::new();
                        subst.insert(param.to_string(), reduced_args[0].clone());
                        let inlined =
                            reduce_expr(&substitute(body, &subst), ctx, cafs, reducing, mode);
                        return inlined;
                    }
                }
            }
            // Only a NAMED callee can be a definition to inline. Anything else
            // (a projection, a lambda that the unary reduction above did not
            // consume, a call result) is an opaque closure application the
            // runtime dispatches, so it is left in place.
            let Expr::Ref(name, _) = callee.as_ref() else {
                return Expr::Apply {
                    callee: Box::new(reduce_expr(callee, ctx, cafs, reducing, mode)),
                    args: reduced_args,
                    span: *span,
                };
            };
            // A class-constrained definition keeps its call: the class variable
            // is solved at this call site during lowering, which β-substitutes
            // the body with the parameter bindings in scope.
            if ctx.get(name).is_some_and(is_constrained_decl) {
                return Expr::Apply {
                    callee: callee.clone(),
                    args: reduced_args,
                    span: *span,
                };
            }
            // Closure-valued applications (`add2 = adder 2.0`) are runtime
            // dispatches on closure values: leave the Apply in place so
            // lowering emits a `ValueCallFunc`. β-reducing a closure body would
            // drop the applied arguments.
            if is_closure_def(ctx, name, &mut HashSet::new()) {
                return Expr::Apply {
                    callee: callee.clone(),
                    args: reduced_args,
                    span: *span,
                };
            }
            // Complete mode is lazy by default (no bang patterns): EVERY call
            // to a definition that binds parameters suspends as a thunk —
            // whether the call site is `main` or inside another function.
            // β-reducing here would force the call eagerly, diverging from the
            // lazy semantics and breaking recursion (a call from `main` must
            // behave exactly like a call from any other function). Leave the
            // Apply for lowering to build the closure + `ValueCallLazy`.
            if mode == Mode::Complete
                && ctx
                    .get(name)
                    .is_some_and(|d| !d.is_type_declaration() && d.arity() > 0)
            {
                return Expr::Apply {
                    callee: callee.clone(),
                    args: reduced_args,
                    span: *span,
                };
            }
            if let Some(decl) = ctx.get(name) {
                if decl.is_type_declaration() {
                    // Type declarations aren't signal definitions — keep the
                    // application as-is rather than inlining a sentinel body.
                    Expr::Apply {
                        callee: callee.clone(),
                        args: reduced_args,
                        span: *span,
                    }
                } else if has_bang_param(decl) {
                    // A bang parameter forces its argument on entry. Inlining
                    // the body would drop that force (the argument may be
                    // unused in the body), so the call is left for lowering to
                    // dispatch through the closure fragment — which is also the
                    // only path that knows the definition's parameter types
                    // (a bang parameter keeps its signature type instead of the
                    // scalar default).
                    Expr::Apply {
                        callee: callee.clone(),
                        args: reduced_args,
                        span: *span,
                    }
                } else if reducing.contains(name) {
                    // Recursion (complete mode): a call to a decl currently on
                    // the β-reduction path. Leave the Apply for lowering to
                    // suspend as a lazy thunk — inlining would recurse forever.
                    Expr::Apply {
                        callee: callee.clone(),
                        args: reduced_args,
                        span: *span,
                    }
                } else if !is_inlinable(decl) {
                    // Inlining is BOUNDED, like GHC's `-fmax-inline-*`. A body
                    // past the threshold stays a call: the closure path
                    // dispatches it, and the reducer does not copy the tree into
                    // every call site (measured: an unbounded reducer expanded
                    // `instance Monad IO`'s `bind` once per `do` statement, five
                    // fragments each).
                    Expr::Apply {
                        callee: callee.clone(),
                        args: reduced_args,
                        span: *span,
                    }
                } else if needs_caller_type(decl) {
                    // The body contains a field-bound `let` (`apply k x = let u
                    // = k.unKleisli in u x`). Its projection is typed only by the
                    // CALL SITE's expected type, so inlining it here would
                    // substitute a body whose field has no type to project from —
                    // measured as `cannot resolve method 'return' of 'Monad': the
                    // expected type is not concrete` on the Kleisli arrow tower.
                    // Keep the call; lowering dispatches it with the expectation
                    // in hand.
                    Expr::Apply {
                        callee: callee.clone(),
                        args: reduced_args,
                        span: *span,
                    }
                } else if is_self_recursive(decl) {
                    // A SELF-referential definition can never be inlined: the
                    // substituted body re-creates the very call being reduced,
                    // and the `reducing` guard is released between steps, so the
                    // expansion restarts instead of terminating (OD-72). Leave
                    // the call for lowering, which suspends it as a lazy thunk.
                    Expr::Apply {
                        callee: callee.clone(),
                        args: reduced_args,
                        span: *span,
                    }
                } else {
                    // β-reduce: substitute args for the definition's leading
                    // λ-parameters
                    //
                    // β-reduction DISCARDS the formal parameter's type: after
                    // substituting, `f 9223372036854775808` is a bare literal
                    // in the body, and nothing records that `f`'s formal was a
                    // `Double`, so lowering gives the literal its default `Int`
                    // track (the sign-flipped `-9.223372036854775808e18`).
                    // Complete mode never hit this: it keeps the call on the
                    // closure path, which threads `fn_param_tys`.
                    //
                    // The fix is to carry the declared type WITH the
                    // substituted literal, as an `:: T` annotation. The
                    // annotation is erased at lowering exactly like any other
                    // (Haskell 2010 §3.12), but it is the one node that
                    // survives β-reduction with the `fromInteger` target type
                    // attached — so `lower_value_expected`'s `Expr::Annot` arm
                    // can emit the same constant the un-reduced call site
                    // would.
                    let reduced_args = annotate_formal_arg_types(decl, reduced_args);
                    // Arity is a property of the BODY (Haskell 2010 §4.4.3.1):
                    // `f x y = e` IS `f = \x -> \y -> e`, so the parameters are
                    // the leading λs and β-reduction is substitution through
                    // them. A call with FEWER arguments than the body's λ-nest
                    // is the same reduction performed partially: `(\x -> \y ->
                    // e) a` reduces to `\y -> e[x := a]`, and the remaining λs
                    // stay in the body — exactly Haskell 2010 §4.4.3.1's
                    // currying.
                    let np = reduced_args.len().min(decl.arity());
                    let (decl_params, uncurried) =
                        crate::types::ty::split_curried_params(np, &[], decl.body());
                    let mut subst = HashMap::new();
                    for (idx, p) in decl_params.iter().enumerate() {
                        if p.name != "_" {
                            subst.insert(p.name.clone(), reduced_args[idx].clone());
                        }
                    }
                    let inlined = substitute(&uncurried, &subst);
                    // A func-value call (`f = double; main = f 21.0`) applies
                    // a definition with FEWER λ-params than arguments: the
                    // decl's body is a `Ref` to the referenced definition, and
                    // the leftover arguments must be re-applied to it
                    // (`double 21.0`), not dropped. In v1 func values are
                    // named references only, so the inlined body is always a
                    // `Ref`; any other shape falls back to the pre-fix inline.
                    let wrapped = if reduced_args.len() > np {
                        match inlined {
                            Expr::Ref(inner_name, _) => Expr::Apply {
                                callee: Box::new(Expr::Ref(inner_name, *span)),
                                args: reduced_args[np..].to_vec(),
                                span: *span,
                            },
                            // A nullary func-value decl whose body is not a `Ref`
                            // (a field projection, a lambda, an application
                            // chain): re-apply the leftover arguments to the
                            // inlined callee so they are not dropped
                            // (`let u = k.f in u x`).
                            other => Expr::Apply {
                                callee: Box::new(other),
                                args: reduced_args[np..].to_vec(),
                                span: *span,
                            },
                        }
                    } else {
                        inlined
                    };
                    // Recursively reduce the inlined body (may contain more
                    // calls). Guard `name` so a recursive reference inside the
                    // inlined body is left for lowering instead of re-inlined.
                    let in_reducing_here = !reducing.insert(name.clone());
                    let reduced_inlined = reduce_expr(&wrapped, ctx, cafs, reducing, mode);
                    if !in_reducing_here {
                        reducing.remove(name);
                    }
                    reduced_inlined
                }
            } else {
                // Builtin, math, or unknown — leave as-is
                Expr::Apply {
                    callee: callee.clone(),
                    args: reduced_args,
                    span: *span,
                }
            }
        }
        // A kernel application: never a user definition, so never inlined — its
        // arguments are reduced like any other expression's. This arm is the one
        // place a β-reduction pass could have been fooled by a reserved spelling,
        // and it is now structurally incapable of it: there is no NAME to look
        // up. The node is what the parser bound, so a user `__gcd` with a
        // signature (which `infer`'s spelling guard used to miss because
        // `reduce` ran between the passes) cannot substitute anything here.
        Expr::Kernel { kernel, args, span } => Expr::Kernel {
            kernel: *kernel,
            args: args
                .iter()
                .map(|a| reduce_expr(a, ctx, cafs, reducing, mode))
                .collect(),
            span: *span,
        },
        Expr::Let { decls, body, span } => {
            // Reduce let decls, build context, reduce body
            let reduced_decls: Vec<Decl> = decls
                .iter()
                .map(|d| reduce_decl(d, ctx, cafs, reducing, mode))
                .collect();
            let let_ctx = merge_contexts(ctx, &defs_map(&reduced_decls));
            let reduced_body = reduce_expr(body, &let_ctx, cafs, reducing, mode);
            // β-reduction inlines a parameterless binding at each use site, but it
            // deliberately leaves a FUNCTION call alone in one case: a local
            // function has no top-level scheme, so lowering can only install it
            // from this node. Keep the node exactly when a surviving use still
            // names one of its bindings. A bang binding always keeps it — its
            // force happens at the binding point.
            //
            // The condition is "the binding is STILL REFERENCED", not "the
            // binding takes parameters". β-reduction is not guaranteed to fire:
            // `unary_reduct` only substitutes through a λ, so an arity-0 binding
            // whose body is NOT a λ — `let u = k.unKleisli in u x` — survives
            // into the reduced body only as a call `u x`, with nothing left to
            // bind it. Dropping the node there left `u` free, and lowering
            // reported `unknown u` (measured on the Kleisli arrow tower:
            // `apply k x = let u = k.unKleisli in u x`). An arity-0 binding that
            // WAS inlined no longer occurs in the body, so it does not keep the
            // node — which is why this is the same test for both arities.
            let mut applied = HashSet::new();
            crate::lower::collect_decl_ref_names(&reduced_body, &mut applied);
            // A `let` group that mentions ITSELF must keep the node: inlining a
            // parameterless self-referential binding (`let xs = cons 1.0 xs in xs`)
            // expands the body into itself forever and overflows the compiler's
            // stack. This is the same rule `is_self_recursive` applies to a
            // top-level definition (OD-72), applied to the GROUP so mutual
            // recursion (`let a = b; b = a`) is covered too.
            let group: HashSet<&str> = decls.iter().map(|d| d.name()).collect();
            let cyclic = decls.iter().any(|d| group_mentions(d, &group));
            let keep = cyclic
                || decls
                    .iter()
                    .any(|d| d.is_bang() || applied.contains(d.name()));
            if keep {
                Expr::Let {
                    decls: reduced_decls,
                    body: Box::new(reduced_body),
                    span: *span,
                }
            } else {
                reduced_body
            }
        }
        Expr::Neg(inner, span) => Expr::Neg(
            Box::new(reduce_expr(inner, ctx, cafs, reducing, mode)),
            *span,
        ),
        // An annotation is transparent to β-reduction: the node stays (it is
        // still needed by inference, which runs after this pass) but the inner
        // expression must be reduced exactly as if the annotation were absent,
        // so a call under `:: T` inlines like any other.
        Expr::Annot { expr, ty, span } => Expr::Annot {
            expr: Box::new(reduce_expr(expr, ctx, cafs, reducing, mode)),
            ty: ty.clone(),
            span: *span,
        },
        Expr::Lambda { params, body, span } => {
            // A lambda rebinds its parameters inside the body: drop them from
            // the reduction context so an outer definition of the same spelling
            // is not inlined into the lambda (mirrors the shadowing in
            // `substitute`'s Lambda arm).
            //
            // NESTED LAMBDAS ARE WALKED IN A LOOP. A right-nested λ-chain
            // (`\a -> \b -> … -> e`, which is also the shape a curried
            // definition and a `do` step produce) has one Lambda level per
            // parameter, so recursing once per level makes the compiler's stack
            // proportional to the NESTING DEPTH — measured: `reduce_expr` reached
            // depth 57 on a 56-lambda expression, with a trail of nothing but
            // `Lambda` frames. Nothing inside a λ-level does work that needs to
            // unwind through the recursion, so the chain is collected level by
            // level and rebuilt once at the end.
            let mut levels: Vec<(Vec<crate::ast::Param>, crate::error::Span)> = Vec::new();
            let mut cur_ctx = ctx.clone();
            let mut cur_body: &Expr = body;
            let mut cur_params = params.clone();
            let mut cur_span = *span;
            loop {
                for p in &cur_params {
                    cur_ctx.remove(&p.name);
                }
                levels.push((cur_params, cur_span));
                // Only a PURE lambda chain continues the loop: the body of the
                // last level is reduced normally.
                match cur_body {
                    Expr::Lambda {
                        params: inner_params,
                        body: inner_body,
                        span: inner_span,
                    } => {
                        cur_params = inner_params.clone();
                        cur_span = *inner_span;
                        cur_body = inner_body;
                    }
                    _ => break,
                }
            }
            let mut reduced = reduce_expr(cur_body, &cur_ctx, cafs, reducing, mode);
            for (level_params, level_span) in levels.into_iter().rev() {
                reduced = Expr::Lambda {
                    params: level_params,
                    body: Box::new(reduced),
                    span: level_span,
                };
            }
            reduced
        }
        Expr::ListLit(elems, span) => Expr::ListLit(
            elems
                .iter()
                .map(|el| reduce_expr(el, ctx, cafs, reducing, mode))
                .collect(),
            *span,
        ),
        Expr::MapLit(entries, span) => Expr::MapLit(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), reduce_expr(v, ctx, cafs, reducing, mode)))
                .collect(),
            *span,
        ),
        Expr::Match {
            scrutinee,
            arms,
            span,
        } => {
            // A match-arm binding shadows an outer name of the same spelling:
            // drop it from the reduction context while descending into the arm
            // body. Reducing the scrutinee β-reduces decl calls inside it (a
            // `match (apply ...) of` scrutinee inlines `apply`), so lowering
            // never sees a λ-decl call whose params it cannot bind.
            let inner_ctx: HashMap<String, Decl> = arms
                .iter()
                .flat_map(|arm| pattern_vars(&arm.pattern))
                .fold(ctx.clone(), |mut c, v| {
                    c.remove(&v);
                    c
                });
            Expr::Match {
                scrutinee: Box::new(reduce_expr(scrutinee, ctx, cafs, reducing, mode)),
                arms: arms
                    .iter()
                    .map(|arm| MatchArm {
                        pattern: arm.pattern.clone(),
                        guards: arm
                            .guards
                            .iter()
                            .map(|(g, b)| {
                                (
                                    g.as_ref()
                                        .map(|g| reduce_expr(g, &inner_ctx, cafs, reducing, mode)),
                                    reduce_expr(b, &inner_ctx, cafs, reducing, mode),
                                )
                            })
                            .collect(),
                        span: arm.span,
                    })
                    .collect(),
                span: *span,
            }
        }
        _ => e.clone(),
    }
}

fn merge_contexts(
    outer: &HashMap<String, Decl>,
    inner: &HashMap<String, Decl>,
) -> HashMap<String, Decl> {
    let mut merged = outer.clone();
    for (k, v) in inner {
        merged.insert(k.clone(), v.clone());
    }
    merged
}

/// β-reduce all user-defined function calls in the program, keeping references
/// to closed top-level definitions (`cafs`) un-inlined.
///
/// CAFs (closed top-level `Decl::Eval`s with zero signal inputs and zero
/// λ-parameters) are shared state: duplicating their body at each use site
/// would fork the stateful process. They are left as `Expr::Ref`s so lowering
/// can lift them once and route multiple consumers to the single instance.
/// Open blocks (macros) are still inlined as before.
pub fn reduce_with_cafs(program: &Module, cafs: &HashSet<String>) -> Module {
    reduce_with_cafs_mode(program, cafs, program.mode)
}

/// Like [`reduce_with_cafs`], carrying the evaluation mode. The mode is
/// preserved on the returned program; a later task uses it for mode-aware
/// reduction (recursion-aware CAF extraction in `complete` mode).
pub fn reduce_with_cafs_mode(program: &Module, cafs: &HashSet<String>, mode: Mode) -> Module {
    let mut reducing: HashSet<String> = HashSet::new();
    let top_ctx: HashMap<String, Decl> = program
        .decls
        .iter()
        .map(|d| (d.name().to_string(), d.clone()))
        .collect();

    let mut reduced_decls: Vec<Decl> = Vec::new();
    for decl in &program.decls {
        // Build context for this decl: top-level decls + this decl's where_decls
        let mut ctx = top_ctx.clone();
        for wd in decl.where_decls() {
            ctx.insert(wd.name().to_string(), wd.clone());
        }
        let d = reduce_decl(decl, &ctx, cafs, &mut reducing, mode);
        reduced_decls.push(d);
    }
    // Re-reduce with the reduced decls to handle references between top-level decls
    let final_ctx: HashMap<String, Decl> = reduced_decls
        .iter()
        .map(|d| (d.name().to_string(), d.clone()))
        .collect();
    let mut result = Module {
        // The reducer rewrites DECLARATIONS; the module's identity travels with
        // them, so a reduced program is still the module that was parsed —
        // including its SURFACE, which is a property of the header, not of the
        // bodies the reducer rewrites.
        module: program.module.clone(),
        exports: program.exports.clone(),
        decls: Vec::new(),
        mode: program.mode,
        mode_explicit: program.mode_explicit,
    };
    for decl in &reduced_decls {
        let mut ctx = final_ctx.clone();
        for wd in decl.where_decls() {
            ctx.insert(wd.name().to_string(), wd.clone());
        }
        result
            .decls
            .push(reduce_decl(decl, &ctx, cafs, &mut reducing, mode));
    }
    result
}

/// β-reduce all user-defined function calls in the program.
///
/// After this pass, no `Apply` node targets a user-defined function.
/// `let` blocks with all decls inlined collapse to their reduced body.
/// With no CAF set, every closed top-level local is inlined (back-compat
/// for callers that do not distinguish CAFs).
pub fn reduce(program: &Module) -> Module {
    reduce_with_cafs(program, &HashSet::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::tokenize;
    use crate::parser;
    use crate::types::infer::infer_module;

    fn reduced_body(src: &str) -> Expr {
        let tokens = tokenize(src).unwrap();
        let program = parser::parse(&tokens, src.as_bytes()).unwrap();
        let reduced = reduce(&program);
        let main = reduced.main_decl().unwrap();
        main.body().clone()
    }

    /// The closed-definition names of `src`, typed as a LIBRARY module.
    ///
    /// The header is load-bearing for the same reason it is everywhere else in
    /// these tests: a file with none IS `module Main` (Haskell 2010 §5.1), so a
    /// scalar `main` in it owes `IO t` and every reduce test would trip the
    /// ENTRY contract before reaching the rewriting this module exists to do.
    fn caf_names(src: &str) -> std::collections::HashSet<String> {
        let src = format!("module Test where\n{src}");
        let tokens = tokenize(&src).unwrap();
        let program = parser::parse(&tokens, src.as_bytes()).unwrap();
        let typed = infer_module(&program, program.mode).unwrap();
        typed.cafs
    }

    fn reduced_with_cafs(src: &str) -> Module {
        let tokens = tokenize(src).unwrap();
        let program = parser::parse(&tokens, src.as_bytes()).unwrap();
        let cafs = caf_names(src);
        reduce_with_cafs(&program, &cafs)
    }

    fn contains_name(e: &Expr, name: &str) -> bool {
        match e {
            Expr::Ref(n, _) => n == name,
            Expr::Apply { callee, args, .. } => {
                contains_name(callee.as_ref(), name) || args.iter().any(|a| contains_name(a, name))
            }
            Expr::Neg(i, _) => contains_name(i.as_ref(), name),
            Expr::Annot { expr, .. } => contains_name(expr.as_ref(), name),
            Expr::Let { decls, body, .. } => {
                decls.iter().any(|d| contains_name(d.body(), name))
                    || contains_name(body.as_ref(), name)
            }
            _ => false,
        }
    }

    /// Assert that `e` is `op lhs rhs` in the parser's shape — either the flat
    /// `Apply` a section-free spelling produces or the right-nested unary
    /// `ApplyExpr` chain the currying pass builds — with the two given literals,
    /// named by the SOURCE text they were written as (a fractional literal
    /// keeps its spelling beside its exact value).
    fn assert_op_application(e: &Expr, op: &str, lhs_v: &str, rhs_v: &str) {
        // Flatten a name-based application chain to `(name, [args])`.
        fn head(e: &Expr) -> Option<(&str, Vec<&Expr>)> {
            match e {
                Expr::Apply { callee, args, .. } => match callee.as_ref() {
                    Expr::Ref(n, _) => Some((n.as_str(), args.iter().collect())),
                    _ => {
                        let (n, mut all) = head(callee)?;
                        all.extend(args.iter());
                        Some((n, all))
                    }
                },
                _ => None,
            }
        }
        let Some((name, args)) = head(e) else {
            panic!("expected an application, got {e:?}");
        };
        assert_eq!(name, op, "expected `{op}`, got {e:?}");
        assert_eq!(args.len(), 2, "`{op}` must have two operands, got {e:?}");
        assert!(
            matches!(args[0], Expr::FractionalLit(_, t, _) if t == lhs_v),
            "left operand of `{op}` must be {lhs_v}, got {e:?}"
        );
        assert!(
            matches!(args[1], Expr::FractionalLit(_, t, _) if t == rhs_v),
            "right operand of `{op}` must be {rhs_v}, got {e:?}"
        );
    }

    #[test]
    fn caf_ref_is_not_inlined() {
        // c = 440.0 is a closed top-level local (CAF): main must keep the shared
        // reference `c` instead of inlining the constant at both use sites.
        let reduced = reduced_with_cafs("c = 440.0; main = c + c");
        let main = reduced.main_decl().unwrap();
        assert!(contains_name(main.body(), "c"));
    }

    #[test]
    fn non_caf_local_is_still_inlined() {
        // gain x = x * 0.5 is open (1 λ-parameter) — a macro. After reduce, no
        // `gain` reference may remain in main.
        let reduced = reduced_with_cafs("gain x = x * 0.5; main = gain 2.0");
        let main = reduced.main_decl().unwrap();
        assert!(!contains_name(main.body(), "gain"));
    }

    #[test]
    fn simple_apply_is_inlined() {
        // main = g 2.0 where { g x = x * 0.5; }  →  main = 2.0 * 0.5
        let body = reduced_body("main = g 2.0 where { g x = x * 0.5; }");
        // The body is the method application `(*) 2.0 0.5` — an infix operator
        // IS an application (System FC), so β-reduction reaches its arguments.
        // (The currying pass stores a two-argument application as a chain of
        // unary `ApplyExpr`s, hence `apply_head` rather than a flat `Apply`.)
        assert_op_application(&body, "*", "2.0", "0.5");
    }

    #[test]
    fn nested_apply_is_inlined() {
        // main = h where { f x = x * 0.5; g y = f y; h = g 2.0; }  →  2.0 * 0.5
        let body = reduced_body("main = h where { f x = x * 0.5; g y = f y; h = g 2.0; }");
        assert_op_application(&body, "*", "2.0", "0.5");
    }

    #[test]
    fn top_level_call_is_inlined() {
        let body = reduced_body("sq x = x * x; main = sq 2.0");
        assert_op_application(&body, "*", "2.0", "2.0");
    }

    #[test]
    fn builtin_not_reduced() {
        // A builtin is not a definition: the reducer must leave the curried
        // application chain intact. Walk to the head of the chain — it must
        // stay the `lowpass` reference, not be inlined or folded.
        let body = reduced_body("main = lowpass 1000.0 0.7");
        let mut e = &body;
        while let Expr::Apply { callee, .. } = e {
            e = callee;
        }
        match e {
            Expr::Ref(name, _) => assert_eq!(name, "lowpass"),
            other => panic!("expected the lowpass builtin chain, got {other:?}"),
        }
    }

    #[test]
    fn decl_ref_does_not_panic() {
        // A bare reference to a type declaration must not be inlined as a
        // signal body (declarations have no body to inline) — it stays a Ref.
        let tokens = tokenize("data Point = Point { x: Double }; main = Point").unwrap();
        let program = parser::parse(
            &tokens,
            "data Point = Point { x: Double }; main = Point".as_bytes(),
        )
        .unwrap();
        let reduced = reduce(&program);
        assert!(matches!(
            reduced.main_decl().unwrap().body(),
            Expr::Ref(name, _) if name == "Point"
        ));
    }

    #[test]
    fn lambda_param_shadows_local_def() {
        // x = 1.0 * 0.5; main = fn x -> x  →  the outer `x` must NOT be inlined
        // into the lambda body (the param shadows it).
        let body = reduced_body(r"x = 1.0 * 0.5; main = \x -> x");
        match &body {
            Expr::Lambda {
                params,
                body: inner,
                ..
            } => {
                assert_eq!(params.len(), 1);
                assert!(matches!(inner.as_ref(), Expr::Ref(name, _) if name == "x"));
            }
            other => panic!("expected Lambda, got {other:?}"),
        }
    }
}
