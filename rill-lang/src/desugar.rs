//! The single desugaring pass that turns the parser's equation surface into
//! core AST nodes.
//!
//! Haskell 2010 gives a binding several surface spellings that all mean the
//! same thing once the sugar is removed:
//!
//! | Surface (Haskell 2010) | Core form produced here |
//! |---|---|
//! | `f p1 p2 \| g1 = e1 \| g2 = e2` (§4.4.3.1) | an [`Expr::Match`] arm holding one `(guard, body)` alternative per guard |
//! | `f 0.0 = e; f x = x` (§4.4.3.1) | a chain of [`Expr::Match`] nodes over the formal parameters |
//! | `f x = e where { d }` (§4.4.3.3) | `\x -> let { d } in e` |
//! | `f :: T; f x = e` (§4.4.1) | the signature attached to the binding |
//!
//! [`Expr::Match`] is the language's ONLY branching form, so guards and
//! equation sets reduce to it — exactly the System FC / GHC Core model, where
//! `case` is primitive and everything else is sugar over it. The pass runs
//! ONCE, between parsing and inference (`crate::compile_to_ir_entry`), so
//! inference and lowering never learn about guards, argument patterns or
//! `where`.
//!
//! This is also why the parser keeps a single equation record
//! ([`Decl::Equations`]) for every head it cannot express as the plain
//! `f x = e` shape: the `case`-arm construction for equations lives HERE and
//! nowhere else. The `case` EXPRESSION parser builds its arms directly from
//! source text, so the two paths never overlap.

use std::collections::HashMap;

use crate::ast::{Decl, DoStmt, Equation, Expr, MatchArm, Module, Param, Pattern, TypeExpr};
use crate::error::{CompileError, Span};

/// Rewrite every equation-surface construct in `program` into the core AST.
///
/// Runs after parsing and before inference.
pub fn desugar_program(
    program: &mut Module,
    owner: crate::types::ty::ModuleId,
) -> Result<(), CompileError> {
    program.decls = desugar_decls(std::mem::take(&mut program.decls), owner)?;
    // Every desugaring above BUILDS applications of its own: `do` becomes
    // `bind action (\x -> …)`, guarded equations become matches, operator
    // sections become lambdas. Those nodes are created after the parser's
    // currying pass ran, so they must be curated too — otherwise a reserved
    // kernel spelling inside a `do` statement stays a plain `Ref` to a user
    // definition of that spelling, and the language's own bottom becomes
    // shadowable (`__fault "boom"` silently returned the user's `99`).
    //
    // `curry_expr` is idempotent: an already-unary `Apply` has nothing to
    // split, and a `Kernel` node has no name to rebind.
    let mut counter = 0usize;
    rewrite_literal_patterns_decls(&mut program.decls, owner, &mut counter);
    crate::parser::curry_program(program);
    Ok(())
}

/// Haskell 2010 §3.17.2: a literal pattern (`k` numeric, character, or string)
/// matches `v` iff `v == k`, where `(==)` is overloaded at the pattern's type.
/// The translation is uniform for every literal kind: bind the scrutinee to a
/// fresh variable and test `fresh == k` in the arm's guard. The static class
/// constraints (`Num`/`Fractional`, and `Eq` from the test) then fall out of
/// the ordinary typing of `(==)` and the literal — no constructor pattern over
/// an unlifted representation constructor is ever produced.
fn rewrite_literal_patterns_decls(
    decls: &mut [Decl],
    owner: crate::types::ty::ModuleId,
    counter: &mut usize,
) {
    for d in decls.iter_mut() {
        match d {
            Decl::Eval {
                body, where_decls, ..
            } => {
                rewrite_literal_patterns_decls(where_decls, owner, counter);
                rewrite_literal_patterns_expr(body, owner, counter);
            }
            Decl::Class { defaults, .. } => {
                for (_, body) in defaults.iter_mut() {
                    rewrite_literal_patterns_expr(body, owner, counter);
                }
            }
            Decl::Instance { method_bodies, .. } => {
                for (_, body) in method_bodies.iter_mut() {
                    rewrite_literal_patterns_expr(body, owner, counter);
                }
            }
            _ => {}
        }
    }
}

fn rewrite_literal_patterns_expr(
    e: &mut Expr,
    owner: crate::types::ty::ModuleId,
    counter: &mut usize,
) {
    match e {
        Expr::Apply { callee, arg, .. } => {
            rewrite_literal_patterns_expr(callee, owner, counter);
            rewrite_literal_patterns_expr(arg, owner, counter);
        }
        Expr::Neg(inner, _) => rewrite_literal_patterns_expr(inner, owner, counter),
        Expr::Let { decls, body, .. } => {
            rewrite_literal_patterns_decls(decls, owner, counter);
            rewrite_literal_patterns_expr(body, owner, counter);
        }
        Expr::Ctor { fields, .. } => {
            for (_, f) in fields.iter_mut() {
                rewrite_literal_patterns_expr(f, owner, counter);
            }
        }
        Expr::ActorParam {
            default: Some(d), ..
        } => rewrite_literal_patterns_expr(d, owner, counter),
        Expr::FieldProject { record, .. } => rewrite_literal_patterns_expr(record, owner, counter),
        Expr::FieldUpdate { record, value, .. } => {
            rewrite_literal_patterns_expr(record, owner, counter);
            rewrite_literal_patterns_expr(value, owner, counter);
        }
        Expr::Lambda { body, .. } => rewrite_literal_patterns_expr(body, owner, counter),
        Expr::Annot { expr, .. } => rewrite_literal_patterns_expr(expr, owner, counter),
        Expr::Match {
            scrutinee,
            arms,
            span,
        } => {
            rewrite_literal_patterns_expr(scrutinee, owner, counter);
            let span = *span;
            for arm in arms.iter_mut() {
                let (new_pat, conds) = rewrite_literal_pattern(&arm.pattern, owner, span, counter);
                arm.pattern = new_pat;
                let lit_guard = if conds.is_empty() {
                    None
                } else {
                    Some(conj_conds(conds, owner, span))
                };
                for (gs, body) in arm.guards.iter_mut() {
                    let mut new_gs: Vec<crate::ast::Guard> = Vec::with_capacity(gs.len() + 1);
                    if let Some(lg) = &lit_guard {
                        new_gs.push(crate::ast::Guard::Bool(lg.clone()));
                    }
                    for g in gs.drain(..) {
                        match g {
                            crate::ast::Guard::Bool(mut e) => {
                                rewrite_literal_patterns_expr(&mut e, owner, counter);
                                new_gs.push(crate::ast::Guard::Bool(e));
                            }
                            crate::ast::Guard::Pat(mut p, mut e) => {
                                rewrite_literal_patterns_expr(&mut e, owner, counter);
                                let (np, conds) = rewrite_literal_pattern(&p, owner, span, counter);
                                p = np;
                                new_gs.push(crate::ast::Guard::Pat(p, e));
                                if !conds.is_empty() {
                                    let cond = Expr::apply_chain("&&", conds, owner, span);
                                    new_gs.push(crate::ast::Guard::Bool(cond));
                                }
                            }
                            crate::ast::Guard::Let(mut ds) => {
                                rewrite_literal_patterns_decls(&mut ds, owner, counter);
                                new_gs.push(crate::ast::Guard::Let(ds));
                            }
                        }
                    }
                    *gs = new_gs;
                    rewrite_literal_patterns_expr(body, owner, counter);
                }
            }
        }
        _ => {}
    }
}

