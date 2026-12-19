//! Value unification with occurs check.

use std::collections::{HashMap, HashSet};

use super::ty::{Subst, TypeVarId, ValueTy};
use crate::error::{CompileError, Span};

/// Rename the bound ids of a polytype body (and of any nested forall that
/// shadows them): an id in `ren` is replaced by its counterpart, and a nested
/// forall that rebinds one of those ids stops shadowing it.
fn rename_bound_ids(ty: &ValueTy, ren: &HashMap<TypeVarId, TypeVarId>) -> ValueTy {
    match ty {
        ValueTy::Var(v) => ren
            .get(v)
            .map(|n| ValueTy::Var(*n))
            .unwrap_or_else(|| ty.clone()),
        ValueTy::TyConVar(v) => ren
            .get(v)
            .map(|n| ValueTy::TyConVar(*n))
            .unwrap_or_else(|| ty.clone()),
        ValueTy::TyConApp(f, args) => ValueTy::TyConApp(
            ren.get(f).copied().unwrap_or(*f),
            args.iter().map(|a| rename_bound_ids(a, ren)).collect(),
        ),
        ValueTy::Thunk(a, r) => ValueTy::thunk(rename_bound_ids(a, ren), rename_bound_ids(r, ren)),
        ValueTy::Con(n, owner, args) => ValueTy::Con(
            *n,
            *owner,
            args.iter().map(|a| rename_bound_ids(a, ren)).collect(),
        ),
        ValueTy::Forall(p) => {
            let mut inner = ren.clone();
            let mut vars = Vec::with_capacity(p.vars.len());
            for (i, (id, name)) in p.vars.iter().enumerate() {
                let fresh = 0x9000_0000u32.wrapping_add(i as u32);
                // A nested binder shadows an outer rename of the same id.
                inner.insert(*id, fresh);
                vars.push((*id, name.clone()));
            }
            let constraints = p
                .constraints
                .iter()
                .map(|(c, v)| (c.clone(), inner.get(v).copied().unwrap_or(*v)))
                .collect();
            ValueTy::Forall(Box::new(super::ty::PolyTy {
                vars,
                constraints,
                body: rename_bound_ids(&p.body, &inner),
            }))
        }
        ValueTy::UnboxedTuple1(a) => ValueTy::UnboxedTuple1(Box::new(rename_bound_ids(a, ren))),
        ValueTy::UnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
            Box::new(rename_bound_ids(a, ren)),
            Box::new(rename_bound_ids(b, ren)),
        ),
        ValueTy::UnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(rename_bound_ids(a, ren)),
            Box::new(rename_bound_ids(b, ren)),
            Box::new(rename_bound_ids(c, ren)),
        ),
        _ => ty.clone(),
    }
}

/// Whether the (resolved) value type `ty` transitively contains the variable
/// `v` (a `Var` or `TyConVar` id) — the occurs-check. A variable chain is
/// followed (with a visited set, so a pre-existing cyclic binding cannot loop),
/// and compound types (`Thunk`, `Con`, `Newtype`) are walked
/// structurally. `Int`/`Double`/`String` are leaves.
pub(crate) fn value_contains_var(subst: &Subst, ty: &ValueTy, v: TypeVarId) -> bool {
    let mut seen = HashSet::new();
    value_contains_var_impl(subst, ty, v, false, &mut seen)
}

fn value_contains_var_impl(
    subst: &Subst,
    ty: &ValueTy,
    v: TypeVarId,
    occurs_is_ctor: bool,
    seen: &mut HashSet<TypeVarId>,
) -> bool {
    let resolved = subst.resolve_value(ty);
    match &resolved {
        ValueTy::Var(w) | ValueTy::TyConVar(w) => {
            if *w == v {
                return true;
            }
            // The resolved representative is normally unbound; follow its
            // direct binding anyway (guarded against revisits) so a chain cut
            // short by the resolve depth guard still terminates.
            if !seen.insert(*w) {
                return false;
            }
            match subst.value_map.get(w) {
                Some(inner) => value_contains_var_impl(subst, inner, v, occurs_is_ctor, seen),
                None => false,
            }
        }
        // A function type is one argument and one result: the occurs-check
        // looks in both, because both are part of the type.
        ValueTy::Thunk(arg, ret) => {
            value_contains_var_impl(subst, arg, v, occurs_is_ctor, seen)
                || value_contains_var_impl(subst, ret, v, occurs_is_ctor, seen)
        }
        ValueTy::Con(_, _, args) => args
            .iter()
            .any(|a| value_contains_var_impl(subst, a, v, occurs_is_ctor, seen)),
        // `m b` (a type-constructor variable applied to args): recurse into the
        // arguments, and check the head ONLY when `v` can be that head.
        //
        // The head `f` is a KIND variable (`m :: * -> *`), while a `Var` is a
        // kind-`*` variable; they draw ids from one counter but they are
        // different spaces, so an id that names `m` in one and `a` in the other
        // is two unrelated variables. Comparing them made the occurs-check
        // reject a legal signature: `conv` turned `m a` into `TyConApp(m, [a])`,
        // the SAME `m` id also appeared as the class variable of
        // `return :: a -> m a`, and unifying `m` with `m a` looked
        // self-referential. Measured: `show (return 1.0)` and
        // `Just (return 1.0)` both reported `recursive function type`, while
        // `(return 1.0) :: IO Double` compiled.
        //
        // `occurs_is_ctor` is threaded from the caller, which knows which space
        // its `v` came from; a value variable never matches a constructor head.
        ValueTy::TyConApp(f, args) => {
            if occurs_is_ctor && *f == v {
                return true;
            }
            args.iter()
                .any(|a| value_contains_var_impl(subst, a, v, occurs_is_ctor, seen))
        }
        // The element is part of the buffer type: an occurs-check must look
        // inside it, or `a ~ FixedBuffer a` would be accepted.
        // A polytype's body is part of the type; a variable bound by the
        // forall is NOT free in it, so it cannot be the occurs target.
        ValueTy::Forall(p) => {
            !p.vars.iter().any(|(id, _)| *id == v)
                && value_contains_var_impl(subst, &p.body, v, occurs_is_ctor, seen)
        }
        ValueTy::UnboxedTuple1(a) => value_contains_var_impl(subst, a, v, occurs_is_ctor, seen),
        ValueTy::UnboxedTuple2(a, b) => {
            value_contains_var_impl(subst, a, v, occurs_is_ctor, seen)
                || value_contains_var_impl(subst, b, v, occurs_is_ctor, seen)
        }
        ValueTy::UnboxedTuple3(a, b, c) => {
            value_contains_var_impl(subst, a, v, occurs_is_ctor, seen)
                || value_contains_var_impl(subst, b, v, occurs_is_ctor, seen)
                || value_contains_var_impl(subst, c, v, occurs_is_ctor, seen)
        }
        _ => false,
    }
}

