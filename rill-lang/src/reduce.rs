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
        Pattern::Ctor(_, _, args) => {
            for a in args {
                out.extend(pattern_vars(a));
            }
        }
        Pattern::Record(_, _, fields) => {
            for (_, p) in fields {
                out.extend(pattern_vars(p));
            }
        }
        Pattern::As(name, inner) => {
            out.push(name.clone());
            out.extend(pattern_vars(inner));
        }
        Pattern::Irrefutable(inner) => out.extend(pattern_vars(inner)),
        Pattern::Bang(inner) => out.extend(pattern_vars(inner)),
        Pattern::UnboxedTuple1(a) => out.extend(pattern_vars(a)),
        Pattern::UnboxedTuple2(a, b) => {
            out.extend(pattern_vars(a));
            out.extend(pattern_vars(b));
        }
        Pattern::UnboxedTuple3(a, b, c) => {
            out.extend(pattern_vars(a));
            out.extend(pattern_vars(b));
            out.extend(pattern_vars(c));
        }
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
        [(gs, body)] if gs.is_empty() => Some(body),
        _ => None,
    }
}

pub(crate) fn substitute(e: &Expr, subst: &HashMap<String, Expr>) -> Expr {
    match e {
        Expr::Ref(name, _, _) => {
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
        Expr::Apply { callee, arg, span } => {
            let reduced_arg = substitute(arg, subst);
            // A parameter applied by name (`f g = g 1.0`) substitutes to a
            // function EXPRESSION in callee position. Keeping the original name
            // would leave the binder dangling — the reduced body called a `g`
            // that no longer exists ("unknown `g` in value lowering"). There is
            // now ONE application node, so the replacement simply becomes its
            // callee; the old two-node form had to branch on which node a name
            // happened to be spelled in, and that branch was itself a place for
            // the two shapes to disagree.
            let new_callee = match callee.as_ref() {
                // THE REFERENCE KEEPS ITS OWNER (§5.5.2).
                //
                // A `Ref` written in another module carries that module, and the
                // ownership is what makes its names resolve in the scope they
                // were WRITTEN in rather than at the inlining site. Rebuilding
                // the node with `None` threw it away: MEASURED, the Prelude's
                // `integerTag n = __integer_tag n` — whose body is registered
                // with `Ref("__integer_tag", Some(Compiler))` — was substituted
                // into a program as `Ref("__integer_tag", None)`, and lowering
                // asked `Main`, which cannot reach `Compiler` at all.
                Expr::Ref(name, owner, _) => match subst.get(name) {
                    Some(replacement) => replacement.clone(),
                    None => Expr::Ref(name.clone(), *owner, *span),
                },
                other => substitute(other, subst),
            };
            Expr::Apply {
                callee: Box::new(new_callee),
                arg: Box::new(reduced_arg),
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
                    let guards =
                        arm.guards
                            .iter()
                            .map(|(gs, b)| {
                                let mut out = Vec::with_capacity(gs.len());
                                let mut gsubst = inner.clone();
                                for g in gs {
                                    match g {
                                        crate::ast::Guard::Bool(e) => out
                                            .push(crate::ast::Guard::Bool(substitute(e, &gsubst))),
                                        crate::ast::Guard::Pat(p, e) => {
                                            out.push(crate::ast::Guard::Pat(
                                                p.clone(),
                                                substitute(e, &gsubst),
                                            ));
                                            for v in pattern_vars(p) {
                                                gsubst.remove(&v);
                                            }
                                        }
                                        crate::ast::Guard::Let(ds) => {
                                            for d in ds {
                                                gsubst.remove(d.name());
                                            }
                                            out.push(crate::ast::Guard::Let(ds.clone()));
                                        }
                                    }
                                }
                                (out, substitute(b, &gsubst))
                            })
                            .collect();
                    MatchArm {
                        pattern: arm.pattern.clone(),
                        guards,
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
        Expr::Lambda { param, body, span } => {
            // A lambda rebinds its parameter inside the body: drop it from the
            // substitution so an outer binding of the same spelling is not
            // inlined into the lambda. Free names substituted before the lambda
            // become by-value captures (correct for the env-snapshot model).
            let mut inner = subst.clone();
            inner.remove(&param.name);
            Expr::Lambda {
                param: param.clone(),
                body: Box::new(substitute(body, &inner)),
                span: *span,
            }
        }
        Expr::Ctor {
            ctor,
            owner,
            fields,
            span,
        } => Expr::Ctor {
            ctor: ctor.clone(),
            owner: *owner,
            fields: fields
                .iter()
                .map(|(n, e)| (n.clone(), substitute(e, subst)))
                .collect(),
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

/// Whether `pattern` binds `name` (a variable leaf, through any bang/nesting).
fn pattern_binds(pattern: &crate::ast::Pattern, name: &str) -> bool {
    match pattern {
        crate::ast::Pattern::Var(n) => n == name,
        crate::ast::Pattern::Record(_, _, fields) => {
            fields.iter().any(|(_, p)| pattern_binds(p, name))
        }
        crate::ast::Pattern::As(n, inner) => n == name || pattern_binds(inner, name),
        crate::ast::Pattern::Irrefutable(inner) => pattern_binds(inner, name),
        crate::ast::Pattern::Bang(inner) => pattern_binds(inner, name),
        crate::ast::Pattern::Ctor(_, _, args) => args.iter().any(|a| pattern_binds(a, name)),
        crate::ast::Pattern::UnboxedTuple1(a) => pattern_binds(a, name),
        crate::ast::Pattern::UnboxedTuple2(a, b) => {
            pattern_binds(a, name) || pattern_binds(b, name)
        }
        crate::ast::Pattern::UnboxedTuple3(a, b, c) => {
            pattern_binds(a, name) || pattern_binds(b, name) || pattern_binds(c, name)
        }
        _ => false,
    }
}

/// How many times `name` occurs free in `e`.
///
/// A `let` binding read MORE THAN ONCE must stay a binding: MEASURED on GHC
/// 9.10.3, `let v = 2 + 3 in v + v` computes the sum once and reads the result
/// twice, while inlining it into both uses runs the arithmetic twice (and, for
/// an `error`, faults twice). One read is safe to inline — that is a mere
/// substitution and computes exactly what the binding would.
///
/// The walk is binding-aware: a nested binder of the same spelling shadows the
/// name, and counting its uses would overstate the outer binding's.
fn occurrences(e: &Expr, name: &str) -> usize {
    fn walk(e: &Expr, name: &str, count: &mut usize) {
        match e {
            Expr::Ref(n, _, _) => {
                if n == name {
                    *count += 1;
                }
            }
            // A nested binder of the same spelling hides the outer one.
            Expr::Lambda { param, body, .. } => {
                if param.name != name {
                    walk(body, name, count);
                }
            }
            Expr::Let { decls, body, .. } => {
                for d in decls {
                    // A binding's OWN body is still the outer scope's body: this
                    // group is recursive (Haskell 2010 §4.4.2), so the spelling
                    // is the SAME binding throughout the group, not an inner one.
                    walk(d.body(), name, count);
                }
                if !decls.iter().any(|d| d.name() == name) {
                    walk(body, name, count);
                }
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                walk(scrutinee, name, count);
                for arm in arms {
                    // A pattern binding the name shadows it in that arm only.
                    if !pattern_binds(&arm.pattern, name) {
                        for (gs, body) in &arm.guards {
                            let mut shadowed = false;
                            for g in gs {
                                match g {
                                    crate::ast::Guard::Bool(e) => walk(e, name, count),
                                    crate::ast::Guard::Pat(p, e) => {
                                        walk(e, name, count);
                                        if pattern_binds(p, name) {
                                            shadowed = true;
                                        }
                                    }
                                    crate::ast::Guard::Let(ds) => {
                                        for d in ds {
                                            if !d.is_type_declaration() {
                                                walk(d.body(), name, count);
                                                if d.name() == name {
                                                    shadowed = true;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if !shadowed {
                                walk(body, name, count);
                            }
                        }
                    }
                }
            }
            // EVERY sub-expression is visited: this is a COUNT, not a
            // search, and an early exit after the first hit reports a
            // read-twice binding as read-once.
            other => {
                walk_subexprs(other, &mut |sub| walk(sub, name, count));
            }
        }
    }
    let mut count = 0;
    walk(e, name, &mut count);
    count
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
fn is_closure_def(
    resolve: Resolve<'_>,
    module: crate::types::ty::ModuleId,
    name: &str,
    seen: &mut HashSet<String>,
) -> bool {
    if !seen.insert(name.to_string()) {
        return false;
    }
    match resolve(name, module) {
        Some(Decl::Eval { body, .. }) => match body {
            Expr::Ref(next, _, _) => is_closure_def(resolve, module, next.as_str(), seen),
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
        Expr::NumericLit(..) | Expr::Ch(..) | Expr::Void(_) | Expr::Ref(..) => {}
        Expr::Neg(inner, _) => f(inner),
        Expr::Annot { expr, .. } => f(expr),
        Expr::Lambda { body, .. } => f(body),
        Expr::Apply { callee, arg, .. } => {
            f(callee);
            f(arg);
        }
        Expr::Let { decls, body, .. } => {
            for d in decls.iter().filter(|d| !d.is_type_declaration()) {
                f(d.body());
            }
            f(body);
        }
        Expr::Ctor { fields, .. } => {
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
                for (gs, b) in &arm.guards {
                    for g in gs {
                        match g {
                            crate::ast::Guard::Bool(e) | crate::ast::Guard::Pat(_, e) => f(e),
                            crate::ast::Guard::Let(ds) => {
                                for d in ds {
                                    if !d.is_type_declaration() {
                                        f(d.body());
                                    }
                                }
                            }
                        }
                    }
                    f(b);
                }
            }
        }
        Expr::Do { stmts, result, .. } => {
            for st in stmts {
                match st {
                    crate::ast::DoStmt::Bind(_, x) | crate::ast::DoStmt::Stmt(x) => f(x),
                    crate::ast::DoStmt::Let(ds) => {
                        for d in ds {
                            if !d.is_type_declaration() {
                                f(d.body());
                            }
                        }
                    }
                }
            }
            f(result);
        }
    }
}

pub(crate) fn expr_nodes(e: &Expr) -> usize {
    match e {
        Expr::Apply { callee, arg, .. } => 1 + expr_nodes(callee) + expr_nodes(arg),
        Expr::Lambda { body, .. } => 1 + expr_nodes(body),
        Expr::Let { decls, body, .. } => {
            1 + expr_nodes(body)
                + decls
                    .iter()
                    .filter(|d| !d.is_type_declaration())
                    .map(|d| expr_nodes(d.body()))
                    .sum::<usize>()
        }
        Expr::Ctor { fields, .. } => 1 + fields.iter().map(|(_, v)| expr_nodes(v)).sum::<usize>(),
        Expr::Match {
            scrutinee, arms, ..
        } => {
            1 + expr_nodes(scrutinee)
                + arms
                    .iter()
                    .flat_map(|a| a.guards.iter())
                    .map(|(gs, b)| {
                        gs.iter()
                            .map(|g| match g {
                                crate::ast::Guard::Bool(e) | crate::ast::Guard::Pat(_, e) => {
                                    expr_nodes(e)
                                }
                                crate::ast::Guard::Let(ds) => ds
                                    .iter()
                                    .filter(|d| !d.is_type_declaration())
                                    .map(|d| expr_nodes(d.body()))
                                    .sum::<usize>(),
                            })
                            .sum::<usize>()
                            + expr_nodes(b)
                    })
                    .sum::<usize>()
        }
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
            crate::ast::DoStmt::Bind(_, e) | crate::ast::DoStmt::Stmt(e) => expr_nodes(e),
            crate::ast::DoStmt::Let(ds) => ds
                .iter()
                .filter(|d| !d.is_type_declaration())
                .map(|d| expr_nodes(d.body()))
                .sum(),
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
            Expr::Apply { callee, arg, .. } => field_bound_let(callee) || field_bound_let(arg),
            Expr::Lambda { body, .. } => field_bound_let(body),
            _ => false,
        }
    }
    !decl.is_type_declaration() && field_bound_let(decl.body())
}

/// Whether `decl`'s body is small enough to substitute at a call site.
///
/// `RILL_NO_INLINE` disables inlining for a measurement run. Leaving a call
/// alone is always CORRECT — lowering dispatches it through its fragment — so
/// this switch changes how much work happens where, never what is computed.
fn is_inlinable(decl: &Decl) -> bool {
    if std::env::var("RILL_NO_INLINE").is_ok() {
        return false;
    }
    expr_nodes(decl.body()) <= MAX_INLINE_NODES
}

/// The η-redex target of `\x -> e`, if `e` is `f x` with `x` not free in `f`.
///
/// `\x -> f x`  ⟶  `f` is the ONLY transformation that keeps the declaration's
/// type: the λ and `f` both have type `A -> B`, so a signature still matches.
/// Dropping a parameter that the body IGNORES does not keep the type
/// (`\x -> 1.0 : a -> Double` versus `1.0 : Double`) and is therefore not this
/// pass's business.
///
/// The innermost application must be exactly the parameter: `\x -> g (h x)` is
/// NOT `g . h` and must not be reduced to it, so the argument is compared by
/// identity rather than by shape.
fn eta_redex_target<'e>(e: &'e Expr, param: &str) -> Option<&'e Expr> {
    match e {
        Expr::Apply { callee, arg, .. } => match arg.as_ref() {
            Expr::Ref(name, _, _) if name == param => {
                // `f` must not mention the parameter it is being applied to, or
                // the reduction would produce a term that still needs `x`.
                if !is_free_in(callee, param) {
                    Some(callee.as_ref())
                } else {
                    None
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// Whether `name` occurs free in `e` (binding-aware for the forms that bind).
fn is_free_in(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Ref(n, _, _) => n == name,
        Expr::NumericLit(..) | Expr::Void(_) | Expr::Ch(_, _) => false,
        Expr::Apply { callee, arg, .. } => is_free_in(callee, name) || is_free_in(arg, name),
        Expr::Neg(inner, _) | Expr::Annot { expr: inner, .. } => is_free_in(inner, name),
        Expr::FieldProject { record, .. } => is_free_in(record, name),
        Expr::FieldUpdate { record, value, .. } => {
            is_free_in(record, name) || is_free_in(value, name)
        }
        Expr::Lambda { param, body, .. } => param.name != name && is_free_in(body, name),
        Expr::Let { decls, body, .. } => {
            // A binding of the SAME name shadows the parameter inside both the
            // bindings and the body, so nothing under it mentions OUR `name`.
            if decls.iter().any(|d| d.name() == name) {
                return false;
            }
            decls.iter().any(|d| is_free_in(d.body(), name)) || is_free_in(body, name)
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            is_free_in(scrutinee, name)
                || arms.iter().any(|arm| {
                    if crate::reduce::pattern_vars(&arm.pattern)
                        .iter()
                        .any(|v| v == name)
                    {
                        return false;
                    }
                    arm.guards.iter().any(|(gs, b)| {
                        gs.iter().any(|g| match g {
                            crate::ast::Guard::Bool(e) | crate::ast::Guard::Pat(_, e) => {
                                is_free_in(e, name)
                            }
                            crate::ast::Guard::Let(ds) => ds
                                .iter()
                                .filter(|d| !d.is_type_declaration())
                                .any(|d| d.name() == name || is_free_in(d.body(), name)),
                        }) || is_free_in(b, name)
                    })
                })
        }
        Expr::Ctor { fields, .. } => fields.iter().any(|(_, v)| is_free_in(v, name)),
        Expr::FieldUpdate { record, value, .. } => {
            is_free_in(record, name) || is_free_in(value, name)
        }
        _ => true,
    }
}

/// Whether `e` is PROVABLY pure and total: it cannot diverge and cannot fault.
///
/// The bar is syntactic and narrow on purpose — see [`eta_reducible`]. Anything
/// this cannot prove is `false`, so the pass stays a pure improvement instead of
/// a bet.
fn is_total(e: &Expr, ctx: &HashMap<String, Decl>, seen: &mut Vec<String>) -> bool {
    match e {
        Expr::NumericLit(..) | Expr::Void(_) | Expr::Ch(_, _) => true,
        // A reference is total when the thing it names is total. The CYCLE guard
        // makes a self-referential definition answer `false` (its totality is
        // exactly what is in doubt), which is the sound direction.
        Expr::Ref(name, _, _) => {
            if seen.iter().any(|s| s == name) {
                return false;
            }
            match ctx.get(name.as_str()) {
                Some(d) if !d.is_type_declaration() => {
                    seen.push(name.clone());
                    let out = is_total(d.body(), ctx, seen);
                    seen.pop();
                    out
                }
                // A name the context does not hold is a PRELUDE function or a
                // constructor: neither is proven total here.
                _ => false,
            }
        }
        // A constructor application is total when every argument is: building a
        // `Just` cannot fail. (`Just (error "x")` therefore does NOT qualify,
        // which is what keeps the pass away from payloads whose forcing order
        // this runtime decides.)
        Expr::Apply { .. } => {
            let (head, args) = e.flatten_apply();
            if !matches!(head, Expr::Ref(..)) {
                return false;
            }
            args.iter().all(|a| is_total(a, ctx, seen))
        }
        // An annotation is transparent.
        Expr::Annot { expr, .. } => is_total(expr, ctx, seen),
        _ => false,
    }
}

/// Apply [`eta_reducible`] to every leading λ of `decl`'s body.
fn eta_reduce_decl(decl: &Decl) -> Decl {
    let ctx: HashMap<String, Decl> = HashMap::new();
    eta_reduce_body(decl, &ctx)
}

fn eta_reduce_body(decl: &Decl, ctx: &HashMap<String, Decl>) -> Decl {
    // A declaration variant (`data`, `newtype`, `class`, `instance`, `type`) has
    // no body at all — `Decl::body()` panics on it by design. Every one of them
    // is returned untouched.
    if decl.is_type_declaration() || !matches!(decl, Decl::Eval { .. }) {
        return decl.clone();
    }
    let mut body = decl.body();
    // η: `\x -> f x` ⟶ `f`, when `x` is not free in `f` and `f` is pure and
    // total.
    //
    // The reduction must PRESERVE THE TYPE, and that is what separates it from
    // merely dropping an unused parameter. `\x -> 1.0` has type `a -> Double`
    // while `1.0` has type `Double` — dropping the λ there breaks the
    // declaration's own signature (MEASURED: `f :: Double -> Double; f = \x ->
    // 1.0` became `f = 1.0` and the signature then rejected the program). So the
    // body must APPLY the parameter, at the innermost position, to something
    // that is provably total; then `f` and `\x -> f x` really are the same
    // function and the type is unchanged.
    loop {
        match body {
            Expr::Lambda {
                param, body: inner, ..
            } => match eta_redex_target(inner, &param.name) {
                Some(target) if is_total(target, ctx, &mut Vec::new()) => {
                    body = target;
                }
                _ => break,
            },
            _ => break,
        }
    }
    if std::ptr::eq(body, decl.body()) {
        return decl.clone();
    }
    match decl {
        Decl::Eval {
            module,
            name,
            where_decls,
            sig,
            bang,
            wrote_params,
            span,
            ..
        } => Decl::Eval {
            module: *module,
            name: name.clone(),
            body: body.clone(),
            where_decls: where_decls.clone(),
            sig: sig.clone(),
            bang: *bang,
            wrote_params: *wrote_params,
            span: *span,
        },
        other => other.clone(),
    }
}

/// The names that RECURSE WITH `name` — itself and every other binding in the
/// same dependency cycle.
///
/// A body may not be inlined ACROSS a cycle boundary. Measured: `even2 x = if x
/// == 0 then True else odd2 (x - 1)` had `odd2` unfolded INTO it (1941 characters,
/// zero references to `odd2` left) while `odd2` kept its own body — so ONE body
/// existed in two forms at once, which is exactly the "two representations of one
/// fact" defect. Lowering then counted λs on one form and applied arguments from
/// the other, and a mutual-recursion program faulted on an absent operand.
///
/// The cycle is computed over the module's own declarations, which is the scope
/// the reducer walks anyway (`top_ctx`).
fn recursive_names(decls: &HashMap<String, Decl>) -> HashMap<String, HashSet<String>> {
    use std::collections::VecDeque;

    let mut refs_of: HashMap<String, HashSet<String>> = HashMap::new();
    for (name, decl) in decls {
        let mut refs = HashSet::new();
        if !decl.is_type_declaration() {
            crate::lower::collect_decl_ref_names(decl.body(), &mut refs);
        }
        refs_of.insert(name.clone(), refs);
    }
    // Reachability both ways: `y` recurses with `x` iff `x` reaches `y` AND `y`
    // reaches `x`. That is the mutual relation an SCC gives, computed here
    // without a second graph representation.
    let reachable = |from: &str| -> HashSet<String> {
        let mut seen = HashSet::new();
        let mut queue: VecDeque<String> = refs_of
            .get(from)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        while let Some(cur) = queue.pop_front() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            if let Some(next) = refs_of.get(&cur) {
                queue.extend(next.iter().cloned());
            }
        }
        seen
    };
    let mut out: HashMap<String, HashSet<String>> = HashMap::new();
    for name in refs_of.keys() {
        let forward = reachable(name);
        let mut cycle: HashSet<String> = forward
            .iter()
            .filter(|other| reachable(other).contains(name))
            .cloned()
            .collect();
        if cycle.contains(name) {
            out.insert(name.clone(), cycle);
        } else {
            cycle.clear();
        }
    }
    out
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
            if !found && (matches!(sub, Expr::Ref(n, _, _) if n == name) || mentions(sub, name)) {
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
        param, body: inner, ..
    } = body
    {
        if param.bang {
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
        if matches!(e, Expr::Ref(n, _, _) if group.contains(n.as_str())) {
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
/// Whether a name is CLOSED in the module being reduced — a CAF, whose single
/// instance is shared instead of inlined.
///
/// A PREDICATE, not a `HashSet<String>`. The set used to be built from every
/// visible scheme, so one `String` key mixed this module's `otherwise` with the
/// Prelude's and a module that declared its own inherited the Prelude's
/// closed-ness. A predicate is asked per USE, so the answer comes from the
/// module that declares the name.
pub type IsCaf<'a> = &'a dyn Fn(&str) -> bool;

/// A name resolved the way §5.5.2 resolves it: in the SCOPE the question is
/// asked from, never in a flat map keyed by bare spelling.
///
/// A `Ref` carries its OWNER (`Expr::Ref(name, Some(module), _)`): the module
/// whose text the name was written in. A body copied out of the Prelude into a
/// program therefore still asks in the Prelude's scope, which is what keeps
/// `gcd a b = __gcd a b` referring to `Compiler.__gcd` rather than to a
/// program's own `__gcd`.
///
/// A flat `HashMap<String, Decl>` cannot express that: it answers ONE spelling
/// with ONE body, whichever module asks. MEASURED with one:
/// `__gcd a b = (99 :: Integer)` followed by `gcd 4 6` answered 99, because the
/// Prelude's copied body reached `ctx.get("__gcd")` and the map held the
/// program's declaration.
///
/// A LOCAL binding (`where`/`let`) is not a module declaration, so it is looked
/// up FIRST, in the scope the reducer is currently carrying. That is the one
/// thing a module alone cannot answer, and it is why the resolver carries a
/// local frame.
pub type Resolve<'a> = &'a dyn Fn(&str, crate::types::ty::ModuleId) -> Option<Decl>;

/// The module a name is declared by, asked in a scope. Separate from
/// [`Resolve`] because qualification needs the MODULE, not the body.
pub type OwnerOf<'a> =
    &'a dyn Fn(&str, Option<crate::types::ty::ModuleId>) -> crate::types::ty::ModuleId;

/// A resolver with a set of BOUND names removed.
///
/// A λ parameter and a pattern variable are BOUND, not DECLARED: there is no
/// `Decl` to answer with, and the correct answer is "stop looking". That is what
/// this frame says, and it is why the set is separate from the `where`/`let`
/// frame — those names DO have declarations.
///
/// The distinction is LEXICAL and only the pass holding the binder can make it.
/// `Expr::Ref(name, None, _)` means "written here", which covers BOTH a bound
/// variable and a declaration of the current module, so the module resolver
/// cannot tell them apart. MEASURED before this frame existed:
/// `x = 1.0 * 0.5; main = \x -> x` reduced the PARAMETER to the module's body.
fn with_shadow<'a>(
    outer: Resolve<'a>,
    bound: &'a std::collections::HashSet<String>,
) -> impl Fn(&str, crate::types::ty::ModuleId) -> Option<Decl> + 'a {
    move |name: &str, owner: crate::types::ty::ModuleId| {
        if bound.contains(name) {
            return None;
        }
        outer(name, owner)
    }
}

/// A resolver that answers from a LOCAL frame first (`where`/`let` bindings,
/// which are not module declarations) and from `outer` otherwise.
pub fn with_locals<'a>(
    outer: Resolve<'a>,
    locals: &'a HashMap<String, Decl>,
) -> impl Fn(&str, crate::types::ty::ModuleId) -> Option<Decl> + 'a {
    move |name: &str, owner: crate::types::ty::ModuleId| {
        locals.get(name).cloned().or_else(|| outer(name, owner))
    }
}

/// A module-aware resolver over `env`, with no local frame.
pub fn module_resolver<'a>(
    env: &'a crate::types::ty::TypeEnv,
) -> impl Fn(&str, crate::types::ty::ModuleId) -> Option<Decl> + 'a {
    move |name: &str, owner: crate::types::ty::ModuleId| {
        env.value_decl(name, owner).map(|(_, d)| d.clone())
    }
}

fn unary_reduct<'a>(
    callee: &'a Expr,
    resolve: Resolve<'a>,
    cafs: IsCaf<'_>,
) -> Option<(Option<&'a str>, String, Expr)> {
    match callee {
        Expr::Lambda { param, body, .. } if !param.bang => Some((
            None,
            param.name.clone().as_str().to_string(),
            (**body).clone(),
        )),
        Expr::Ref(name, owner, _) if !cafs(name) => {
            let decl = resolve(name.as_str(), *owner)?;
            if !decl.is_type_declaration() && !is_constrained_decl(&decl) {
                if let Expr::Lambda { param, body, .. } = decl.body() {
                    if !param.bang {
                        return Some((
                            Some(name.as_str()),
                            param.name.to_string(),
                            (**body).clone(),
                        ));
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
    resolve: Resolve<'_>,
    owner_of: OwnerOf<'_>,
    module: crate::types::ty::ModuleId,
    cafs: IsCaf<'_>,
    reducing: &mut HashSet<String>,
    cycle: &HashSet<String>,
    mode: Mode,
) -> Decl {
    if decl.is_type_declaration() {
        return decl.clone();
    }
    let name = decl.name().to_string();
    let in_reducing = !reducing.insert(name.clone());
    let reduced_body = reduce_expr(
        decl.body(),
        resolve,
        owner_of,
        module,
        cafs,
        reducing,
        cycle,
        mode,
    );
    let reduced_where: Vec<Decl> = decl
        .where_decls()
        .iter()
        .map(|d| reduce_decl(d, resolve, owner_of, module, cafs, reducing, cycle, mode))
        .collect();
    let result = match decl {
        Decl::Eval {
            module,
            name,
            sig,
            bang,
            span,
            wrote_params,
            ..
        } => Decl::Eval {
            module: *module,
            name: name.clone(),
            body: reduced_body,
            where_decls: reduced_where,
            sig: sig.clone(),
            bang: *bang,
            span: *span,
            // `wrote_params` is NOT a property of the BODY: it records how the
            // binding was SPELLED (`f x = e` versus `f = \x -> e`), which
            // §4.5.5's monomorphism restriction turns into different typing.
            // Reducing the body does not change the spelling, and hard-coding
            // `false` re-classified every `f x = …` definition as a simple
            // pattern binding: measured, `mk p v :: ProbeIx i => … = probeSize
            // p` became monomorphic, so `f = mk` stopped being an ambiguous
            // reference to a constrained definition and a program GHC rejects
            // compiled.
            wrote_params: *wrote_params,
        },
        _ => decl.clone(),
    };
    if !in_reducing {
        reducing.remove(&name);
    }
    result
}

/// Whether a declaration's signature has a higher-rank (nested `forall`)
/// parameter. Such a function is instantiated from the CALL SITE's types;
/// inlining its body in Complete mode would lose that call-site instantiation
/// and leave the result type generic, so it stays a call for lowering.
fn sig_has_nested_forall(decl: &Decl) -> bool {
    fn contains_forall(te: &crate::ast::TypeExpr) -> bool {
        match te {
            crate::ast::TypeExpr::TForall(_, _) => true,
            crate::ast::TypeExpr::TConstrained(_, inner) => contains_forall(inner),
            crate::ast::TypeExpr::TFunc(args, ret) => {
                args.iter().any(contains_forall) || contains_forall(ret)
            }
            crate::ast::TypeExpr::TApp(_, args) => args.iter().any(contains_forall),
            _ => false,
        }
    }
    let Some(sig) = decl.sig() else {
        return false;
    };
    fn after_root(te: &crate::ast::TypeExpr) -> &crate::ast::TypeExpr {
        match te {
            crate::ast::TypeExpr::TForall(_, inner)
            | crate::ast::TypeExpr::TConstrained(_, inner) => after_root(inner),
            other => other,
        }
    }
    match after_root(sig) {
        crate::ast::TypeExpr::TFunc(args, _) => args.iter().any(contains_forall),
        _ => false,
    }
}

fn reduce_expr(
    e: &Expr,
    resolve: Resolve<'_>,
    owner_of: OwnerOf<'_>,
    module: crate::types::ty::ModuleId,
    cafs: IsCaf<'_>,
    reducing: &mut HashSet<String>,
    cycle: &HashSet<String>,
    mode: Mode,
) -> Expr {
    match e {
        Expr::Ref(name, owner, _) => {
            // A name in the same recursion cycle is left as a reference:
            // inlining it here would put one body inside another while both also
            // exist on their own (measured: `odd2` unfolded into `even2`, 1941
            // characters, zero references left).
            if cycle.contains(name) {
                return e.clone();
            }
            if cafs(name) {
                // Closed top-level definition (CAF): keep the shared reference so
                // lowering can lift it once instead of duplicating state here.
                e.clone()
            } else if let Some(decl) = resolve(name, *owner) {
                if !decl.is_type_declaration()
                    && !decl.is_bang()
                    && !is_constrained_decl(&decl)
                    && !has_bang_param(&decl)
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
                    let out = reduce_expr(
                        decl.body(),
                        resolve,
                        owner_of,
                        module,
                        cafs,
                        reducing,
                        cycle,
                        mode,
                    );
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
        Expr::Apply { callee, arg, span } => {
            let reduced_args: Vec<Expr> = vec![reduce_expr(
                arg, resolve, owner_of, module, cafs, reducing, cycle, mode,
            )];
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
                let callee_owner = match callee.as_ref() {
                    Expr::Ref(_, owner, _) => *owner,
                    _ => module,
                };
                if let Some((decl_name, param, body)) = unary_reduct(callee, resolve, cafs) {
                    // Never inline ACROSS the cycle boundary — see the `Ref` arm.
                    if decl_name.is_some_and(|n| cycle.contains(n)) {
                        return Expr::Apply {
                            callee: Box::new(reduce_expr(
                                callee, resolve, owner_of, module, cafs, reducing, cycle, mode,
                            )),
                            arg: Box::new(reduced_args[0].clone()),
                            span: *span,
                        };
                    }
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
                    let self_recursive = decl_name
                        .is_some_and(|n| resolve(n, module).is_some_and(|d| is_self_recursive(&d)));
                    // The SAME inlining guards the named arm applies. This arm
                    // used to omit `has_bang_param` and `needs_caller_type`, so a
                    // bang parameter lost its entry force and a field-bound
                    // `let` lost the caller's expected type — the two arms
                    // disagreeing about one decision.
                    let decl = decl_name.and_then(|n| resolve(n, module));
                    let decl = decl.as_ref();
                    let too_big =
                        decl.is_some_and(|d| !d.is_type_declaration() && !is_inlinable(&d));
                    let bang_param = decl.is_some_and(has_bang_param);
                    let needs_type = decl.is_some_and(needs_caller_type);
                    let rank_n =
                        decl.is_some_and(sig_has_nested_forall) && decl_name != Some("runST");
                    if param != "_"
                        && !recursive
                        && !self_recursive
                        && !too_big
                        && !bang_param
                        && !needs_type
                        && !rank_n
                    {
                        let mut subst = HashMap::new();
                        subst.insert(param.to_string(), reduced_args[0].clone());
                        // PUT THE NAME ON THE PATH while its body is expanded.
                        //
                        // `reducing` tracked only the TOP-LEVEL declaration being
                        // reduced, so a MUTUAL chain was invisible: `entry = even
                        // 4.0` expands `even`'s body, which calls `odd`, which
                        // expands `odd`'s body, which calls `even` again — and at
                        // every step `reducing` was still `{"entry"}`, so neither
                        // name ever looked recursive. Measured: 1227 inline steps
                        // and then a stack overflow (8 MB), while the single
                        // self-recursive `rep g x = cons x (rep g x)` was already
                        // caught by `is_self_recursive`.
                        let owner = decl_name.map(str::to_string);
                        let was_present =
                            owner.as_ref().is_some_and(|n| !reducing.insert(n.clone()));
                        let inlined = reduce_expr(
                            &substitute(&body, &subst),
                            resolve,
                            owner_of,
                            module,
                            cafs,
                            reducing,
                            cycle,
                            mode,
                        );
                        if let Some(n) = owner {
                            if !was_present {
                                reducing.remove(&n);
                            }
                        }
                        return inlined;
                    }
                }
            }
            // Only a NAMED callee can be a definition to inline. Anything else
            // (a projection, a lambda that the unary reduction above did not
            // consume, a call result) is an opaque closure application the
            // runtime dispatches, so it is left in place.
            let Expr::Ref(name, _, _) = callee.as_ref() else {
                return Expr::apply_to(
                    reduce_expr(
                        callee, resolve, owner_of, module, cafs, reducing, cycle, mode,
                    ),
                    reduced_args,
                    *span,
                );
            };
            // A class-constrained definition keeps its call: the class variable
            // is solved at this call site during lowering, which β-substitutes
            // the body with the parameter bindings in scope.
            if resolve(name, module).is_some_and(|d| is_constrained_decl(&d)) {
                return Expr::apply_to(callee.as_ref().clone(), reduced_args, *span);
            }
            // Closure-valued applications (`add2 = adder 2.0`) are runtime
            // dispatches on closure values: leave the Apply in place so
            // lowering emits a `ValueCallFunc`. β-reducing a closure body would
            // drop the applied arguments.
            if is_closure_def(resolve, module, name, &mut HashSet::new()) {
                return Expr::apply_to(callee.as_ref().clone(), reduced_args, *span);
            }
            // Complete mode is lazy by default (no bang patterns): EVERY call
            // to a definition that binds parameters suspends as a thunk —
            // whether the call site is `main` or inside another function.
            // β-reducing here would force the call eagerly, diverging from the
            // lazy semantics and breaking recursion (a call from `main` must
            // behave exactly like a call from any other function). Leave the
            // Apply for lowering to build the closure + `ValueCallLazy`.
            if mode == Mode::Complete
                && resolve(name, module).is_some_and(|d| !d.is_type_declaration() && d.arity() > 0)
            {
                return Expr::apply_to(callee.as_ref().clone(), reduced_args, *span);
            }
            if let Some(decl) = resolve(name, module) {
                let decl = &decl;
                if decl.is_type_declaration() {
                    // Type declarations aren't signal definitions — keep the
                    // application as-is rather than inlining a sentinel body.
                    Expr::apply_to(callee.as_ref().clone(), reduced_args, *span)
                } else if has_bang_param(decl) {
                    // A bang parameter forces its argument on entry. Inlining
                    // the body would drop that force (the argument may be
                    // unused in the body), so the call is left for lowering to
                    // dispatch through the closure fragment — which is also the
                    // only path that knows the definition's parameter types
                    // (a bang parameter keeps its signature type instead of the
                    // scalar default).
                    Expr::apply_to(callee.as_ref().clone(), reduced_args, *span)
                } else if reducing.contains(name) {
                    // Recursion (complete mode): a call to a decl currently on
                    // the β-reduction path. Leave the Apply for lowering to
                    // suspend as a lazy thunk — inlining would recurse forever.
                    Expr::apply_to(callee.as_ref().clone(), reduced_args, *span)
                } else if !is_inlinable(decl) {
                    // Inlining is BOUNDED, like GHC's `-fmax-inline-*`. A body
                    // past the threshold stays a call: the closure path
                    // dispatches it, and the reducer does not copy the tree into
                    // every call site (measured: an unbounded reducer expanded
                    // `instance Monad IO`'s `bind` once per `do` statement, five
                    // fragments each).
                    Expr::apply_to(callee.as_ref().clone(), reduced_args, *span)
                } else if needs_caller_type(decl) {
                    // The body contains a field-bound `let` (`apply k x = let u
                    // = k.unKleisli in u x`). Its projection is typed only by the
                    // CALL SITE's expected type, so inlining it here would
                    // substitute a body whose field has no type to project from —
                    // measured as `cannot resolve method 'return' of 'Monad': the
                    // expected type is not concrete` on the Kleisli arrow tower.
                    // Keep the call; lowering dispatches it with the expectation
                    // in hand.
                    Expr::apply_to(callee.as_ref().clone(), reduced_args, *span)
                } else if is_self_recursive(decl) {
                    // A SELF-referential definition can never be inlined: the
                    // substituted body re-creates the very call being reduced,
                    // and the `reducing` guard is released between steps, so the
                    // expansion restarts instead of terminating (OD-72). Leave
                    // the call for lowering, which suspends it as a lazy thunk.
                    Expr::apply_to(callee.as_ref().clone(), reduced_args, *span)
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
                        crate::types::ty::peel_lambda_nest(np, decl.body());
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
                    // The leftover arguments are re-applied one `App` at a
                    // time, so `apply_to` builds the chain.
                    let wrapped = if reduced_args.len() > np {
                        let leftover = reduced_args[np..].to_vec();
                        match inlined {
                            Expr::Ref(inner_name, _, _) => Expr::apply_to(
                                Expr::Ref(inner_name, module, *span),
                                leftover,
                                *span,
                            ),
                            // A nullary func-value decl whose body is not a `Ref`
                            // (a field projection, a lambda, an application
                            // chain): re-apply the leftover arguments to the
                            // inlined callee so they are not dropped
                            // (`let u = k.f in u x`).
                            other => Expr::apply_to(other, leftover, *span),
                        }
                    } else {
                        inlined
                    };
                    // Recursively reduce the inlined body (may contain more
                    // calls). Guard `name` so a recursive reference inside the
                    // inlined body is left for lowering instead of re-inlined.
                    let in_reducing_here = !reducing.insert(name.clone());
                    let reduced_inlined = reduce_expr(
                        &wrapped, resolve, owner_of, module, cafs, reducing, cycle, mode,
                    );
                    if !in_reducing_here {
                        reducing.remove(name);
                    }
                    reduced_inlined
                }
            } else {
                // Builtin, math, or unknown — leave as-is
                Expr::apply_to(callee.as_ref().clone(), reduced_args, *span)
            }
        }
        Expr::Let { decls, body, span } => {
            // Reduce let decls, build context, reduce body
            let reduced_decls: Vec<Decl> = decls
                .iter()
                .map(|d| reduce_decl(d, resolve, owner_of, module, cafs, reducing, cycle, mode))
                .collect();
            // A binding read MORE THAN ONCE is a shared COMPUTATION, not a
            // substitution. MEASURED on GHC 9.10.3, `let v = 2 + 3 in v + v`
            // computes the sum ONCE and reads the result twice; inlining it into
            // both uses runs the arithmetic twice and, for an `error`, faults
            // twice.
            //
            // Only a NON-LAMBDA RHS needs this: `let f = \x -> …` inlines to the
            // lambda itself, and a use cannot duplicate a lambda into WORK.
            //
            // The decision is made ONCE per group, over the group's other bodies
            // as well as the body, because a sibling may be the second reader.
            // It is then enforced by putting the names on `reducing`: the `Ref`
            // arm treats "already on the path" as "do not inline", so every use
            // keeps naming the binding and the `let` node survives with them.
            let group: HashSet<&str> = decls.iter().map(|d| d.name()).collect();
            let shared: Vec<String> = decls
                .iter()
                .filter(|d| crate::types::infer::leading_lambda_count(d.body()) == 0)
                .filter(|d| {
                    let name = d.name();
                    let readers = occurrences(body, name)
                        + decls
                            .iter()
                            .filter(|other| other.name() != name)
                            .map(|other| occurrences(other.body(), name))
                            .sum::<usize>();
                    // A cyclic group is already kept; a self-reference is
                    // recursion, not a shared read.
                    readers > 1 && !group_mentions(d, &group)
                })
                .map(|d| d.name().to_string())
                .collect();
            let held: Vec<String> = shared
                .iter()
                .filter(|n| reducing.insert((*n).clone()))
                .cloned()
                .collect();
            // A `let`/`where` group binds LOCALLY — those names are not module
            // declarations, so they are layered ABOVE the module resolver and
            // answer first (§3.17: an inner binding shadows an outer one).
            let locals = defs_map(&reduced_decls);
            let let_resolve = with_locals(resolve, &locals);
            let reduced_body = reduce_expr(
                body,
                &let_resolve,
                owner_of,
                module,
                cafs,
                reducing,
                cycle,
                mode,
            );
            for n in &held {
                reducing.remove(n);
            }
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
            let cyclic = decls.iter().any(|d| group_mentions(d, &group));
            let keep = cyclic
                || !shared.is_empty()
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
            Box::new(reduce_expr(
                inner, resolve, owner_of, module, cafs, reducing, cycle, mode,
            )),
            *span,
        ),
        // An annotation is transparent to β-reduction: the node stays (it is
        // still needed by inference, which runs after this pass) but the inner
        // expression must be reduced exactly as if the annotation were absent,
        // so a call under `:: T` inlines like any other.
        Expr::Annot { expr, ty, span } => Expr::Annot {
            expr: Box::new(reduce_expr(
                expr, resolve, owner_of, module, cafs, reducing, cycle, mode,
            )),
            ty: ty.clone(),
            span: *span,
        },
        Expr::Lambda { param, body, span } => {
            // A lambda rebinds its parameter inside the body: drop it from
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
            let mut levels: Vec<(crate::ast::Param, crate::error::Span)> = Vec::new();
            // The λ-levels SHADOW their parameters, so those names must not reach
            // the module resolver while their level's body is reduced. A
            // parameter is not a declaration and not a local `where` binding, so
            // the exclusion has to be explicit — MEASURED: with the resolver
            // carried unchanged, `x = 1.0 * 0.5; main = \x -> x` reduced the
            // parameter to the MODULE's `x` body, because the inner `Ref` carries
            // no owner and the resolver happily answered the spelling.
            // EVERY level's parameter is bound in the innermost body, so the
            // set is collected over the WHOLE chain before any reduction runs.
            let mut bound: HashSet<String> = HashSet::new();
            bound.insert(param.name.clone());
            {
                let mut probe: &Expr = body;
                while let Expr::Lambda {
                    param: p, body: b, ..
                } = probe
                {
                    bound.insert(p.name.clone());
                    probe = b;
                }
            }
            let resolve = with_shadow(resolve, &bound);
            let mut cur_body: &Expr = body;
            let mut cur_param = (**param).clone();
            let mut cur_span = *span;
            loop {
                levels.push((cur_param, cur_span));
                // Only a PURE lambda chain continues the loop: the body of the
                // last level is reduced normally.
                match cur_body {
                    Expr::Lambda {
                        param: inner_param,
                        body: inner_body,
                        span: inner_span,
                    } => {
                        cur_param = (**inner_param).clone();
                        cur_span = *inner_span;
                        cur_body = inner_body;
                    }
                    _ => break,
                }
            }
            let mut reduced = reduce_expr(
                cur_body, &resolve, owner_of, module, cafs, reducing, cycle, mode,
            );
            for (level_param, level_span) in levels.into_iter().rev() {
                reduced = Expr::Lambda {
                    param: Box::new(level_param),
                    body: Box::new(reduced),
                    span: level_span,
                };
            }
            reduced
        }
        Expr::Match {
            scrutinee,
            arms,
            span,
        } => {
            // A match-arm binding shadows an outer name of the same spelling:
            // drop it from the reduction context while descending into the arm
            // body. A local `let` binding (or a λ parameter) with the same
            // spelling must not be inlined into the arm: `let xs = ... in case k
            // of { (_ : xs) -> head xs }` has an ARM-local `xs`, and reducing it
            // through the outer `xs` turned `head (tail xs)` into `head xs`.
            // Reducing the scrutinee β-reduces decl calls inside it (a
            // `match (apply ...) of` scrutinee inlines `apply`), so lowering
            // never sees a λ-decl call whose params it cannot bind.
            let scrutinee_red = reduce_expr(
                scrutinee, resolve, owner_of, module, cafs, reducing, cycle, mode,
            );
            let reduced_arms: Vec<MatchArm> = arms
                .iter()
                .map(|arm| {
                    let bound: HashSet<String> = crate::reduce::pattern_vars(&arm.pattern)
                        .into_iter()
                        .collect();
                    let arm_resolve = with_shadow(resolve, &bound);
                    let guards = arm
                        .guards
                        .iter()
                        .map(|(gs, b)| {
                            let mut out = Vec::with_capacity(gs.len());
                            let mut gbound: HashSet<String> = bound.clone();
                            for g in gs {
                                match g {
                                    crate::ast::Guard::Bool(e) => {
                                        let re = {
                                            let gr = with_shadow(resolve, &gbound);
                                            reduce_expr(
                                                e, &gr, owner_of, module, cafs, reducing, cycle,
                                                mode,
                                            )
                                        };
                                        out.push(crate::ast::Guard::Bool(re));
                                    }
                                    crate::ast::Guard::Pat(p, e) => {
                                        let re = {
                                            let gr = with_shadow(resolve, &gbound);
                                            reduce_expr(
                                                e, &gr, owner_of, module, cafs, reducing, cycle,
                                                mode,
                                            )
                                        };
                                        out.push(crate::ast::Guard::Pat(p.clone(), re));
                                        for v in crate::reduce::pattern_vars(p) {
                                            gbound.insert(v);
                                        }
                                    }
                                    crate::ast::Guard::Let(ds) => {
                                        let rds: Vec<crate::ast::Decl> = ds
                                            .iter()
                                            .map(|d| {
                                                if d.is_type_declaration() {
                                                    d.clone()
                                                } else {
                                                    crate::ast::Decl::Eval {
                                                        module: d.module(),
                                                        name: d.name().to_string(),
                                                        body: reduce_expr(
                                                            d.body(),
                                                            &arm_resolve,
                                                            owner_of,
                                                            module,
                                                            cafs,
                                                            reducing,
                                                            cycle,
                                                            mode,
                                                        ),
                                                        where_decls: d.where_decls().to_vec(),
                                                        sig: d.sig().cloned(),
                                                        bang: d.is_bang(),
                                                        wrote_params: d.wrote_params(),
                                                        span: d.body().span(),
                                                    }
                                                }
                                            })
                                            .collect();
                                        for d in &rds {
                                            if !d.is_type_declaration() {
                                                gbound.insert(d.name().to_string());
                                            }
                                        }
                                        out.push(crate::ast::Guard::Let(rds));
                                    }
                                }
                            }
                            let br = with_shadow(resolve, &gbound);
                            (
                                out,
                                reduce_expr(b, &br, owner_of, module, cafs, reducing, cycle, mode),
                            )
                        })
                        .collect();
                    MatchArm {
                        pattern: arm.pattern.clone(),
                        guards,
                        span: arm.span,
                    }
                })
                .collect();
            Expr::Match {
                scrutinee: Box::new(scrutinee_red),
                arms: reduced_arms,
                span: *span,
            }
        }
        _ => e.clone(),
    }
}

/// β-reduce all user-defined function calls in the program, keeping references
/// to closed top-level definitions (`cafs`) un-inlined.
///
/// CAFs (closed top-level `Decl::Eval`s with zero signal inputs and zero
/// λ-parameters) are shared state: duplicating their body at each use site
/// would fork the stateful process. They are left as `Expr::Ref`s so lowering
/// can lift them once and route multiple consumers to the single instance.
/// Open blocks (macros) are still inlined as before.
pub fn reduce_with_cafs(
    program: &Module,
    env: &crate::types::ty::TypeEnv,
    module: crate::types::ty::ModuleId,
    cafs: IsCaf<'_>,
) -> Module {
    reduce_with_cafs_mode(program, env, module, cafs, program.mode)
}

/// Like [`reduce_with_cafs`], carrying the evaluation mode. The mode is
/// preserved on the returned program; a later task uses it for mode-aware
/// reduction (recursion-aware CAF extraction in `complete` mode).
pub fn reduce_with_cafs_mode(
    program: &Module,
    env: &crate::types::ty::TypeEnv,
    module: crate::types::ty::ModuleId,
    cafs: IsCaf<'_>,
    mode: Mode,
) -> Module {
    let mut reducing: HashSet<String> = HashSet::new();
    let top_ctx: HashMap<String, Decl> = program
        .decls
        .iter()
        .map(|d| (d.name().to_string(), d.clone()))
        .collect();

    // η-REDUCTION FIRST, on the declarations as written.
    //
    // `\x -> e` where `x` is not free in `e` and where `e` is a PURE, TOTAL
    // expression is `e`: the parameter is accepted and discarded, so binding it
    // buys nothing and costs a fragment, a capture record and an application at
    // every call. GHC's own STG shows the opposite treatment for a DELAYED
    // subexpression (`sat = {captures} \u [] …`) — it creates a closure — but
    // that is a lambda it KEEPS, whereas this pass removes a lambda the LANGUAGE
    // never asked for.
    //
    // It runs BEFORE inlining because inlining COPIES bodies: reducing after the
    // copy would do the same work once per call site.
    //
    // The proof obligation is stated by `eta_reducible` and is deliberately
    // narrow — see its doc for what "pure and total" can mean here.
    let eta_reduced: Vec<Decl> = program.decls.iter().map(eta_reduce_decl).collect();

    let top_ctx: HashMap<String, Decl> = {
        // The context the reducer consults must be the η-REDUCED one, or a call
        // site would inline the λ this pass just removed.
        let mut ctx = top_ctx;
        for d in &eta_reduced {
            ctx.insert(d.name().to_string(), d.clone());
        }
        ctx
    };

    // WHICH NAMES RECURSE WITH WHICH, computed once over the module's own
    // declarations. A body is never inlined ACROSS a cycle boundary: measured,
    // `even2` had `odd2` unfolded into it (1941 characters, zero `odd2`
    // references left) while `odd2` kept its own body, so ONE body existed in two
    // forms and lowering counted λs on one while applying arguments from the
    // other — a mutual-recursion program faulted on an absent operand.
    let cycles = recursive_names(&top_ctx);

    // THE SCOPE OF EVERY QUESTION IS THE MODULE THAT WROTE THE TEXT, never a map
    // keyed by bare spelling. `program.decls` holds only THIS module's
    // declarations, so a map built from it answered the Prelude's copied body
    // (`gcd a b = __gcd a b`) with the PROGRAM's `__gcd` — MEASURED: 99 for
    // `gcd 4 6`. Resolution through the module graph is what §5.5.2 already
    // means everywhere else.
    //
    // A `where`/`let` group is layered above it per declaration (`with_locals`),
    // because those names are not module declarations.
    let module_resolve = module_resolver(env);
    let qualify_at = |body: &Expr, owner, bound: &HashSet<String>| {
        crate::lower::qualify_body(body, owner, env, bound)
    };
    let owner_of: OwnerOf<'_> = &|name: &str, owner: Option<crate::types::ty::ModuleId>| {
        env.value_decl(name, owner.unwrap_or(module))
            .map(|(m, _)| m)
            .unwrap_or(module)
    };

    let mut reduced_decls: Vec<Decl> = Vec::new();
    for decl in &eta_reduced {
        let empty: HashSet<String> = HashSet::new();
        let cycle = cycles.get(decl.name()).unwrap_or(&empty);
        let locals = defs_map(decl.where_decls());
        let resolve = with_locals(&module_resolve, &locals);
        let d = reduce_decl(
            decl,
            &resolve,
            owner_of,
            module,
            cafs,
            &mut reducing,
            cycle,
            mode,
        );
        reduced_decls.push(d);
    }
    // A second pass, so a reference to a definition the first pass rewrote sees
    // the rewritten body. The scope question is the same one, asked again.
    let mut result = Module {
        // The reducer rewrites DECLARATIONS; the module's identity travels with
        // them, so a reduced program is still the module that was parsed —
        // including its SURFACE, which is a property of the header, not of the
        // bodies the reducer rewrites.
        module: program.module.clone(),
        exports: program.exports.clone(),
        // The header's §5.2 form-2 member lists travel with the surface for the
        // same reason the flat names do: they ARE the surface, and the reducer
        // rewrites bodies, not headers.
        export_members: program.export_members.clone(),
        // The imports travel with the module for the same reason its surface
        // does: they are part of its header, and the bodies the reducer rewrites
        // are read in the scope those imports create.
        imports: program.imports.clone(),
        decls: Vec::new(),
        mode: program.mode,
        mode_explicit: program.mode_explicit,
    };
    for decl in &reduced_decls {
        let locals = defs_map(decl.where_decls());
        let resolve = with_locals(&module_resolve, &locals);
        let empty: HashSet<String> = HashSet::new();
        let cycle = cycles.get(decl.name()).unwrap_or(&empty);
        result.decls.push(reduce_decl(
            decl,
            &resolve,
            owner_of,
            module,
            cafs,
            &mut reducing,
            cycle,
            mode,
        ));
    }
    result
}

/// β-reduce all user-defined function calls in the program.
///
/// After this pass, no `Apply` node targets a user-defined function.
/// `let` blocks with all decls inlined collapse to their reduced body.
/// With no CAF set, every closed top-level local is inlined (back-compat
/// for callers that do not distinguish CAFs).
pub fn reduce(
    program: &Module,
    env: &crate::types::ty::TypeEnv,
    module: crate::types::ty::ModuleId,
) -> Module {
    reduce_with_cafs(program, env, module, &|_: &str| false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::tokenize;
    use crate::parser;
    use crate::types::infer::infer_module;

    fn reduced_body(src: &str) -> Expr {
        // THE MODE IS PART OF THE QUESTION.
        //
        // Inlining an arity-0 top-level definition is a REALTIME behaviour: the
        // acyclic, thunk-free track has no reason to keep a shared reference. A
        // CAF is DEFINED as a zero-λ binding, so under Haskell 2010 the same
        // definition (`sq x = x * x` builds a λ) is NOT a CAF and is left alone.
        // These tests are about the inlining decision, so they ask for the mode
        // that makes the decision — asking for the default made them measure
        // whichever mode happened to be default.
        //
        // A headerless file IS `module Main` (Haskell 2010 §5.1), whose scalar
        // `main` owes `IO t` — the ENTRY contract trips before the rewriting
        // these tests exist to exercise. Declaring a LIBRARY module sidesteps it
        // for the same reason `caf_names` does.
        let src = fixture_src(src);
        let tokens = tokenize(&src).unwrap();
        let mut program = parser::parse(&tokens, src.as_bytes()).unwrap();
        // `Rill` is an ordinary module the source IMPORTS (§5.3); these fixtures
        // spell only their own declarations.
        crate::add_import(&mut program, crate::tests::CATALOG_MODULE);
        let typed = infer_module(&program, program.mode).unwrap();
        let reduced = reduce(&program, &typed.type_env, typed.module);
        let main = reduced.decl_named("main").unwrap();
        main.body().clone()
    }

    /// The closed-definition names of `src`, typed as a LIBRARY module.
    ///
    /// The header is load-bearing for the same reason it is everywhere else in
    /// these tests: a file with none IS `module Main` (Haskell 2010 §5.1), so a
    /// scalar `main` in it owes `IO t` and every reduce test would trip the
    /// ENTRY contract before reaching the rewriting this module exists to do.
    /// The source these fixtures parse: a LIBRARY module under `realtime`.
    ///
    /// The mode is part of the fixture because the inlining contract these tests
    /// pin belongs to it (an arity-0 binding is a CAF only on the thunk-free
    /// track). Built in ONE place so the CAF set and the program can never be
    /// typed under different modes.
    fn fixture_src(body: &str) -> String {
        format!("{{-# MODE realtime #-}}\nmodule Test where\n{body}")
    }

    fn caf_names(src: &str) -> std::collections::HashSet<String> {
        let src = fixture_src(src);
        let tokens = tokenize(&src).unwrap();
        let mut program = parser::parse(&tokens, src.as_bytes()).unwrap();
        // `Rill` is an ordinary module the source IMPORTS (§5.3); these fixtures
        // spell only their own declarations.
        crate::add_import(&mut program, crate::tests::CATALOG_MODULE);
        let typed = infer_module(&program, program.mode).unwrap();
        // The CAF set as a test fixture: a projection of THIS module's schemes.
        let names: Vec<String> = typed
            .type_env
            .own_bodies(typed.module)
            .iter()
            .filter(|d| typed.type_env.is_caf(d.name(), typed.module))
            .map(|d| d.name().to_string())
            .collect();
        names.into_iter().collect()
    }

    fn reduced_with_cafs(src: &str) -> Module {
        // Same LIBRARY module as `caf_names` — the CAF set and the program must
        // be typed in the SAME module, or every name in the set is unknown.
        // `realtime` for the same reason `reduced_body` asks for it: these tests
        // pin the INLINING contract, and under Haskell 2010 an arity-0 binding is
        // a lambda rather than a CAF.
        let src = fixture_src(src);
        let tokens = tokenize(&src).unwrap();
        let mut program = parser::parse(&tokens, src.as_bytes()).unwrap();
        // `Rill` is an ordinary module the source IMPORTS (§5.3); these fixtures
        // spell only their own declarations.
        crate::add_import(&mut program, crate::tests::CATALOG_MODULE);
        let typed = infer_module(&program, program.mode).unwrap();
        let cafs = caf_names(
            src.strip_prefix("{-# MODE realtime #-}\nmodule Test where\n")
                .unwrap_or(&src),
        );
        reduce_with_cafs(&program, &typed.type_env, typed.module, &|n: &str| {
            cafs.contains(n)
        })
    }

    fn contains_name(e: &Expr, name: &str) -> bool {
        match e {
            Expr::Ref(n, _, _) => n == name,
            Expr::Apply { callee, arg, .. } => {
                contains_name(callee.as_ref(), name) || contains_name(arg.as_ref(), name)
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
                Expr::Apply { callee, arg, .. } => match callee.as_ref() {
                    Expr::Ref(n, _, _) => Some((n.as_str(), vec![arg.as_ref()])),
                    _ => {
                        let (n, mut all) = head(callee)?;
                        all.push(arg.as_ref());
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
            matches!(args[0], Expr::NumericLit(crate::ast::NumericLit::Fractional(_, t), _) if t == lhs_v),
            "left operand of `{op}` must be {lhs_v}, got {e:?}"
        );
        assert!(
            matches!(args[1], Expr::NumericLit(crate::ast::NumericLit::Fractional(_, t), _) if t == rhs_v),
            "right operand of `{op}` must be {rhs_v}, got {e:?}"
        );
    }

    #[test]
    fn caf_ref_is_not_inlined() {
        // c = 440.0 is a closed top-level local (CAF): main must keep the shared
        // reference `c` instead of inlining the constant at both use sites.
        let reduced = reduced_with_cafs("c = 440.0; main = c + c");
        let main = reduced.decl_named("main").unwrap();
        assert!(contains_name(main.body(), "c"));
    }

    #[test]
    fn non_caf_local_is_still_inlined() {
        // gain x = x * 0.5 is open (1 λ-parameter) — a macro. After reduce, no
        // `gain` reference may remain in main.
        let reduced = reduced_with_cafs("gain x = x * 0.5; main = gain 2.0");
        let main = reduced.decl_named("main").unwrap();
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
            Expr::Ref(name, _, _) => assert_eq!(name, "lowpass"),
            other => panic!("expected the lowpass builtin chain, got {other:?}"),
        }
    }

    #[test]
    fn decl_ref_does_not_panic() {
        // A bare reference to a type declaration must not be inlined as a
        // signal body (declarations have no body to inline) — it stays a Ref.
        // A LIBRARY module: a headerless file is `Main`, whose `main` owes `IO t`
        // (Haskell 2010 §5.1), and the ENTRY contract would fire before the
        // reference this test pins is ever reduced.
        let src = "module Test where\ndata Point = Point { x :: Double }\nmain = Point";
        let tokens = tokenize(src).unwrap();
        let program = parser::parse(&tokens, src.as_bytes()).unwrap();
        let typed = infer_module(&program, program.mode).unwrap();
        let reduced = reduce(&program, &typed.type_env, typed.module);
        assert!(matches!(
            reduced.decl_named("main").unwrap().body(),
            Expr::Ref(name, _, _) if name == "Point"
        ));
    }

    /// η reduces `\x -> f x` to `f` ONLY when `f` is provably pure and total.
    ///
    /// The three cases below are the whole rule: a total target reduces, an
    /// IGNORED parameter does not (that would change the type: `\x -> 1.0` is
    /// `a -> Double`, `1.0` is `Double`), and a non-total target does not (the
    /// bottom would move in time).
    #[test]
    fn eta_reduces_only_a_total_redex() {
        // `g = \x -> abs x` — `abs` is a Prelude name, which this pass cannot
        // prove total, so it must NOT reduce. A locally total `g` must.
        let src = "module Test where\ntotal = 1.0\nf = \\x -> total\nmain = f";
        let tokens = tokenize(src).unwrap();
        let program = parser::parse(&tokens, src.as_bytes()).unwrap();
        let typed = infer_module(&program, program.mode).unwrap();
        let reduced = reduce(&program, &typed.type_env, typed.module);
        // `\x -> total` is NOT a redex: `total` does not APPLY `x`.
        let f = reduced.decl_named("f").expect("f");
        assert!(
            matches!(f.body(), Expr::Lambda { .. }),
            "an ignored parameter must NOT be reduced (it changes the type): {:?}",
            f.body()
        );

        // `\x -> g x` with a total `g` IS a redex.
        // `eta_reduce_decl` is the pass itself. Applying it to the PARSED
        // declaration (before β-reduction) is the real order — after inlining,
        // `g` would already have been substituted and the redex would be gone.
        let src = "g = 1.0;\nf = \\x -> g x;\nmain = f;";
        let tokens = tokenize(src).unwrap();
        let program = parser::parse(&tokens, src.as_bytes()).unwrap();
        let ctx: HashMap<String, Decl> = program
            .decls
            .iter()
            .map(|d| (d.name().to_string(), d.clone()))
            .collect();
        let reduced = Module {
            module: program.module.clone(),
            exports: program.exports.clone(),
            export_members: Vec::new(),
            imports: Vec::new(),
            decls: program
                .decls
                .iter()
                .map(|d| eta_reduce_body(d, &ctx))
                .collect(),
            mode: program.mode,
            mode_explicit: program.mode_explicit,
        };
        let f = reduced.decl_named("f").expect("f");
        assert!(
            !matches!(f.body(), Expr::Lambda { .. }),
            "a total η-redex must reduce to its target, got: {:?}",
            f.body()
        );
    }

    #[test]
    fn lambda_param_shadows_local_def() {
        // x = 1.0 * 0.5; main = fn x -> x  →  the outer `x` must NOT be inlined
        // into the lambda body (the param shadows it).
        // The OUTER `x` must not be inlined into the lambda body. Declared in a
        // LIBRARY module the name IS a module declaration, so the local frame is
        // what tells the two apart — which is exactly the shadowing this pins.
        let body = reduced_body(r"x = 1.0 * 0.5; main = \x -> x");
        match &body {
            Expr::Lambda {
                param, body: inner, ..
            } => {
                assert_eq!(param.name, "x");
                assert!(matches!(inner.as_ref(), Expr::Ref(name, _, _) if name == "x"));
            }
            other => panic!("expected Lambda, got {other:?}"),
        }
    }
}