fn conj_conds(mut conds: Vec<Expr>, owner: crate::types::ty::ModuleId, span: Span) -> Expr {
    let mut acc = conds.remove(0);
    for c in conds {
        acc = Expr::apply_chain("&&", vec![acc, c], owner, span);
    }
    acc
}

/// Rewrite one pattern: literal subpatterns become fresh variables plus
/// `fresh == literal` conditions (in left-to-right order).
fn rewrite_literal_pattern(
    p: &Pattern,
    owner: crate::types::ty::ModuleId,
    span: Span,
    counter: &mut usize,
) -> (Pattern, Vec<Expr>) {
    match p {
        Pattern::NumericLit(nl) => {
            let fresh = fresh_lit_name(counter);
            let lit = Expr::NumericLit(nl.clone(), span);
            let cond = Expr::apply_chain(
                "==",
                vec![Expr::Ref(fresh.clone(), owner, span), lit],
                owner,
                span,
            );
            (Pattern::Var(fresh), vec![cond])
        }
        Pattern::CharLit(c) => {
            let fresh = fresh_lit_name(counter);
            let lit = Expr::Ch(*c, span);
            let cond = Expr::apply_chain(
                "==",
                vec![Expr::Ref(fresh.clone(), owner, span), lit],
                owner,
                span,
            );
            (Pattern::Var(fresh), vec![cond])
        }
        Pattern::StrLit(text) => {
            let fresh = fresh_lit_name(counter);
            let lit = string_literal_expr(text, owner, span);
            let cond = Expr::apply_chain(
                "==",
                vec![Expr::Ref(fresh.clone(), owner, span), lit],
                owner,
                span,
            );
            (Pattern::Var(fresh), vec![cond])
        }
        Pattern::Ctor(name, o, args) => {
            let mut conds = Vec::new();
            let new_args = args
                .iter()
                .map(|a| {
                    let (na, cs) = rewrite_literal_pattern(a, owner, span, counter);
                    conds.extend(cs);
                    na
                })
                .collect();
            (Pattern::Ctor(name.clone(), *o, new_args), conds)
        }
        Pattern::Record(ctor, o, fields) => {
            let mut conds = Vec::new();
            let new_fields = fields
                .iter()
                .map(|(fname, a)| {
                    let (na, cs) = rewrite_literal_pattern(a, owner, span, counter);
                    conds.extend(cs);
                    (fname.clone(), na)
                })
                .collect();
            (Pattern::Record(ctor.clone(), *o, new_fields), conds)
        }
        Pattern::As(name, inner) => {
            let (ni, cs) = rewrite_literal_pattern(inner, owner, span, counter);
            (Pattern::As(name.clone(), Box::new(ni)), cs)
        }
        Pattern::Bang(inner) => {
            let (ni, cs) = rewrite_literal_pattern(inner, owner, span, counter);
            (Pattern::Bang(Box::new(ni)), cs)
        }
        // `~apat` matches without testing, so its literal subpatterns are NOT
        // turned into guards (they only matter lazily, when a bound variable is
        // demanded — `lower_irrefutable_bind` performs that deferred match).
        Pattern::Irrefutable(inner) => (Pattern::Irrefutable(inner.clone()), Vec::new()),
        Pattern::UnboxedTuple1(a) => {
            let (na, cs) = rewrite_literal_pattern(a, owner, span, counter);
            (Pattern::UnboxedTuple1(Box::new(na)), cs)
        }
        Pattern::UnboxedTuple2(a, b) => {
            let (na, ca) = rewrite_literal_pattern(a, owner, span, counter);
            let (nb, cb) = rewrite_literal_pattern(b, owner, span, counter);
            let mut cs = ca;
            cs.extend(cb);
            (Pattern::UnboxedTuple2(Box::new(na), Box::new(nb)), cs)
        }
        Pattern::UnboxedTuple3(a, b, c) => {
            let (na, ca) = rewrite_literal_pattern(a, owner, span, counter);
            let (nb, cb) = rewrite_literal_pattern(b, owner, span, counter);
            let (nc, cc) = rewrite_literal_pattern(c, owner, span, counter);
            let mut cs = ca;
            cs.extend(cb);
            cs.extend(cc);
            (
                Pattern::UnboxedTuple3(Box::new(na), Box::new(nb), Box::new(nc)),
                cs,
            )
        }
        other => (other.clone(), Vec::new()),
    }
}

fn fresh_lit_name(counter: &mut usize) -> String {
    let n = *counter;
    *counter += 1;
    format!("$lit{n}")
}

/// The expression form of a string literal (`String = [Char]`): a cons chain
/// of character literals, exactly as the parser builds one.
fn string_literal_expr(s: &str, owner: crate::types::ty::ModuleId, span: Span) -> Expr {
    let mut acc = Expr::Ref(crate::types::ty::LIST_TY.to_string(), owner, span);
    if s.is_empty() {
        return Expr::Annot {
            expr: Box::new(acc),
            ty: crate::ast::TypeExpr::TApp(
                crate::types::ty::LIST_TY.to_string(),
                vec![crate::ast::TypeExpr::TName("Char".to_string())],
            ),
            span,
        };
    }
    for c in s.chars().rev() {
        acc = Expr::apply_chain(":", vec![Expr::Ch(c, span), acc], owner, span);
    }
    acc
}

/// Desugar a definition list: a whole program, a `where` block, or a `let`
/// block.
///
/// Standalone signatures are gathered first and attached to the binding of the
/// same name, so a signature's position never matters to the rest of the
/// pipeline.
fn desugar_decls(
    decls: Vec<Decl>,
    owner: crate::types::ty::ModuleId,
) -> Result<Vec<Decl>, CompileError> {
    let signatures = collect_signatures(&decls);
    let mut out = Vec::with_capacity(decls.len());
    for decl in decls {
        match decl {
            // A standalone signature declares no value of its own.
            Decl::Signature { .. } => {}
            Decl::Equations {
                module,
                name,
                equations,
                sig,
                span,
            } => {
                let sig = sig.or_else(|| signatures.get(&name).cloned());
                out.push(desugar_equations(&name, &equations, sig, span, module)?);
            }
            Decl::Eval {
                module,
                name,
                body,
                where_decls,
                sig,
                bang,
                span,
                wrote_params,
            } => {
                let sig = sig.or_else(|| signatures.get(&name).cloned());
                // A CLASS-CONSTRAINED definition keeps its `where` block on the
                // node: its body is deferred to per-call-site specialization in
                // lowering, which reads the block from the registration
                // (the DECLARATION carries it). Every other definition gets the
                // block as an `Expr::Let` inside its body, so it resolves in the
                // enclosing λ-environment (Haskell 2010 §4.4.3.3).
                let constrained = sig.as_ref().is_some_and(|s| s.is_constrained());
                let body = desugar_expr(body, owner)?;
                let (body, where_decls) = if constrained {
                    (body, desugar_decls(where_decls, owner)?)
                } else {
                    (attach_where(body, &where_decls, owner)?, Vec::new())
                };
                out.push(Decl::Eval {
                    module,
                    name,
                    body,
                    where_decls,
                    sig,
                    bang,
                    wrote_params,
                    span,
                });
            }
            Decl::PatternBinding {
                module,
                bindings,
                span,
            } => {
                out.extend(desugar_pattern_binding(module, &bindings, span, owner)?);
            }
            other => out.push(desugar_decl(other, owner)?),
        }
    }
    Ok(out)
}