/// Reject binding a flexible variable `v` to a type `ty` that mentions a rigid
/// skolem created in a DEEPER skolem scope than `v` (the skolem-escape rule).
///
/// A flexible meta created before a `forall` is skolemized sits at a shallower
/// level than the skolems; binding it to a type containing one would let the
/// skolem escape the scope it was quantified over (e.g. the result of `runST`
/// becoming `STRef s a`). A meta created inside the scope has the same level,
/// so `f id` and `runST esc` remain legal.
fn check_skolem_escape(
    subst: &Subst,
    v: TypeVarId,
    ty: &ValueTy,
    span: Span,
) -> Result<(), CompileError> {
    let level = subst.level_of(v);
    let mut free = Vec::new();
    collect_skolems(subst, ty, &mut free);
    for (sk, name) in free {
        if subst.level_of(sk) > level {
            let label = subst
                .skolem_name
                .get(&sk)
                .map(|(_, ctx)| ctx.clone())
                .unwrap_or_else(|| "a forall".to_string());
            return Err(CompileError::Type {
                msg: format!(
                    "the rigid type variable `{name}` bound by {label} escapes its scope: \
                     it cannot appear in the type `{}`",
                    // Spell the offending type without the environment: the
                    // message names the rigid variable and where it came from.
                    "a type from an outer scope"
                ),
                span,
            });
        }
    }
    Ok(())
}

/// Collect every free skolem variable in `ty` (bound ids of nested foralls are
/// not free).
fn collect_skolems(subst: &Subst, ty: &ValueTy, out: &mut Vec<(TypeVarId, String)>) {
    match ty {
        ValueTy::Var(v) | ValueTy::TyConVar(v) => {
            if let Some((name, _)) = subst.skolem_name.get(v) {
                if !out.iter().any(|(id, _)| id == v) {
                    out.push((*v, name.clone()));
                }
            }
        }
        ValueTy::TyConApp(f, args) => {
            if let Some((name, _)) = subst.skolem_name.get(f) {
                if !out.iter().any(|(id, _)| id == f) {
                    out.push((*f, name.clone()));
                }
            }
            for a in args {
                collect_skolems(subst, a, out);
            }
        }
        ValueTy::Thunk(a, r) => {
            collect_skolems(subst, a, out);
            collect_skolems(subst, r, out);
        }
        ValueTy::Con(_, _, args) => {
            for a in args {
                collect_skolems(subst, a, out);
            }
        }
        ValueTy::Forall(p) => {
            // Bound ids are not free; outer skolems in the body still are.
            let mut inner = Vec::new();
            collect_skolems(subst, &p.body, &mut inner);
            for (id, name) in inner {
                if !p.vars.iter().any(|(b, _)| *b == id) && !out.iter().any(|(o, _)| *o == id) {
                    out.push((id, name));
                }
            }
        }
        ValueTy::UnboxedTuple1(a) => collect_skolems(subst, a, out),
        ValueTy::UnboxedTuple2(a, b) => {
            collect_skolems(subst, a, out);
            collect_skolems(subst, b, out);
        }
        ValueTy::UnboxedTuple3(a, b, c) => {
            collect_skolems(subst, a, out);
            collect_skolems(subst, b, out);
            collect_skolems(subst, c, out);
        }
        _ => {}
    }
}

/// The error for a unification that would put an unlifted type where a lifted
/// one belongs (or vice versa).
///
/// One wording for both halves of the rule — the variable binding above and a
/// primitive meeting anything else — because GHC reports one condition: a type
/// variable and every type constructor's parameter have kind `*`, and an
/// unlifted type has `TYPE IntRep` / `TYPE DoubleRep` / `UnliftedType`, so the
/// two cannot meet. The wording is the measured one.
fn lifted_unlifted_error(
    env: &crate::types::ty::TypeEnv,
    a: &ValueTy,
    b: &ValueTy,
    span: Span,
) -> CompileError {
    // Name the UNLIFTED side, whichever operand it was: the diagnostic must
    // not depend on the order the two types were handed to unification.
    //
    // The spelling comes from `env` because a `Prim` holds a `Symbol`, and a
    // symbol is only meaningful to the table that issued it.
    let name = match (a, b) {
        (ValueTy::Prim(n), _) | (_, ValueTy::Prim(n)) => format!("`{}`", env.names.name_of(*n)),
        (ValueTy::UnboxedTuple1(_), _) | (_, ValueTy::UnboxedTuple1(_)) => "(# a #)".to_string(),
        (ValueTy::UnboxedTuple2(_, _), _) | (_, ValueTy::UnboxedTuple2(_, _)) => {
            "(# a, b #)".to_string()
        }
        (ValueTy::UnboxedTuple3(_, _, _), _) | (_, ValueTy::UnboxedTuple3(_, _, _)) => {
            "(# a, b, c #)".to_string()
        }
        _ => "an unlifted type".to_string(),
    };
    CompileError::Type {
        msg: format!("cannot unify a lifted type with the unlifted type {name}"),
        span,
    }
}