/// `pat = rhs` as ORDINARY bindings (Haskell 2010 §4.4.3).
///
/// The Report gives the translation once, for every pattern:
///
/// ```text
/// pat = rhs   ⇒   fresh = rhs;  v = case fresh of { pat -> v }   (each v in pat)
/// ```
///
/// `rhs` is evaluated ONCE into a fresh name, and each variable the pattern
/// binds is projected out of it. That is the GENERAL form of which `x = e`
/// (a variable pattern: the projection is the identity) and `f p = e` (a
/// function: the pattern is an argument) are the two familiar shapes — so there
/// is one rule here, not a special case for tuples.
///
/// The projection is a `Match` over the fresh name rather than `fst`/`snd`
/// because a pattern may be ANY constructor (`Just x`, `[a, b]`, a record), and
/// `fst`/`snd` only ever describe a pair.
fn desugar_pattern_binding(
    module: crate::types::ty::ModuleId,
    bindings: &[(Pattern, Expr)],
    span: Span,
    owner: crate::types::ty::ModuleId,
) -> Result<Vec<Decl>, CompileError> {
    let mut out: Vec<Decl> = Vec::with_capacity(bindings.len() * 2);
    for (i, (pat, rhs)) in bindings.iter().enumerate() {
        // The fresh name the pattern is matched against. It is spelled with a
        // character no source identifier can contain, so it cannot capture or
        // be captured.
        let fresh = format!("$pat{i}");
        let rhs = desugar_expr(rhs.clone(), owner)?;
        out.push(Decl::Eval {
            module,
            name: fresh.clone(),
            body: rhs,
            where_decls: Vec::new(),
            sig: None,
            bang: false,
            wrote_params: false,
            span,
        });
        // A VARIABLE pattern needs no projection: the fresh name IS the
        // binding, so it is renamed instead of matched.
        if let Pattern::Var(v) = pat {
            let mut renamed = out.pop().expect("the fresh binding was just pushed");
            if let Decl::Eval { name, .. } = &mut renamed {
                *name = v.clone();
            }
            out.push(renamed);
            continue;
        }
        let vars = bound_pattern_vars(pat);
        // A pattern that binds NO variable (`Q = 1.0` with a bare constructor)
        // still produces a binding: the projection below is what makes inference
        // CHECK the pattern, and dropping it silently made `Q = 1.0` compile with
        // `Q` absent where GHC 9.10.3 reports `Illegal term-level use of the type
        // constructor 'Q'`.
        //
        // One declaration carries the match even when it binds nothing, so the
        // pattern reaches the checker under the fresh name:
        //     $pat0 = rhs;   Q = case $pat0 of { Q -> Q }   -- `Q` is checked here
        // A legal NULLARY data constructor (`data B = T | F; T = 1.0`) passes
        // that check on GHC 9.10.3, so the decision belongs to the registry, not
        // to this stage.
        if vars.is_empty() {
            // The pattern binds nothing: REPLACE the fresh binding with the
            // checked match, so inference judges whether the constructor exists
            // in the VALUE space (a type constructor does not; a nullary data
            // constructor does).
            out.pop();
            let body = crate::ast::Expr::Match {
                scrutinee: Box::new(crate::ast::Expr::Ref(fresh.clone(), module, span)),
                arms: vec![crate::ast::MatchArm {
                    pattern: pat.clone(),
                    guards: vec![(
                        Vec::new(),
                        crate::ast::Expr::Ref(fresh.clone(), module, span),
                    )],
                    span,
                }],
                span,
            };
            out.push(Decl::Eval {
                module,
                name: fresh.clone(),
                body,
                where_decls: Vec::new(),
                sig: None,
                bang: false,
                wrote_params: false,
                span,
            });
            continue;
        }
        for v in vars {
            let arm = crate::ast::MatchArm {
                pattern: pat.clone(),
                guards: vec![(Vec::new(), crate::ast::Expr::Ref(v.clone(), module, span))],
                span,
            };
            let body = crate::ast::Expr::Match {
                scrutinee: Box::new(crate::ast::Expr::Ref(fresh.clone(), module, span)),
                arms: vec![arm],
                span,
            };
            out.push(Decl::Eval {
                module,
                name: v,
                body,
                where_decls: Vec::new(),
                sig: None,
                bang: false,
                wrote_params: false,
                span,
            });
        }
    }
    Ok(out)
}

/// Every variable a pattern binds, in source order.
fn bound_pattern_vars(p: &Pattern) -> Vec<String> {
    let mut out = Vec::new();
    collect_bound_vars(p, &mut out);
    out
}

fn collect_bound_vars(p: &Pattern, out: &mut Vec<String>) {
    match p {
        Pattern::Var(n) => out.push(n.clone()),
        Pattern::Wild | Pattern::NumericLit(_) | Pattern::CharLit(_) | Pattern::StrLit(_) => {}
        Pattern::Ctor(_, _, ps) => {
            for p in ps {
                collect_bound_vars(p, out);
            }
        }
        Pattern::Record(_, _, fields) => {
            for (_, p) in fields {
                collect_bound_vars(p, out);
            }
        }
        Pattern::As(name, inner) => {
            out.push(name.clone());
            collect_bound_vars(inner, out);
        }
        Pattern::Irrefutable(inner) => collect_bound_vars(inner, out),
        Pattern::Bang(inner) => collect_bound_vars(inner, out),
        Pattern::UnboxedTuple1(a) => collect_bound_vars(a, out),
        Pattern::UnboxedTuple2(a, b) => {
            collect_bound_vars(a, out);
            collect_bound_vars(b, out);
        }
        Pattern::UnboxedTuple3(a, b, c) => {
            collect_bound_vars(a, out);
            collect_bound_vars(b, out);
            collect_bound_vars(c, out);
        }
        _ => {}
    }
}

/// `name → signature` for the standalone `::` declarations in `decls`.
fn collect_signatures(decls: &[Decl]) -> HashMap<String, TypeExpr> {
    decls
        .iter()
        .filter_map(|d| match d {
            Decl::Signature { name, sig, .. } => Some((name.clone(), sig.clone())),
            _ => None,
        })
        .collect()
}

/// Desugar the bodies of a declaration that carries expressions
/// (`typeclass` defaults, `instance` method bodies). Every other declaration
/// passes through untouched.
fn desugar_decl(decl: Decl, owner: crate::types::ty::ModuleId) -> Result<Decl, CompileError> {
    Ok(match decl {
        Decl::Class {
            module,
            name,
            var,
            supers,
            methods,
            defaults,
            span,
        } => {
            let mut out = Vec::with_capacity(defaults.len());
            for (mname, body) in defaults {
                out.push((mname, desugar_expr(body, owner)?));
            }
            Decl::Class {
                module,
                name,
                var,
                supers,
                methods,
                defaults: out,
                span,
            }
        }
        Decl::Instance {
            module,
            class,
            head,
            ty,
            constraints,
            head_args,
            method_equations,
            span,
            ..
        } => {
            // EACH METHOD'S EQUATIONS ARE DESUGARED BY THE SAME FUNCTION A
            // TOP-LEVEL DEFINITION USES. Haskell 2010 §4.4.3's Translation is
            // the same for both — several clauses of one function become ONE
            // `case` over the argument tuple — so `instance Show Bool where
            // { show True = "True"; show False = "False" }` becomes the table it
            // spells out, with no second implementation for instance bodies.
            //
            // The method has no `sig` of its own (an `idecl` may not carry one —
            // §4.3.2), so `desugar_equations` is given `None` and the type comes
            // from the class declaration, which is where it is written.
            let mut desugared: Vec<(String, Expr)> = Vec::with_capacity(method_equations.len());
            for (mname, equations) in &method_equations {
                let decl = desugar_equations(mname, equations, None, span, module)?;
                let body = match decl {
                    Decl::Eval { body, .. } => body,
                    other => other.body().clone(),
                };
                desugared.push((mname.clone(), body));
            }
            Decl::Instance {
                module,
                class,
                head,
                ty,
                constraints,
                head_args,
                // The REGISTERED form: one body per method, carrying its
                // parameters as the leading λ-nest (Haskell 2010 §4.4.3.1), which
                // is the shape the instance table has always held.
                method_equations: Vec::new(),
                method_bodies: desugared,
                span,
            }
        }
        other => other,
    })
}

/// Rewrite one equation group into a single `Decl::Eval`.
///
/// Three shapes, in order:
///
/// 1. **Unconditional and variable-only** (`f x y = e` with no guard): plain
///    application, so the arguments stay λ-bound and `where` (if any) wraps the
///    body.
/// 2. **Guarded** (`f x | g1 = e1 | g2 = e2`): one [`Expr::Match`] arm whose
///    `guards` are the equation's alternatives. A guard can fail, so the match
///    is what expresses it — with no argument patterns it is a match over the
///    unit value, the same shape `case () of { _ | g -> e }` has.
/// 3. **Argument patterns** (`f 0.0 = …; f x = …`): per Haskell 2010 §4.4.3.1
///    the equations are tried in order, matching each argument position in turn,
///    so the group becomes a chain of [`Expr::Match`] nodes — one per matched
///    position — whose final leaf carries the equation's guards.
///
/// Every equation's `where` block wraps ITS OWN alternatives, so a `where`
/// written in one equation is invisible in the next (Haskell 2010 §4.4.3.3).
fn desugar_equations(
    name: &str,
    equations: &[Equation],
    sig: Option<TypeExpr>,
    span: Span,
    module: crate::types::ty::ModuleId,
) -> Result<Decl, CompileError> {
    // Equations of one group must agree on arity (Haskell 2010 §4.4.3.1).
    let arity = equations.first().map(|e| e.patterns.len()).unwrap_or(0);
    if let Some(bad) = equations.iter().find(|e| e.patterns.len() != arity) {
        return Err(CompileError::Parse {
            msg: format!(
                "equations of `{name}` must all have {arity} argument pattern(s), this one has {}",
                bad.patterns.len()
            ),
            span: bad.span,
        });
    }

    // Haskell 2010 §3.17: a pattern is LINEAR — no variable may be bound twice
    // in the same pattern. A function's argument patterns are ONE tuple pattern
    // in the Report's translation (§4.4.3.1), so `f x x = …` is as non-linear as
    // `f (x, x) = …` even when every individual argument is a variable.
    for eq in equations {
        check_equation_linearity(&eq.patterns, eq.span)?;
    }

    // A single equation whose arguments are all variable patterns binds them
    // directly: nothing is tested, so a `case` over the tuple would be a match
    // on irrefutable patterns that only re-binds the same names. Keeping the
    // user's names as the λ parameters is the same translation with the
    // guaranteed-matching case elided (Haskell 2010 §4.4.3.1), and it lets the
    // parameter types carry straight into the body.
    if let [only] = equations {
        if all_variable_patterns(&only.patterns) {
            let params = variable_params(&only.patterns, span)?;
            let body = equation_leaf(only, &params, module)?;
            return Ok(curried_eval_def(name, params, body, sig, span, module));
        }
    }

    // Haskell 2010 §4.4.3.1's Translation: the group becomes ONE `case` over
    // the argument tuple, with one arm per equation in SOURCE ORDER. A
    // variable pattern in an arm matches whatever is in its position, so the
    // arm order is what makes `f x = 1; f 0 = 2` answer 1 for every input —
    // reordering the arms (as the old pattern-position chain did) changed the
    // meaning.
    //
    // The formal parameters are fresh `$`-prefixed names (no source identifier
    // can spell them); each arm's own pattern binds the names the user wrote.
    let params: Vec<Param> = (0..arity)
        .map(|i| Param {
            name: format!("$arg{i}"),
            span,
            bang: false,
        })
        .collect();
    let scrutinee = match params.len() {
        0 => Expr::Void(span),
        1 => Expr::Ref(params[0].name.clone(), module, span),
        k => Expr::Ctor {
            ctor: crate::types::ty::tuple_ctor_name(k),
            fields: params
                .iter()
                .map(|p| (None, Expr::Ref(p.name.clone(), module, span)))
                .collect(),
            owner: module,
            span,
        },
    };
    let mut arms: Vec<MatchArm> = Vec::with_capacity(equations.len());
    for eq in equations {
        let pattern = match eq.patterns.len() {
            0 => Pattern::Wild,
            1 => eq.patterns[0].clone(),
            k => Pattern::Ctor(crate::types::ty::tuple_ctor_name(k), 0, eq.patterns.clone()),
        };
        let mut guards: Vec<(Vec<crate::ast::Guard>, Expr)> = Vec::with_capacity(eq.guards.len());
        for (gs, body) in &eq.guards {
            let new_gs = desugar_guard_sequence(gs, eq, module)?;
            let body = wrap_equation_where(eq, desugar_expr(body.clone(), module)?, module)?;
            guards.push((new_gs, body));
        }
        arms.push(MatchArm {
            pattern,
            guards,
            span: eq.span,
        });
    }
    let body = Expr::Match {
        scrutinee: Box::new(scrutinee),
        arms,
        span,
    };
    Ok(curried_eval_def(name, params, body, sig, span, module))
}

/// The match chain for a group of equations, following Haskell 2010 §4.4.3.1.
///
/// At argument position `idx` the group branches on the DISTINCT patterns
/// written there, in first-appearance order. Each branch keeps every equation
/// that can still apply once the branch's pattern is chosen:
///
/// * the equations whose own pattern at `idx` IS that pattern, plus
/// * every equation whose pattern at `idx` is a VARIABLE — a variable accepts
///   any value, so those equations remain candidates too.
///
/// Both groups stay in source order. A variable arm is a wildcard (the value is
/// already in this position's parameter), so several equations starting with a
/// variable collapse into ONE arm whose body is the chain of all of them. That
/// is what makes `f 0.0 y = …; f x 0.0 = …; f x y = …` work: the second and
/// third equations share a variable first argument and must BOTH survive it.
///
/// Each nested match is total whenever its group is, so the ordinary totality
/// rule reports a genuinely partial GROUP (an equation set missing a
/// constructor or a Bool literal) and nothing else.
fn equation_chain(
    equations: &[Equation],
    params: &[Param],
    idx: usize,
    owner: crate::types::ty::ModuleId,
) -> Result<Expr, CompileError> {
    if idx == params.len() {
        // Every argument of this equation matched: its guard alternatives.
        return equation_leaf(&equations[0], params, owner);
    }
    let span = equations[0].span;
    let scrutinee = Expr::Ref(params[idx].name.clone(), owner, span);
    // The equations a branch still admits, in source order: those matching its
    // pattern at this position, and every variable-pattern equation.
    let branch_of = |pattern: &Pattern, with_variables: bool| -> Vec<Equation> {
        equations
            .iter()
            .filter(|e| {
                let p = &e.patterns[idx];
                (with_variables && is_variable_pattern(p)) || p == pattern
            })
            .cloned()
            .collect()
    };
    // The distinct non-variable patterns, in first-appearance order, then the
    // single variable arm (if any equation has one here).
    let mut arms: Vec<MatchArm> = Vec::new();
    let mut seen: Vec<&Pattern> = Vec::new();
    let mut has_variable = false;
    for e in equations {
        let pattern = &e.patterns[idx];
        if is_variable_pattern(pattern) {
            has_variable = true;
            continue;
        }
        if seen.contains(&pattern) {
            continue;
        }
        seen.push(pattern);
        let body = equation_chain(&branch_of(pattern, true), params, idx + 1, owner)?;
        arms.push(MatchArm {
            pattern: pattern.clone(),
            guards: vec![(Vec::new(), body)],
            span: e.span,
        });
    }
    if has_variable {
        if arms.is_empty() {
            // EVERY equation still in play has a VARIABLE pattern here, so
            // there is nothing to test and nothing to distinguish. A
            // `case v of { _ -> e }` would be semantically identical to `e`
            // but would FORCE the argument to WHNF, which Haskell 2010 does
            // not do — and that is exactly what makes `False && loop 1.0`
            // short-circuit (`(&&) False _ = False` never looks at its second
            // argument). Skip the match and continue at the next position.
            let body = equation_chain(&branch_of(&Pattern::Wild, true), params, idx + 1, owner)?;
            return Ok(body);
        }
        // Every equation whose pattern here is a variable survives the test
        // unchanged, so they all continue in ONE wildcard arm — in source order,
        // which keeps a more specific second position ahead of a general one.
        let body = equation_chain(&branch_of(&Pattern::Wild, true), params, idx + 1, owner)?;
        arms.push(MatchArm {
            pattern: Pattern::Wild,
            guards: vec![(Vec::new(), body)],
            span,
        });
    }
    Ok(Expr::Match {
        scrutinee: Box::new(scrutinee),
        arms,
        span,
    })
}