/// Unify two value types.
///
/// Value-type variables resolve structurally and RECORD their bindings in
/// `subst.value_map`: unifying a `Var` with a concrete type binds it (a lambda
/// parameter used as a higher-order-function callee becomes a `Func`; a record
/// parameter becomes its `Con` type), so lowering sees concrete parameter
/// types. A `Var` unified with another `Var` chains the bindings (union-find by
/// variable id keeps the chains acyclic). Binding a `Var` to a COMPOUND type
/// that (transitively) contains it is an **occurs-check** violation — it would
/// construct an infinite type (`f f` makes `f = Func([f], [r])`) — and is
/// rejected with a clean compile error instead of a cyclic binding.
pub fn unify_value(
    env: &crate::types::ty::TypeEnv,
    a: &ValueTy,
    b: &ValueTy,
    subst: &mut Subst,
    span: Span,
) -> Result<(), CompileError> {
    let a = subst.resolve_value(a);
    let b = subst.resolve_value(b);
    // BOTTOM UNIFIES WITH EVERYTHING, AND BINDS NOTHING.
    //
    // An expression that never returns (`error`, a divergence, an unlisted
    // array hole) has type `forall a. a`: it may stand where ANY type is
    // wanted. So `Bottom ~ t` is always satisfiable. It deliberately does NOT
    // write `t` into the substitution — Bottom carries no structure to give,
    // and demanding it would be inventing an answer. This is why Bottom is a
    // variant rather than `Var`: a Var here would bind, and the binding would
    // be a claim the program never made.
    if matches!(a, ValueTy::Bottom) || matches!(b, ValueTy::Bottom) {
        return Ok(());
    }
    // RIGID VARIABLES (signature variables and checked-forall skolems).
    //
    // A rigid variable may not unify with a concrete type or with another
    // (different) rigid variable. A FLEXIBLE variable may bind to a rigid one
    // only when the rigid variable is not from a deeper skolem scope (the
    // skolem-escape rule), and the rigid side stays the representative: a
    // rigid id is never chained away by union-find.
    {
        let var_like = |t: &ValueTy| -> Option<(TypeVarId, bool)> {
            match t {
                ValueTy::Var(v) => Some((*v, false)),
                ValueTy::TyConVar(v) => Some((*v, true)),
                _ => None,
            }
        };
        let ra = var_like(&a).filter(|(v, _)| subst.is_rigid(*v));
        let rb = var_like(&b).filter(|(v, _)| subst.is_rigid(*v));
        if let (Some((va, _)), Some((vb, _))) = (ra, rb) {
            if va == vb {
                return Ok(());
            }
            if let (Some(x), Some(y)) = (subst.rigid_name.get(&va), subst.rigid_name.get(&vb)) {
                if x != y {
                    return Err(CompileError::Type {
                        msg: format!(
                            "cannot unify signature type variable `{}` with `{}`: the \
                             signature of `{}` declares them as different types",
                            x.1, y.1, x.0
                        ),
                        span,
                    });
                }
            }
            let lv = subst.rigid_label(va).unwrap_or_else(|| format!("`{va}`"));
            let lw = subst.rigid_label(vb).unwrap_or_else(|| format!("`{vb}`"));
            return Err(CompileError::Type {
                msg: format!("cannot unify rigid type variable {lv} with rigid type variable {lw}"),
                span,
            });
        }
        if let Some((r, is_con)) = ra.or(rb) {
            let other = if ra.is_some() { &b } else { &a };
            match var_like(other) {
                // A flexible variable binds to the rigid one, provided the
                // rigid variable is not from a deeper skolem scope.
                Some((f, f_con)) => {
                    if subst.level_of(r) > subst.level_of(f) {
                        let name = subst
                            .skolem_name
                            .get(&r)
                            .map(|(n, _)| n.clone())
                            .unwrap_or_else(|| format!("{r}"));
                        let label = subst
                            .skolem_name
                            .get(&r)
                            .map(|(_, ctx)| ctx.clone())
                            .unwrap_or_else(|| "a forall".to_string());
                        return Err(CompileError::Type {
                            msg: format!(
                                "the rigid type variable `{name}` bound by {label} escapes its \
                                 scope: it cannot appear in the type of an outer variable"
                            ),
                            span,
                        });
                    }
                    let target = if is_con {
                        ValueTy::TyConVar(r)
                    } else if f_con {
                        // Preserve the flexible variable's kind for the head.
                        ValueTy::Var(r)
                    } else {
                        ValueTy::Var(r)
                    };
                    subst.value_map.insert(f, target);
                    return Ok(());
                }
                None => {
                    let lv = subst.rigid_label(r).unwrap_or_else(|| format!("`{r}`"));
                    return Err(CompileError::Type {
                        msg: format!(
                            "cannot unify rigid type variable {lv} with {}",
                            env.type_spelling(other)
                        ),
                        span,
                    });
                }
            }
        }
    }
    match (&a, &b) {
        (ValueTy::TyConVar(v), ValueTy::TyConVar(w)) => {
            if v == w {
                return Ok(());
            }
            // Union-find by lower id, exactly like the Var↔Var arm: kind
            // variables chain in `value_map`, so `TyConVar(7) ~ TyConVar(3)`
            // followed by `TyConVar(3) ~ Con(..)` makes `TyConVar(7)` resolve
            // to the concrete constructor.
            if *v < *w {
                subst.value_map.insert(*w, ValueTy::TyConVar(*v));
            } else {
                subst.value_map.insert(*v, ValueTy::TyConVar(*w));
            }
            Ok(())
        }
        // Cross-kind chaining: `Var` and `TyConVar` draw ids from the same
        // counter, so a value variable may share a union-find chain with a
        // kind variable. Chain by lower id as above; kind-aware unification
        // (distinguishing `*` from `* -> *` variables) is refined in Phase 8.
        (ValueTy::Var(v), ValueTy::TyConVar(w)) | (ValueTy::TyConVar(w), ValueTy::Var(v)) => {
            if *v < *w {
                subst.value_map.insert(*w, ValueTy::Var(*v));
            } else {
                subst.value_map.insert(*v, ValueTy::TyConVar(*w));
            }
            Ok(())
        }
        (ValueTy::Var(v), other) | (other, ValueTy::Var(v)) => {
            match other {
                ValueTy::Var(w) => {
                    if v == w {
                        return Ok(());
                    }
                    // Union-find: point the HIGHER variable id at the lower one
                    // so binding chains stay acyclic (a later reverse unification
                    // cannot create a cycle).
                    if *v < *w {
                        subst.value_map.insert(*w, ValueTy::Var(*v));
                    } else {
                        subst.value_map.insert(*v, ValueTy::Var(*w));
                    }
                    Ok(())
                }
                _ => {
                    // A type variable is a `*` slot, so it cannot bind an
                    // UNLIFTED type. Measured on GHC 9.10.3: `c (42# :: Int#)`
                    // with `c :: a -> a` fails with "Couldn't match a lifted
                    // type with an unlifted type". This is the unification half
                    // of the levity rule; the kind half lives in
                    // `TypeEnv::require_lifted_type`, and a `data` FIELD or a
                    // signature never reaches either because it states its type
                    // instead of unifying it.
                    // An unboxed tuple or an `Array#`/`MutableArray#` store is
                    // unlifted too: a `*` variable cannot bind it.
                    let other_unlifted = matches!(
                        other,
                        ValueTy::Prim(_)
                            | ValueTy::UnboxedTuple1(_)
                            | ValueTy::UnboxedTuple2(_, _)
                            | ValueTy::UnboxedTuple3(_, _, _)
                    ) || matches!(
                        other,
                        ValueTy::Con(n, _, _)
                            if n.with_str(env, crate::types::compiler::is_unlifted_ctor).is_some()
                    );
                    if other_unlifted {
                        return Err(lifted_unlifted_error(env, &a, other, span));
                    }
                    // Occurs-check: a compound type containing this var would be
                    // self-referential (an infinite type).
                    if value_contains_var(subst, other, *v) {
                        return Err(CompileError::Type {
                            msg: format!(
                                "recursive function type: type variable {} cannot unify with \
                                 the self-referential type {other:?}",
                                *v
                            ),
                            span,
                        });
                    }
                    // SKOLEM ESCAPE: `other` may not mention a rigid variable
                    // created inside a deeper skolem scope than `v`.
                    check_skolem_escape(subst, *v, other, span)?;
                    subst.value_map.insert(*v, other.clone());
                    Ok(())
                }
            }
        }
        // `Int`/`Double` need NO arm of their own: each is `Con("Int", [])` /
        // `Con("Double", [])`, so the `Con`-vs-`Con` arm below unifies them like
        // any other data type. The four arms that used to equate a leaf with its
        // `Con` spelling were pure bridge — they existed ONLY because one type
        // had two representations, and are gone with the leaf.
        //
        // The unlifted types stay distinguished by CONSTRUCTION, not by an arm:
        // `Int#` is `Prim("Int#")`, a different variant, so it never reaches
        // this arm and never unifies with the lifted `Int`.
        // Dictionaries unify by CLASS IDENTITY: a `Num` witness is exactly a
        // `Num` witness and never another class's. A dictionary is not a data
        // type, so every mixed pair (`Dict` vs `Int`/`Con`/…) falls
        // through to the catch-all and is rejected.
        (ValueTy::Dict(x), ValueTy::Dict(y)) if x == y => Ok(()),
        // Two polytypes unify by ALPHA-EQUIVALENCE: the same binder count,
        // the same constraint classes over correspondingly-paired binders, and
        // bodies that unify after renaming each pair of bound ids to one
        // placeholder. Directional subsumption (actual `forall` into an
        // expected `forall` with a different constraint set) is a typing rule
        // in `infer.rs`, not raw unification; this arm is type EQUALITY.
        (ValueTy::Forall(x), ValueTy::Forall(y)) => {
            if x.vars.len() != y.vars.len() {
                return Err(CompileError::Type {
                    msg: format!(
                        "cannot unify value type {} with {}: different binder counts",
                        env.type_spelling(&a),
                        env.type_spelling(&b)
                    ),
                    span,
                });
            }
            // Pair binders onto unique negative-ish placeholder ids so a bound
            // id can never collide with a live inference variable.
            let mut ren_x: HashMap<TypeVarId, TypeVarId> = HashMap::new();
            let mut ren_y: HashMap<TypeVarId, TypeVarId> = HashMap::new();
            for (i, ((ix, _), (iy, _))) in x.vars.iter().zip(y.vars.iter()).enumerate() {
                let ph = 0x8000_0000u32.wrapping_add(i as u32);
                ren_x.insert(*ix, ph);
                ren_y.insert(*iy, ph);
            }
            // The same class must constrain the two paired variables.
            let map_cs = |p: &super::ty::PolyTy, ren: &HashMap<TypeVarId, TypeVarId>| {
                let mut out: Vec<(String, TypeVarId)> = p
                    .constraints
                    .iter()
                    .map(|(c, v)| (c.clone(), ren.get(v).copied().unwrap_or(*v)))
                    .collect();
                out.sort();
                out
            };
            let cs_x = map_cs(x, &ren_x);
            let cs_y = map_cs(y, &ren_y);
            if cs_x != cs_y {
                return Err(CompileError::Type {
                    msg: format!(
                        "cannot unify value type {} with {}: different forall contexts",
                        env.type_spelling(&a),
                        env.type_spelling(&b)
                    ),
                    span,
                });
            }
            let bx = rename_bound_ids(&x.body, &ren_x);
            let by = rename_bound_ids(&y.body, &ren_y);
            unify_value(env, &bx, &by, subst, span)
        }
        (ValueTy::Forall(_), _) | (_, ValueTy::Forall(_)) => Err(CompileError::Type {
            msg: format!(
                "cannot unify value type {} with {}: a polymorphic type is not a data type",
                env.type_spelling(&a),
                env.type_spelling(&b)
            ),
            span,
        }),
        // An unboxed tuple unifies positionally with the SAME arity only;
        // an arity or component mismatch is the lifted/unlifted mismatch (an
        // unboxed tuple is not a data type and has no other spelling).
        (ValueTy::UnboxedTuple1(x), ValueTy::UnboxedTuple1(y)) => {
            unify_value(env, x, y, subst, span)
        }
        (ValueTy::UnboxedTuple2(xa, xb), ValueTy::UnboxedTuple2(ya, yb)) => {
            unify_value(env, xa, ya, subst, span)?;
            unify_value(env, xb, yb, subst, span)
        }
        (ValueTy::UnboxedTuple3(xa, xb, xc), ValueTy::UnboxedTuple3(ya, yb, yc)) => {
            unify_value(env, xa, ya, subst, span)?;
            unify_value(env, xb, yb, subst, span)?;
            unify_value(env, xc, yc, subst, span)
        }
        (
            ValueTy::UnboxedTuple1(_)
            | ValueTy::UnboxedTuple2(_, _)
            | ValueTy::UnboxedTuple3(_, _, _),
            _,
        )
        | (
            _,
            ValueTy::UnboxedTuple1(_)
            | ValueTy::UnboxedTuple2(_, _)
            | ValueTy::UnboxedTuple3(_, _, _),
        ) => Err(CompileError::Type {
            msg: format!(
                "cannot unify value type {} with {}: an unboxed tuple is not a data type",
                env.type_spelling(&a),
                env.type_spelling(&b)
            ),
            span,
        }),
        // An unboxed primitive unifies ONLY with the same primitive: `Int#` is
        // not `Int`, not `Double#`, and not a data type. Measured on GHC
        // 9.10.3: `IS` (which carries `Int#`) rejects a boxed `Int`, and
        // `D#`-style constructors cannot be confused across reps. A `Prim` vs
        // anything else is the same lifted/unlifted mismatch the variable arm
        // above reports, so it shares one wording.
        (ValueTy::Prim(x), ValueTy::Prim(y)) => {
            if x == y {
                Ok(())
            } else {
                Err(lifted_unlifted_error(env, &a, &b, span))
            }
        }
        (ValueTy::Prim(_), _) | (_, ValueTy::Prim(_)) => {
            Err(lifted_unlifted_error(env, &a, &b, span))
        }
        // THE constructor-application rule: `Con(x, ax)` ~ `Con(y, ay)` when the
        // heads are the SAME CONSTRUCTOR and the arguments unify positionally.
        //
        // THE ARGUMENT COUNT IS NOT A CRITERION. It used to be a `guard`
        // (`ax.len() == ay.len()`), which made two applications of one
        // constructor with different arities fall through to "cannot unify" —
        // reporting a mismatch in the middle of a type instead of where the
        // arity actually disagreed. A constructor's arity is a fact of its
        // DECLARATION (Haskell 2010 §4.1.2), so the shapes must agree; when they
        // do not, the honest answer is the ARITY mismatch below, not a silent
        // refusal to even compare the heads.
        //
        // What identifies the constructor is its FULLY QUALIFIED name — see
        // `Symbol`, which is one symbol per spelling. That is the identity
        // §5.5.2 gives `<module>.<name>`, and it is what the guard tests.
        // A PARTIAL AND A FULLER APPLICATION OF ONE CONSTRUCTOR UNIFY.
        //
        // `Con(MyK, [m])` is `MyK m` — the constructor applied to ONE of the two
        // arguments it takes — and `Con(MyK, [m, a])` is `MyK m a`. They are the
        // same type at the first, and unifying them states exactly that.
        //
        // MEASURED, and the reason this is a fix and not a relaxation: `w a ~
        // MyK m a` binds `w := MyK m` (the `(TyConApp, Con)` arm above now does
        // it), and the NEXT step compares that partial `MyK m` against the
        // record pattern's full `MyK m a`. Refusing it reported "constructor
        // `MyK` is applied to 1 argument(s) on one side and 2 on the other" for
        // a program GHC 9.10.3 evaluates.
        //
        // The prefix rule is positional, exactly as the equal-arity case is: the
        // arguments both applications NAME must agree, and the surplus belongs to
        // the longer one. Nothing about a constructor's DECLARED arity is
        // contradicted — a `Con` never carries more arguments than the
        // declaration allows, which is checked where the declaration is read.
        (ValueTy::Con(x, xo, ax), ValueTy::Con(y, yo, ay)) if x == y && xo != yo => {
            Err(CompileError::Type {
                msg: format!(
                    "cannot unify value type {} with {} (owner mismatch)",
                    env.type_spelling(&a),
                    env.type_spelling(&b)
                ),
                span,
            })
        }
        (ValueTy::Con(x, xo, ax), ValueTy::Con(y, yo, ay)) if x == y && xo == yo => {
            // PARTIAL vs FULL is legal only WITHIN THE DECLARED ARITY.
            //
            // `MyK m` (1 of 2) against `MyK m a` (2 of 2) is the same type at
            // the first. `FixedBuffer` takes NONE, so `Con(FixedBuffer, [])`
            // against `Con(FixedBuffer, [Double])` is not a partial application
            // — it is one argument too many, and the test that pins it
            // (`a_buffer_never_unifies_with_a_non_buffer`) is right.
            //
            // The declaration is the authority, and it is available: a name the
            // registry does not know answers `None`, which imposes no bound and
            // keeps the old permissive answer.
            // The name is already a RESOLVED symbol (this arm matched on it), so
            // the question is only "how many arguments does it declare" — a
            // property of the declaration, not of a use scope. An ambiguous
            // spelling answers `None` and the rule imposes no bound.
            let declared = env.type_ctor_arity(&x.as_str(env));
            let longer = ax.len().max(ay.len());
            let shorter = ax.len().min(ay.len());
            if let Some(arity) = declared {
                // A BARE HEAD IS NOT A PARTIAL APPLICATION.
                //
                // `Con(FixedBuffer, [])` is the CONSTRUCTOR with no arguments,
                // while `FixedBuffer` declares one — so it is not a type at all,
                // and `a_buffer_never_unifies_with_a_non_buffer` is right to
                // refuse it against `FixedBuffer Double`. The partial case that
                // IS legal has a non-empty shorter side (`MyK m` = 1 of 2).
                // An unknown name (`declared == None`) keeps the permissive
                // answer: nothing declares it, so nothing bounds it.
                // The partial case needs the two sides to DIFFER in length: two
                // EQUAL lengths are simply two applications, and a bare head on
                // BOTH sides (`Con(Maybe, [])` ~ `Con(Maybe, [])`) is one type
                // written twice — not a claim about arity.
                let partial = ax.len() != ay.len();
                if longer > arity || (partial && shorter == 0 && arity > 0) {
                    return Err(CompileError::Type {
                        msg: format!(
                            "constructor `{}` is applied to {} argument(s) on one side and {} \
                             on the other: its declared arity is {}",
                            env.name_of(*x),
                            ax.len(),
                            ay.len(),
                            arity
                        ),
                        span,
                    });
                }
            }
            for (m, n) in ax.iter().zip(ay.iter()) {
                unify_value(env, m, n, subst, span)?;
            }
            Ok(())
        }
        // A class-var (kind variable) unifies with a concrete constructor
        // application head, checking nothing here beyond the binding — arity is
        // checked at instance-resolution time (Phase 8).
        (ValueTy::TyConVar(f), other @ ValueTy::Con(..))
        | (other @ ValueTy::Con(..), ValueTy::TyConVar(f)) => {
            if value_contains_var(subst, other, *f) {
                return Err(CompileError::Type {
                    msg: format!(
                        "recursive kind: type-constructor variable {f} cannot unify with {other:?}"
                    ),
                    span,
                });
            }
            check_skolem_escape(subst, *f, other, span)?;
            subst.value_map.insert(*f, other.clone());
            Ok(())
        }
        // One arrow per level: the argument types and the result types unify
        // pairwise. A multi-argument function is a NEST, so its outer level is
        // still exactly one argument — there is no length to compare.
        (ValueTy::Thunk(ax, rx), ValueTy::Thunk(by, sy)) => {
            unify_value(env, ax, by, subst, span)?;
            unify_value(env, rx, sy, subst, span)
        }
        // `m b` (a type-constructor variable applied to args) unifies with a
        // concrete application `Maybe Double`: bind the head var to the bare
        // constructor, unify the args.
        (ValueTy::TyConApp(f, ax), other @ ValueTy::Con(..))
        | (other @ ValueTy::Con(..), ValueTy::TyConApp(f, ax)) => {
            let ValueTy::Con(c, co, ay) = other else {
                unreachable!()
            };
            // A PARTIAL APPLICATION IS NOT AN ERROR.
            //
            // `w a ~ MyK m a` says `w := MyK m` — a type constructor applied to
            // one of the two arguments it takes. Requiring EQUAL arity rejected
            // that, and binding the head to the BARE constructor threw the `m`
            // away, so a class variable whose instance head is applied
            // (`instance (Monad m) => W (MyK m)`) could not be solved at all.
            //
            // MEASURED on the primitive:
            //
            //     unify(TyConApp(w, [a]), Con(MyK, [m, a]))   -> ERR, w unbound
            //
            // while GHC accepts the same program (`f = wrap 1.0; probe = case f
            // of { MyK z -> … }` prints its value). The CONCRETE side gives the
            // answer: the head variable stands for the constructor applied to
            // whatever arguments this application does NOT consume — the
            // LEADING ones, because `w a` applies `w` to the LAST argument.
            let (extra, matched) = if ay.len() >= ax.len() {
                (
                    ay[..ay.len() - ax.len()].to_vec(),
                    ay[ay.len() - ax.len()..].to_vec(),
                )
            } else {
                return Err(CompileError::Type {
                    msg: format!(
                        "cannot unify type-constructor application {a:?} with {b:?}: the \
                         application has more arguments than the constructor takes"
                    ),
                    span,
                });
            };
            check_skolem_escape(
                subst,
                *f,
                &ValueTy::Con(c.clone(), *co, extra.clone()),
                span,
            )?;
            subst
                .value_map
                .insert(*f, ValueTy::Con(c.clone(), *co, extra));
            for (x, y) in ax.iter().zip(matched.iter()) {
                unify_value(env, x, y, subst, span)?;
            }
            Ok(())
        }
        // `m b ~ n b'` (two type-constructor-variable applications).
        (ValueTy::TyConApp(f, ax), ValueTy::TyConApp(g, ay)) => {
            if ax.len() != ay.len() {
                return Err(CompileError::Type {
                    msg: format!("cannot unify type-constructor applications {a:?} with {b:?}"),
                    span,
                });
            }
            unify_value(
                env,
                &ValueTy::TyConVar(*f),
                &ValueTy::TyConVar(*g),
                subst,
                span,
            )?;
            for (x, y) in ax.iter().zip(ay.iter()) {
                unify_value(env, x, y, subst, span)?;
            }
            Ok(())
        }
        _ => Err(CompileError::Type {
            // Spelled through `env`, not `Debug`: a `Symbol` prints as a bare
            // id, which names nothing to a reader. These are the SAME two types
            // the caller handed in, so the environment that resolves one
            // resolves the other.
            msg: format!(
                "cannot unify value type {} with {}",
                env.type_spelling(&a),
                env.type_spelling(&b)
            ),
            span,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name table a test's `Symbol`s are read through.
    fn env() -> crate::types::ty::TypeEnv {
        crate::types::ty::TypeEnv::with_builtins_mode(crate::mode::Mode::default())
    }

    fn sp() -> Span {
        Span::new(0, 1)
    }

    #[test]
    fn value_int_float_mismatch_errors() {
        let mut s = Subst::default();
        assert!(unify_value(
            &env(),
            &ValueTy::int_ty(&env()),
            &ValueTy::double_ty(&env()),
            &mut s,
            sp()
        )
        .is_err());
    }

    #[test]
    fn value_matching_con_unifies() {
        let mut s = Subst::default();
        let p = ValueTy::Con(
            env().intern("Point"),
            crate::types::ty::ModuleId::default(),
            vec![],
        );
        unify_value(&env(), &p, &p, &mut s, sp()).unwrap();
    }

    #[test]
    fn value_var_records_binding_against_concrete() {
        // Value-type vars RECORD their bindings (Task 6): unifying against a
        // concrete type binds it in `subst.value_map`, so a later resolve sees
        // the concrete type (a lambda parameter used as an HOF callee).
        let mut s = Subst::default();
        unify_value(
            &env(),
            &ValueTy::Var(0),
            &ValueTy::double_ty(&env()),
            &mut s,
            sp(),
        )
        .unwrap();
        assert_eq!(
            s.resolve_value(&ValueTy::Var(0)),
            ValueTy::double_ty(&env())
        );
        unify_value(&env(), &ValueTy::Var(1), &ValueTy::Var(0), &mut s, sp()).unwrap();
        assert_eq!(
            s.resolve_value(&ValueTy::Var(1)),
            ValueTy::double_ty(&env())
        );
        unify_value(
            &env(),
            &ValueTy::int_ty(&env()),
            &ValueTy::int_ty(&env()),
            &mut s,
            sp(),
        )
        .unwrap();
        // A function type binds structurally: var 2 -> Double -> Int.
        let arrow = ValueTy::thunk(ValueTy::double_ty(&env()), ValueTy::int_ty(&env()));
        unify_value(&env(), &ValueTy::Var(2), &arrow, &mut s, sp()).unwrap();
        assert_eq!(s.resolve_value(&ValueTy::Var(2)), arrow);
        // A SHAPE mismatch through a bound var is still rejected: `Double -> Int`
        // is not `(Double -> Int) -> Int`.
        assert!(unify_value(
            &env(),
            &ValueTy::Var(2),
            &ValueTy::thunk(arrow.clone(), ValueTy::int_ty(&env())),
            &mut s,
            sp(),
        )
        .is_err());
    }

    #[test]
    fn unifies_con_with_matching_ctor() {
        let mut s = Subst::default();
        let a = ValueTy::Con(
            env().intern(crate::types::ty::LIST_TY),
            crate::types::ty::ModuleId::default(),
            vec![ValueTy::double_ty(&env())],
        );
        let b = ValueTy::Con(
            env().intern(crate::types::ty::LIST_TY),
            crate::types::ty::ModuleId::default(),
            vec![ValueTy::double_ty(&env())],
        );
        unify_value(&env(), &a, &b, &mut s, sp()).unwrap();
    }

    #[test]
    fn unifies_con_with_type_var_binding() {
        let mut s = Subst::default();
        let a = ValueTy::Con(
            env().intern(crate::types::ty::LIST_TY),
            crate::types::ty::ModuleId::default(),
            vec![ValueTy::Var(1)],
        );
        let b = ValueTy::Con(
            env().intern(crate::types::ty::LIST_TY),
            crate::types::ty::ModuleId::default(),
            vec![ValueTy::double_ty(&env())],
        );
        unify_value(&env(), &a, &b, &mut s, sp()).unwrap();
        assert_eq!(
            s.resolve_value(&ValueTy::Var(1)),
            ValueTy::double_ty(&env())
        );
    }

    #[test]
    fn unifies_tyconvar_with_ctor_head() {
        let mut s = Subst::default();
        let pat = ValueTy::TyConVar(10);
        let ctor = ValueTy::Con(
            env().intern(crate::types::ty::LIST_TY),
            crate::types::ty::ModuleId::default(),
            vec![ValueTy::double_ty(&env())],
        );
        unify_value(&env(), &pat, &ctor, &mut s, sp()).unwrap();
        assert_eq!(
            s.resolve_value(&ValueTy::TyConVar(10)),
            ValueTy::Con(
                env().intern(crate::types::ty::LIST_TY),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::double_ty(&env())]
            )
        );
    }

    #[test]
    fn recursive_kind_is_rejected_by_occurs_check() {
        // TyConVar(5) unified with Con(crate::types::ty::LIST_TY, [TyConVar(5)]) is a recursive
        // kind: `f = List f`. The occurs-check must catch the TyConVar nested
        // inside the Con argument list.
        let mut s = Subst::default();
        assert!(unify_value(
            &env(),
            &ValueTy::TyConVar(5),
            &ValueTy::Con(
                env().intern(crate::types::ty::LIST_TY),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::TyConVar(5)]
            ),
            &mut s,
            sp(),
        )
        .is_err());
        // ... and the recursive binding must not have been recorded.
        assert_eq!(s.resolve_value(&ValueTy::TyConVar(5)), ValueTy::TyConVar(5));
    }

    #[test]
    fn tyconvar_union_find_chains_to_concrete() {
        let mut s = Subst::default();
        unify_value(
            &env(),
            &ValueTy::TyConVar(7),
            &ValueTy::TyConVar(3),
            &mut s,
            sp(),
        )
        .unwrap();
        unify_value(
            &env(),
            &ValueTy::TyConVar(3),
            &ValueTy::Con(
                env().intern("Maybe"),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::double_ty(&env())],
            ),
            &mut s,
            sp(),
        )
        .unwrap();
        assert_eq!(
            s.resolve_value(&ValueTy::TyConVar(7)),
            ValueTy::Con(
                env().intern("Maybe"),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::double_ty(&env())]
            )
        );
    }

    #[test]
    fn var_tyconvar_cross_kind_chains() {
        // `Var` and `TyConVar` share one id counter, so a value variable and a
        // kind variable can chain in the same union-find.
        let mut s = Subst::default();
        unify_value(
            &env(),
            &ValueTy::Var(4),
            &ValueTy::TyConVar(6),
            &mut s,
            sp(),
        )
        .unwrap();
        unify_value(
            &env(),
            &ValueTy::TyConVar(6),
            &ValueTy::Con(
                env().intern(crate::types::ty::LIST_TY),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::int_ty(&env())],
            ),
            &mut s,
            sp(),
        )
        .unwrap();
        assert_eq!(
            s.resolve_value(&ValueTy::Var(4)),
            ValueTy::Con(
                env().intern(crate::types::ty::LIST_TY),
                crate::types::ty::ModuleId::default(),
                vec![ValueTy::int_ty(&env())]
            )
        );
    }

    #[test]
    fn bool_is_a_con_application_and_string_is_a_leaf() {
        let mut s = Subst::default();
        let b = ValueTy::bool_ty(&env());
        unify_value(&env(), &b, &b, &mut s, sp()).unwrap();
        let st = ValueTy::string_ty(&env());
        unify_value(&env(), &st, &st, &mut s, sp()).unwrap();
        assert!(unify_value(
            &env(),
            &ValueTy::bool_ty(&env()),
            &ValueTy::double_ty(&env()),
            &mut s,
            sp()
        )
        .is_err());
    }

    #[test]
    fn con_ctor_head_mismatch_errors() {
        let mut s = Subst::default();
        let a = ValueTy::Con(
            env().intern(crate::types::ty::LIST_TY),
            crate::types::ty::ModuleId::default(),
            vec![ValueTy::double_ty(&env())],
        );
        let b = ValueTy::Con(
            env().intern("Map"),
            crate::types::ty::ModuleId::default(),
            vec![ValueTy::double_ty(&env())],
        );
        assert!(unify_value(&env(), &a, &b, &mut s, sp()).is_err());
    }
}