/// The leaf of an equation chain: the surviving equation's alternatives.
///
/// An unconditional equation is its own body. A guarded one becomes the match
/// shape `case () of { _ | g1 -> e1 | g2 -> e2 }`, so the existing guard and
/// totality rules decide whether it is exhaustive.
fn equation_leaf(
    equation: &Equation,
    params: &[Param],
    owner: crate::types::ty::ModuleId,
) -> Result<Expr, CompileError> {
    let body = if is_unconditional(equation) {
        wrap_equation_where(
            equation,
            desugar_expr(equation.guards[0].1.clone(), owner)?,
            owner,
        )?
    } else {
        let arm = equation_arm(equation, owner)?;
        Expr::Match {
            scrutinee: Box::new(Expr::Void(equation.span)),
            arms: vec![MatchArm {
                pattern: Pattern::Wild,
                ..arm
            }],
            span: equation.span,
        }
    };
    // The equation's OWN variable names are bound to the shared position
    // parameters by a `let` alias. Naming the parameters after one equation
    // would make the others' bodies (and guards) reference names that are not
    // bound; a `let` gives each equation exactly the names it wrote, keeps
    // shadowing correct (an inner binding of the same name still wins), and
    // needs no reference-renaming walk.
    let mut body = body;
    for (i, pattern) in equation.patterns.iter().enumerate().rev() {
        let Some(param) = params.get(i) else {
            continue;
        };
        let (bang, inner) = match pattern {
            Pattern::Bang(inner) => (true, inner.as_ref()),
            other => (false, other),
        };
        let Pattern::Var(name) = inner else {
            continue;
        };
        if *name == param.name {
            continue;
        }
        let span = equation.span;
        body = Expr::Let {
            decls: vec![Decl::Eval {
                // A `let` binding desugaring CREATES belongs to the same module
                // as the text around it; the caller's adoption pass records
                // that, so there is no module id to invent here.
                module: crate::types::ty::ModuleId::default(),
                name: name.clone(),
                body: Expr::Ref(param.name.clone(), owner, span),
                where_decls: Vec::new(),
                sig: None,
                bang,
                wrote_params: false,
                span,
            }],
            body: Box::new(body),
            span,
        };
    }
    Ok(body)
}

/// The alternatives of one equation, each wrapped in that equation's own
/// `where` block.
fn equation_arm(
    equation: &Equation,
    owner: crate::types::ty::ModuleId,
) -> Result<MatchArm, CompileError> {
    let mut guards = Vec::with_capacity(equation.guards.len());
    for (gs, body) in &equation.guards {
        // The `where` clause scopes over the WHOLE equation (Haskell 2010
        // §4.4.3.3), i.e. over every one of its guard alternatives.
        let new_gs = desugar_guard_sequence(gs, equation, owner)?;
        let body = wrap_equation_where(equation, desugar_expr(body.clone(), owner)?, owner)?;
        guards.push((new_gs, body));
    }
    Ok(MatchArm {
        pattern: Pattern::Wild,
        guards,
        span: equation.span,
    })
}

/// Wrap `body` in the equation's `where` bindings, if it has any.
fn wrap_equation_where(
    equation: &Equation,
    body: Expr,
    owner: crate::types::ty::ModuleId,
) -> Result<Expr, CompileError> {
    if equation.where_decls.is_empty() {
        return Ok(body);
    }
    let span = body.span();
    Ok(Expr::Let {
        decls: desugar_decls(equation.where_decls.clone(), owner)?,
        body: Box::new(body),
        span,
    })
}

/// Desugar one alternative's guard sequence, wrapping each expression in the
/// equation's `where` block (which scopes over its guards and bodies).
fn desugar_guard_sequence(
    gs: &[crate::ast::Guard],
    equation: &Equation,
    owner: crate::types::ty::ModuleId,
) -> Result<Vec<crate::ast::Guard>, CompileError> {
    let mut out = Vec::with_capacity(gs.len());
    for g in gs {
        out.push(match g {
            crate::ast::Guard::Bool(e) => crate::ast::Guard::Bool(wrap_equation_where(
                equation,
                desugar_expr(e.clone(), owner)?,
                owner,
            )?),
            crate::ast::Guard::Pat(p, e) => crate::ast::Guard::Pat(
                p.clone(),
                wrap_equation_where(equation, desugar_expr(e.clone(), owner)?, owner)?,
            ),
            crate::ast::Guard::Let(ds) => {
                // The equation's `where` scopes over the guard too: include it
                // in the guard's let block so both groups are in scope.
                let mut all = equation.where_decls.clone();
                all.extend(ds.iter().cloned());
                crate::ast::Guard::Let(desugar_decls(all, owner)?)
            }
        });
    }
    Ok(out)
}

fn desugar_expr_guards(
    gs: Vec<crate::ast::Guard>,
    owner: crate::types::ty::ModuleId,
) -> Result<Vec<crate::ast::Guard>, CompileError> {
    let mut out = Vec::with_capacity(gs.len());
    for g in gs {
        out.push(match g {
            crate::ast::Guard::Bool(e) => crate::ast::Guard::Bool(desugar_expr(e, owner)?),
            crate::ast::Guard::Pat(p, e) => crate::ast::Guard::Pat(p, desugar_expr(e, owner)?),
            crate::ast::Guard::Let(ds) => crate::ast::Guard::Let(desugar_decls(ds, owner)?),
        });
    }
    Ok(out)
}

/// Attach a definition-level `where` block to `body`.
///
/// A `where` clause sees the declaration's own formal parameters (Haskell 2010
/// §4.4.3.3), so the [`Expr::Let`] must sit INSIDE the curried λ-nest the parser
/// builds for a multi-parameter definition. With one parameter the parser keeps
/// the parameter on the definition, and with none there is no λ at all, so the
/// `let` wraps the body directly.
///
/// The parser marks each of its currying λs with the SPAN OF THE PARAMETER it
/// binds (`curry_decls_in`), which distinguishes them from a λ the user wrote in
/// the right-hand side: an explicit `\x -> …` gets the span of the whole
/// lambda. A `where` clause around such a λ therefore does NOT capture `x` —
/// exactly Haskell's scoping.
fn attach_where(
    body: Expr,
    where_decls: &[Decl],
    owner: crate::types::ty::ModuleId,
) -> Result<Expr, CompileError> {
    if where_decls.is_empty() {
        return Ok(body);
    }
    let decls = desugar_decls(where_decls.to_vec(), owner)?;
    // Peel the parser's curried λ-nest. `curry_decls_in` rewrites every
    // multi-parameter definition into a λ-chain and gives each λ the SPAN OF THE
    // PARAMETER it binds; a λ the user wrote in the right-hand side carries the
    // span of the whole lambda instead. That is the only distinction needed:
    // the `let` belongs at the innermost point still inside the definition's own
    // parameters, which Haskell 2010 §4.4.3.3 requires to be visible to the
    // `where` bindings.
    let mut stack: Vec<Param> = Vec::new();
    let mut cur = body;
    while let Expr::Lambda {
        param: lam_param,
        body: inner,
        span,
    } = cur.clone()
    {
        // One parameter per level, so there is nothing to check about arity; the
        // SPAN says whether this level came from the source's own parameter list
        // (a `where` belongs inside it) or from a currying wrap.
        if lam_param.span != span {
            break;
        }
        stack.push(*lam_param);
        cur = *inner;
    }
    let span = cur.span();
    let mut result = Expr::Let {
        decls,
        body: Box::new(cur),
        span,
    };
    for p in stack.into_iter().rev() {
        let span = p.span;
        result = Expr::Lambda {
            param: Box::new(p),
            body: Box::new(result),
            span,
        };
    }
    Ok(result)
}

/// `f = \x -> \y -> body` — the curried core shape every definition has
/// (Haskell 2010 §4.4.3.1: `f x y = e` IS `f = \x -> \y -> e`).
fn curried_eval_def(
    name: &str,
    params: Vec<Param>,
    body: Expr,
    sig: Option<TypeExpr>,
    span: Span,
    module: crate::types::ty::ModuleId,
) -> Decl {
    let wrote_params = !params.is_empty();
    let mut d = eval_def(name, lambda_wrap(&params, body), sig, span, module);
    if let Decl::Eval {
        wrote_params: wp, ..
    } = &mut d
    {
        *wp = wrote_params;
    }
    d
}

fn eval_def(
    name: &str,
    body: Expr,
    sig: Option<TypeExpr>,
    span: Span,
    module: crate::types::ty::ModuleId,
) -> Decl {
    Decl::Eval {
        module,
        name: name.to_string(),
        body,
        where_decls: Vec::new(),
        sig,
        bang: false,
        wrote_params: false,
        span,
    }
}

fn lambda_wrap(params: &[Param], body: Expr) -> Expr {
    Param::lambda_wrap(params, body)
}

fn all_variable_patterns(patterns: &[Pattern]) -> bool {
    patterns.iter().all(is_variable_pattern)
}

/// Whether a pattern is IRREFUTABLE and BINDS NOTHING that the arm needs to
/// test: a wildcard `_`, or a (possibly bang) variable binding.
///
/// Such an alternative matches every value without inspecting it, so the
/// desugar pass can drop its match instead of emitting `case v of { _ -> e }`.
/// Dropping it is not cosmetic: a match forces its scrutinee to WHNF, and
/// Haskell 2010 does not — which is exactly why `False && loop 1.0` is `False`
/// (`(&&) False _ = False` never looks at its second argument).
fn is_variable_pattern(p: &Pattern) -> bool {
    match p {
        Pattern::Wild | Pattern::Var(_) => true,
        Pattern::Bang(inner) => is_variable_pattern(inner),
        // An as-pattern `a@b` binds `a` IN ADDITION to the inner pattern, and
        // an irrefutable pattern `~p` still needs the match machinery to defer
        // its bindings — neither is the "binds nothing but the position" case
        // the fast path handles.
        _ => false,
    }
}

/// The parameter list of a IRREFUTABLE argument list.
///
/// The caller's test is [`is_variable_pattern`], which accepts a WILDCARD as
/// well as a variable — a `_` argument matches every value and binds nothing, so
/// §4.4.3.1 has it bind nothing here either. A wildcard therefore gets a FRESH
/// `$`-prefixed name, which no source identifier can spell: the body never
/// refers to it (that is what `_` means), and a real name would let a later
/// reader think the parameter was reachable.
///
/// MEASURED, and the reason this arm exists: `instance S Int where { f _ = "i" }`
/// reported "an argument pattern must be a variable here", because the fast path
/// accepted `_` and this function then demanded a `Var`.
fn variable_params(patterns: &[Pattern], span: Span) -> Result<Vec<Param>, CompileError> {
    let mut fresh = 0usize;
    patterns
        .iter()
        .map(|p| {
            let (bang, inner) = match p {
                Pattern::Bang(inner) => (true, inner.as_ref()),
                other => (false, other),
            };
            let name = match inner {
                Pattern::Var(name) => name.clone(),
                Pattern::Wild => {
                    // The wildcard binds nothing, so the name is unreachable by
                    // construction — `$` cannot occur in a source identifier.
                    let n = format!("$wild{fresh}");
                    fresh += 1;
                    n
                }
                other => {
                    return Err(CompileError::Parse {
                        msg: format!("an argument pattern must be irrefutable here, got {other:?}"),
                        span,
                    });
                }
            };
            Ok(Param { name, span, bang })
        })
        .collect()
}

/// The formal parameters of a match chain: the user's own name where the
/// argument is a variable, a fresh `$argN` otherwise (so the arm's pattern can
/// bind whatever was written).
fn variable_params_or_fresh(
    patterns: &[Pattern],
    arity: usize,
    span: Span,
) -> Result<Vec<Param>, CompileError> {
    let mut params = Vec::with_capacity(arity);
    for i in 0..arity {
        match patterns.get(i) {
            Some(Pattern::Var(name)) => params.push(Param {
                name: name.clone(),
                span,
                bang: false,
            }),
            Some(Pattern::Bang(inner)) => match inner.as_ref() {
                Pattern::Var(name) => params.push(Param {
                    name: name.clone(),
                    span,
                    bang: true,
                }),
                _ => params.push(Param {
                    name: format!("$arg{i}"),
                    span,
                    bang: false,
                }),
            },
            _ => params.push(Param {
                name: format!("$arg{i}"),
                span,
                bang: false,
            }),
        }
    }
    Ok(params)
}

/// Reject a duplicate variable across one equation's argument patterns
/// (Haskell 2010 §3.17 linearity; the patterns form one tuple pattern in
/// §4.4.3.1's translation).
fn check_equation_linearity(patterns: &[Pattern], span: Span) -> Result<(), CompileError> {
    fn walk(p: &Pattern, seen: &mut Vec<String>, span: Span) -> Result<(), CompileError> {
        match p {
            Pattern::Var(n) => {
                if seen.iter().any(|s| s == n) {
                    return Err(CompileError::Type {
                        msg: format!(
                            "conflicting definitions for `{n}`: the pattern is not linear"
                        ),
                        span,
                    });
                }
                seen.push(n.clone());
                Ok(())
            }
            Pattern::Wild | Pattern::NumericLit(_) | Pattern::CharLit(_) | Pattern::StrLit(_) => {
                Ok(())
            }
            Pattern::Ctor(_, _, args) => {
                for a in args {
                    walk(a, seen, span)?;
                }
                Ok(())
            }
            Pattern::Record(_, _, fields) => {
                for (_, a) in fields {
                    walk(a, seen, span)?;
                }
                Ok(())
            }
            Pattern::As(name, inner) => {
                walk(&Pattern::Var(name.clone()), seen, span)?;
                walk(inner, seen, span)
            }
            Pattern::Irrefutable(inner) | Pattern::Bang(inner) => walk(inner, seen, span),
            Pattern::UnboxedTuple1(a) => walk(a, seen, span),
            Pattern::UnboxedTuple2(a, b) => {
                walk(a, seen, span)?;
                walk(b, seen, span)
            }
            Pattern::UnboxedTuple3(a, b, c) => {
                walk(a, seen, span)?;
                walk(b, seen, span)?;
                walk(c, seen, span)
            }
        }
    }
    let mut seen = Vec::new();
    for p in patterns {
        walk(p, &mut seen, span)?;
    }
    Ok(())
}

/// Whether an equation is written with no guard at all (`f x = e`).
fn is_unconditional(equation: &Equation) -> bool {
    matches!(equation.guards.as_slice(), [(gs, _)] if gs.is_empty())
}

/// Recursively desugar an expression: nested `let` blocks carry their own
/// equation surfaces.
fn desugar_expr(e: Expr, owner: crate::types::ty::ModuleId) -> Result<Expr, CompileError> {
    Ok(match e {
        // `do` is eliminated HERE and only here: the block becomes the `bind`
        // chain the rest of the pipeline understands. This is the pass that owns
        // the sugar, so it is also the pass where the chain may be built
        // ITERATIVELY — a block's length must not become tree depth (OD-73).
        //
        // The statements are desugared one at a time (each recursing only into
        // its OWN expression, never into the continuation) and the chain is
        // assembled in a loop.
        Expr::Do {
            stmts,
            result,
            span,
        } => {
            let mut tail = desugar_expr(*result, owner)?;
            // Rebuild right-to-left: the LAST statement's continuation is the
            // block's result, so iterating in reverse assembles the chain without
            // recursion.
            for stmt in stmts.into_iter().rev() {
                // The OPERATOR is decided by the statement's FORM, exactly as
                // Haskell 2010 §3.14 specifies and GHC 9.10.3 measures:
                //
                //   do { e;      stmts }  ≡  e >>      do { stmts }
                //   do { p <- e; stmts }  ≡  e >>= \p -> do { stmts }
                //
                // A statement WITHOUT `<-` is `(>>)`, never `(>>=) \_ -> …`:
                // measured, `do { a; b }` is `>> a b`. The old shared `>>=`
                // path invented a lambda the Report does not have and left
                // `(>>)` — a real method with a `(*>)` default — unused by
                // every `do` block in the language.
                let action = match stmt {
                    DoStmt::Bind(pattern, e) => {
                        // Haskell 2010 §3.14:
                        //
                        //   do { p <- e; stmts } ≡ let ok p = do { stmts }
                        //                             ok _ = fail "…"
                        //                         in e >>= ok
                        //
                        // A VARIABLE pattern is the common case (`ok x` matches
                        // every value): `e >>= \x -> do { stmts }`. Any other
                        // pattern tests the bound value and calls `fail` on a
                        // mismatch. The Report's `ok` helper is inlined as
                        // `\$x -> case $x of { p -> do { stmts }; _ -> fail "…" }`,
                        // which has the same meaning and lets the `>>=` context
                        // fix the monad before the `fail` call is typed.
                        let action = desugar_expr(*e, owner)?;
                        match pattern {
                            Pattern::Var(name) => {
                                let lam = Expr::Lambda {
                                    param: Box::new(Param {
                                        name,
                                        span,
                                        bang: false,
                                    }),
                                    body: Box::new(tail),
                                    span,
                                };
                                tail = Expr::apply_chain(">>=", vec![action, lam], owner, span);
                                continue;
                            }
                            other => {
                                let msg =
                                    string_literal_expr("do: pattern match failure", owner, span);
                                let fail_call = Expr::apply_chain("fail", vec![msg], owner, span);
                                let scrut = format!("$x{}", span.start);
                                let lam = Expr::Lambda {
                                    param: Box::new(Param {
                                        name: scrut.clone(),
                                        span,
                                        bang: false,
                                    }),
                                    body: Box::new(Expr::Match {
                                        scrutinee: Box::new(Expr::Ref(scrut, owner, span)),
                                        arms: vec![
                                            crate::ast::MatchArm {
                                                pattern: other,
                                                guards: vec![(Vec::new(), tail)],
                                                span,
                                            },
                                            crate::ast::MatchArm {
                                                pattern: Pattern::Wild,
                                                guards: vec![(Vec::new(), fail_call)],
                                                span,
                                            },
                                        ],
                                        span,
                                    }),
                                    span,
                                };
                                tail = Expr::apply_chain(">>=", vec![action, lam], owner, span);
                                continue;
                            }
                        }
                    }
                    DoStmt::Stmt(e) => {
                        // `e >> rest`: the action takes no continuation, so the
                        // application is the two-argument `(>>)` — still
                        // CURRIED, matching how the parser emits every other
                        // application.
                        let action = desugar_expr(*e, owner)?;
                        tail = Expr::apply_chain(">>", vec![action, tail], owner, span);
                        continue;
                    }
                    DoStmt::Let(decls) => {
                        // `let decls` scopes over the REST of the block: the
                        // block's tail is the `in` body. The declarations take
                        // the SAME path a `where` block does, so every binding
                        // form the language has works here too — including a
                        // pattern binding (`let (q, r) = e`).
                        tail = Expr::Let {
                            decls: desugar_decls(decls, owner)?,
                            body: Box::new(tail),
                            span,
                        };
                        continue;
                    }
                };
            }
            tail
        }
        Expr::Let { decls, body, span } => Expr::Let {
            decls: desugar_decls(decls, owner)?,
            body: Box::new(desugar_expr(*body, owner)?),
            span,
        },
        Expr::Apply { callee, arg, span } => Expr::Apply {
            callee: Box::new(desugar_expr(*callee, owner)?),
            arg: Box::new(desugar_expr(*arg, owner)?),
            span,
        },
        Expr::Neg(inner, span) => Expr::Neg(Box::new(desugar_expr(*inner, owner)?), span),
        Expr::Ctor {
            ctor,
            owner: ctor_owner,
            fields,
            span,
        } => Expr::Ctor {
            ctor,
            owner: ctor_owner,
            fields: fields
                .into_iter()
                .map(|(n, v)| Ok((n, desugar_expr(v, owner)?)))
                .collect::<Result<Vec<_>, CompileError>>()?,
            span,
        },
        Expr::ActorParam {
            name,
            default,
            span,
        } => Expr::ActorParam {
            name,
            default: match default {
                Some(d) => Some(Box::new(desugar_expr(*d, owner)?)),
                None => None,
            },
            span,
        },
        Expr::FieldProject {
            record,
            field,
            span,
        } => Expr::FieldProject {
            record: Box::new(desugar_expr(*record, owner)?),
            field,
            span,
        },
        Expr::FieldUpdate {
            record,
            field,
            value,
            span,
        } => Expr::FieldUpdate {
            record: Box::new(desugar_expr(*record, owner)?),
            field,
            value: Box::new(desugar_expr(*value, owner)?),
            span,
        },
        Expr::Match {
            scrutinee,
            arms,
            span,
        } => Expr::Match {
            scrutinee: Box::new(desugar_expr(*scrutinee, owner)?),
            arms: arms
                .into_iter()
                .map(|arm| {
                    let mut guards = Vec::with_capacity(arm.guards.len());
                    for (gs, b) in arm.guards {
                        guards.push((desugar_expr_guards(gs, owner)?, desugar_expr(b, owner)?));
                    }
                    Ok(MatchArm {
                        pattern: arm.pattern,
                        guards,
                        span: arm.span,
                    })
                })
                .collect::<Result<Vec<_>, CompileError>>()?,
            span,
        },
        // Haskell 2010 §3.6: `if e1 then e2 else e3` IS
        // `case e1 of { True -> e2 ; False -> e3 }`.
        //
        // The node is therefore eliminated HERE, where the Report's
        // translations live, and nothing downstream sees it — the same rule
        // that turns guards, equation sets and `where` into `Match`. Leaving it
        // as its own node forced lowering to invent a second branching form:
        // measured, `if b then 1.0 else 2.0` lowered to FOUR blocks joined by
        // `BranchCtor`/`Fallthrough`, while the identical `case` lowers to one
        // block. `ValueTerm` has exactly one conditional terminator, and after
        // this it serves that one construct.
        //
        Expr::Lambda { param, body, span } => Expr::Lambda {
            param,
            body: Box::new(desugar_expr(*body, owner)?),
            span,
        },
        Expr::Annot { expr, ty, span } => Expr::Annot {
            expr: Box::new(desugar_expr(*expr, owner)?),
            ty,
            span,
        },
        other @ (Expr::NumericLit(..) | Expr::Void(..) | Expr::Ch(..) | Expr::Ref(..)) => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::tokenize;
    use crate::parser::parse;
    use num_rational::BigRational;

    /// Desugar `src` and return the resulting definitions.
    fn desugared(src: &str) -> Vec<Decl> {
        let mut program = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        desugar_program(&mut program, crate::types::ty::ModuleId::default()).unwrap();
        program.decls
    }

    fn eval_decl_of<'a>(decls: &'a [Decl], name: &str) -> &'a Decl {
        decls
            .iter()
            .find(|d| d.name() == name && matches!(d, Decl::Eval { .. }))
            .unwrap_or_else(|| panic!("no `Decl::Eval` named {name}"))
    }

    #[test]
    fn no_intermediate_forms_survive_the_pass() {
        // The pass is the ONLY consumer of the equation surface, so nothing but
        // core `Decl::Eval` nodes may leave it.
        for src in [
            "f 0.0 = 1.0; f x = x;",
            "f x | x > 0.0 = 1.0 | otherwise = 2.0;",
            "f :: Double -> Double;\nf x = x;",
            "f x = g where { g = x; };",
        ] {
            let decls = desugared(src);
            assert!(
                decls
                    .iter()
                    .all(|d| !matches!(d, Decl::Equations { .. } | Decl::Signature { .. })),
                "`{src}` left an intermediate form behind: {decls:?}"
            );
        }
    }

    #[test]
    fn guards_become_a_match_arm_with_one_alternative_per_guard() {
        let decls = desugared("f x | x > 0.0 = 1.0 | otherwise = 2.0;");
        let decl = eval_decl_of(&decls, "f");
        // `f x = …` IS `f = \x -> …` (Haskell 2010 §4.4.3.1), so the parameter
        // is the body's leading λ and the guarded match sits under it.
        assert_eq!(decl.arity(), 1);
        let Expr::Lambda { body, .. } = decl.body() else {
            panic!("expected `f = \\x -> …`, got {:?}", decl.body());
        };
        let Expr::Match { arms, .. } = body.as_ref() else {
            panic!("expected a match, got {body:?}");
        };
        assert_eq!(arms.len(), 1);
        assert_eq!(arms[0].guards.len(), 2);
        // The final alternative is the `otherwise` guard, which is the Prelude
        // constant — an ordinary `Ref`, not a keyword.
        assert!(matches!(
            arms[0].guards[1].0.first(),
            Some(crate::ast::Guard::Bool(Expr::Ref(n, _, _))) if n == "otherwise"
        ));
    }

    #[test]
    fn argument_patterns_become_a_match_chain_over_the_parameters() {
        let decls = desugared("f 0.0 = 1.0; f x = x;");
        let decl = eval_decl_of(&decls, "f");
        let Expr::Lambda { body, .. } = decl.body() else {
            panic!("expected `f = \\x -> …`, got {:?}", decl.body());
        };
        let Expr::Match { arms, .. } = body.as_ref() else {
            panic!("expected a match, got {body:?}");
        };
        // One arm for the literal equation and one for the variable equation, in
        // source order (Haskell 2010 §4.4.3.1: one `case` over the argument
        // tuple, one arm per equation, each arm's own pattern binding the names
        // the equation wrote).
        assert_eq!(arms.len(), 2);
        // A literal pattern is rewritten to `fresh` + `fresh == 0.0`
        // (Haskell 2010 §3.17.2), so the arm's pattern is the fresh variable
        // and its first guard is the equality test.
        assert!(
            matches!(&arms[0].pattern, Pattern::Var(n) if n.starts_with("$lit")),
            "literal arm must bind a fresh variable, got {:?}",
            arms[0].pattern
        );
        assert!(
            matches!(
                arms[0].guards[0].0.first(),
                Some(crate::ast::Guard::Bool(Expr::Apply { .. }))
            ),
            "literal arm must guard on `==`, got {:?}",
            arms[0].guards[0].0
        );
        assert!(matches!(&arms[1].pattern, Pattern::Var(n) if n == "x"));
        assert!(
            matches!(&arms[1].guards[0].1, Expr::Ref(n, _, _) if n == "x"),
            "the catch-all body must read the equation's own `x`: {:?}",
            arms[1].guards[0].1
        );
    }

    #[test]
    fn where_becomes_a_let_inside_the_curried_parameter_nest() {
        let decls = desugared("f x y = g where { g = x + y; };");
        let decl = eval_decl_of(&decls, "f");
        assert!(decl.where_decls().is_empty(), "where must be consumed");
        // Two parameters curry into a λ-nest; the `let` sits at its centre so
        // both are in scope.
        let Expr::Lambda { body, .. } = decl.body() else {
            panic!("expected a curried lambda, got {:?}", decl.body());
        };
        let Expr::Lambda { body, .. } = body.as_ref() else {
            panic!("expected a second lambda, got {body:?}");
        };
        assert!(
            matches!(body.as_ref(), Expr::Let { .. }),
            "expected the `let` at the centre of the nest, got {body:?}"
        );
    }

    #[test]
    fn standalone_signature_attaches_to_the_binding() {
        let decls = desugared("f :: Double -> Double;\nf x = x;");
        assert_eq!(decls.len(), 1, "the signature is consumed: {decls:?}");
        assert!(
            eval_decl_of(&decls, "f").sig().is_some(),
            "the binding must carry the signature"
        );
    }

    #[test]
    fn mismatched_equation_arities_are_rejected() {
        let err = desugar_program(
            &mut parse(
                &tokenize("f 0.0 = 1.0; f x y = x;").unwrap(),
                "f 0.0 = 1.0; f x y = x;".as_bytes(),
            )
            .unwrap(),
            crate::types::ty::ModuleId::default(),
        )
        .expect_err("equations must agree on arity");
        assert!(
            err.to_string().contains("argument pattern"),
            "expected an arity diagnostic, got {err}"
        );
    }
}
